#!/usr/bin/env python3
"""Find staging failures that no open case covers, and keep them as cases.

    scripts/fuzz.py find [--seconds N] [--cases N] [--jobs N] [--start SEED]
    scripts/fuzz.py add NUMBER NAME [--issue N]

`find` runs the fuzz properties of `staging_fuzz.rs` with many seeds, reduces
one failure of each new kind, and drops those that another one covers. The
rest go to `target/fuzz/<number>`, each with its kinds in `failures.txt`.

`add` makes one of them a `tests/fixtures/replay` case, listed as `open` in
`staging_fuzz.rs`. The properties then pass over failures like it, so the next
`find` looks past them.
"""

import argparse
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import reduce

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "crates/semdiff-render"
TEST_FILE = CRATE / "tests/staging_fuzz.rs"
FIXTURES = ROOT / "tests/fixtures/replay"
FOUND = ROOT / "target/fuzz"
PROPERTIES = (
    "generated_modules_stage_and_unstage",
    "mutated_seeds_stage_and_unstage",
    "generated_configs_stage_and_unstage",
)


def build():
    """The executable of the test, built from this checkout: it reads the
    fixtures from where it was built, so worktrees can't share one."""
    result = subprocess.run(
        ["cargo", "test", "--profile", "profiling", "-p", "semdiff-render", "--test", "staging_fuzz"]
        + ["--no-run", "--message-format", "json-render-diagnostics"],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    )
    messages = map(json.loads, result.stdout.splitlines())
    return next(
        message["executable"]
        for message in messages
        if message.get("executable") and message["target"]["name"] == "staging_fuzz"
    )


def failure(output):
    """The kind, extension, old text and new text that a failed property
    prints, or None for a failure of another sort, such as a panic."""
    kind = re.search(r"new failure: (.+)", output)
    pair = re.search(r"^=== fuzz\.(\w+) before\n(.*?)\n=== after\n(.*?)\n===", output, re.S | re.M)
    return (kind[1], *pair.groups()) if kind and pair else None


def passed_over(output):
    """How often each open case was met."""
    return Counter({case: int(count) for count, case in re.findall(r"^ *(\d+)  (\w+): ", output, re.M)})


def cover(found):
    """The fewest of `found`, as (size, kinds) by name, that have every kind
    between them: the one with the most missing kinds first, then the
    smallest."""
    missing = set().union(*(kinds for _, kinds in found.values()))
    kept = []
    while missing:
        best = max(found, key=lambda name: (len(missing & found[name][1]), -found[name][0]))
        kept.append(best)
        missing -= found[best][1]
    return kept


def with_open_case(source, name, issue):
    """The test file with `name` in the `open` list of `replayed!`, which is
    sorted."""
    start = source.index("    open: [\n") + len("    open: [\n")
    end = source.index("    ],\n", start)
    entries = source[start:end].splitlines(keepends=True)
    if any(re.match(rf"\s*{name},", entry) for entry in source.splitlines()):
        sys.exit(f"{name} is a case already")
    entries.append(f"        {name}," + (f" // #{issue}" if issue else "") + "\n")
    return source[:start] + "".join(sorted(entries, key=lambda entry: entry.split(",")[0])) + source[end:]


def find(options):
    executable = build()
    began = time.monotonic()

    def run(seed):
        if time.monotonic() - began > options.seconds:
            return None
        result = subprocess.run(
            [executable, "--ignored", "--exact", PROPERTIES[seed % len(PROPERTIES)]],
            cwd=CRATE,
            env={
                **os.environ,
                "PROPTEST_CASES": str(options.cases),
                "PROPTEST_RNG_SEED": str(seed),
                "PROPTEST_DISABLE_FAILURE_PERSISTENCE": "1",
                # In ms: `reduce` does the rest, once for each kind.
                "PROPTEST_MAX_SHRINK_TIME": "1000",
            },
            capture_output=True,
            text=True,
        )
        return seed, result.returncode, result.stdout + result.stderr

    print(f"seeds from {options.start}, {options.jobs} at a time for {options.seconds}s", file=sys.stderr)
    runs = []
    with ThreadPoolExecutor(options.jobs) as pool:
        # More seeds than fit in the time: `run` skips the rest.
        for result in pool.map(run, range(options.start, options.start + 100_000)):
            if result is None:
                break
            runs.append(result)
        pool.shutdown(cancel_futures=True)

    met, new, others = Counter(), {}, []
    for seed, code, output in runs:
        met += passed_over(output)
        if code == 0:
            continue
        found = failure(output)
        if found is None:
            others.append((seed, output))
            continue
        kind, *pair = found
        if kind not in new or len("".join(pair)) < len("".join(new[kind])):
            new[kind] = pair

    shutil.rmtree(FOUND, ignore_errors=True)
    FOUND.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir=FOUND) as scratch:
        cases = {}
        for kind, (extension, old, new_text) in sorted(new.items(), key=lambda item: len("".join(item[1]))):
            if any(kind in kinds for _, kinds in cases.values()):
                continue
            directory = Path(tempfile.mkdtemp(dir=scratch))
            (directory / f"old.{extension}").write_text(old)
            (directory / f"new.{extension}").write_text(new_text)
            case = reduce.Case(directory, None, Path(scratch))
            parses, kinds = case.run(executable, case.old, case.new, "case_failures")
            if kind in kinds:

                def fails(pair):
                    found_parses, found = case.run(executable, *pair, "case_failures")
                    return found_parses == parses and kind in found

                case.old, case.new = reduce.smallest(case.old, case.new, fails, options.jobs)
                kinds = case.run(executable, case.old, case.new, "case_failures")[1]
            else:
                print(f"only with the choices of its seed, so no case can hold it: {kind}\n")
                continue
            cases[kind] = case, kinds
        kept = cover(
            {kind: (len("".join(case.old + case.new)), kinds & set(new)) for kind, (case, kinds) in cases.items()}
        )

    for number, kind in enumerate(kept, 1):
        case, kinds = cases[kind]
        directory = FOUND / str(number)
        directory.mkdir()
        old, new_text = "".join(case.old), "".join(case.new)
        (directory / f"old.{case.extension}").write_text(old)
        (directory / f"new.{case.extension}").write_text(new_text)
        (directory / "failures.txt").write_text("".join(f"{kind}\n" for kind in sorted(kinds)))
        print(f"## {directory.relative_to(ROOT)}\n--- old\n{old}\n--- new\n{new_text}\n---")
        print("".join(f"  {kind}\n" for kind in sorted(kinds)))
    for seed, output in others[:3]:
        print(f"## seed {seed} fails in another way\n{output[-2000:]}\n")

    print("known failures met, by open case:")
    for case, count in met.most_common():
        print(f"{count:8}  {case}")
    passed = sum(code == 0 for _, code, _ in runs)
    print(
        f"{len(runs)} runs, {passed} of them passed all {options.cases} cases; "
        f"{len(new)} new kinds of failure, {len(kept)} cases cover those that reduce"
    )
    return 1 if new or others else 0


def add(options):
    if not re.fullmatch(r"[a-z][a-z0-9_]*", options.name):
        sys.exit("name the case in snake_case, after the change it makes")
    case = FOUND / str(options.number)
    if not case.is_dir():
        sys.exit(f"no {case.relative_to(ROOT)}: run `scripts/fuzz.py find` first")
    source = with_open_case(TEST_FILE.read_text(), options.name, options.issue)
    fixture = FIXTURES / options.name
    fixture.mkdir()
    for side in [*case.glob("old.*"), *case.glob("new.*")]:
        shutil.copy(side, fixture)
    TEST_FILE.write_text(source)
    print(f"{fixture.relative_to(ROOT)}, open in {TEST_FILE.relative_to(ROOT)}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(required=True)
    finder = commands.add_parser("find", help="look for new kinds of failure")
    finder.add_argument("--seconds", type=int, default=45, help="how long to start new seeds for")
    finder.add_argument("--cases", type=int, default=1000, help="pairs for each seed")
    finder.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    finder.add_argument("--start", type=int, default=random.randrange(1 << 32), help="the first seed")
    finder.set_defaults(run=find)
    adder = commands.add_parser("add", help="make a found failure an open case")
    adder.add_argument("number", type=int)
    adder.add_argument("name")
    adder.add_argument("--issue", type=int, help="the issue about it, for a comment beside the case")
    adder.set_defaults(run=add)
    options = parser.parse_args()
    return options.run(options)


if __name__ == "__main__":
    sys.exit(main())
