use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

const MAX_WORKERS: usize = 8;

/// How many threads to share work between.
fn worker_limit() -> usize {
    thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
}

/// `work` over `items` on a few threads, results in the order of `items`.
pub fn map_in_parallel<'a, T: Sync, R: Send>(
    items: &'a [T],
    work: impl Fn(&'a T) -> R + Sync,
) -> Vec<R> {
    let workers = worker_limit().min(items.len());
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else { break };
                        done.push((index, work(item)));
                    }
                    done
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// `work` over `items` on a few threads, its results passed to `consume` in the
/// order of `items`. Only a few items are taken ahead of the one consumed, so a
/// long run holds little at once. Each thread makes itself a `state` to work with.
pub fn for_each_in_order<T: Send, S, R: Send>(
    items: impl IntoIterator<Item = T>,
    state: impl Fn() -> S + Sync,
    work: impl Fn(&S, T) -> R + Sync,
    mut consume: impl FnMut(R),
) {
    let workers = worker_limit();
    // Enough waiting that a slow item at the front keeps no worker idle.
    let window = 2 * workers;
    let (jobs, job_queue) = mpsc::channel::<(T, SyncSender<R>)>();
    let job_queue = Mutex::new(job_queue);
    let worker = || {
        let state = state();
        // The lock is poisoned only by a worker's panic, which `join` passes on.
        while let Ok(Ok((item, reply))) = job_queue.lock().map(|queue| queue.recv()) {
            if reply.send(work(&state, item)).is_err() {
                break;
            }
        }
    };
    // False when the worker panicked rather than send its result.
    let mut consume_next = |result: Receiver<R>| result.recv().map(&mut consume).is_ok();
    thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut waiting = VecDeque::new();
        // Left early when a worker panics.
        'consume: {
            for item in items {
                let (reply, result) = mpsc::sync_channel(1);
                // Fails only once `job_queue` is dropped, after this scope.
                if jobs.send((item, reply)).is_err() {
                    break 'consume;
                }
                if handles.len() < workers {
                    handles.push(scope.spawn(worker));
                }
                waiting.push_back(result);
                if waiting.len() > window
                    && let Some(result) = waiting.pop_front()
                    && !consume_next(result)
                {
                    break 'consume;
                }
            }
            while let Some(result) = waiting.pop_front() {
                if !consume_next(result) {
                    break 'consume;
                }
            }
        }
        // Workers stop once no job is left, or no one waits for their results.
        drop(jobs);
        drop(waiting);
        for handle in handles {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::time::Duration;

    use super::*;

    #[test]
    fn results_are_consumed_in_order_and_items_taken_a_few_ahead() {
        let taken = AtomicUsize::new(0);
        let mut consumed = Vec::new();
        for_each_in_order(
            (0..200).inspect(|_| {
                taken.fetch_add(1, Ordering::Relaxed);
            }),
            || (),
            |(), number| {
                if number % 10 == 0 {
                    thread::sleep(Duration::from_millis(2));
                }
                number
            },
            |number| {
                let ahead = taken.load(Ordering::Relaxed) - consumed.len();
                assert!(ahead <= 2 * worker_limit() + 1, "{ahead} items at once");
                consumed.push(number);
            },
        );
        assert_eq!(consumed, (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn a_panic_in_the_work_is_passed_on() {
        let run = || {
            for_each_in_order(
                0..100,
                || (),
                |(), number| assert_ne!(number, 40, "forty"),
                |()| {},
            );
        };
        assert!(catch_unwind(AssertUnwindSafe(run)).is_err());
    }
}
