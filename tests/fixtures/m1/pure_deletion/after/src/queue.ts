export function drain(queue: string[]): number {
  const total = queue.length;
  queue.length = 0;
  return total;
}
