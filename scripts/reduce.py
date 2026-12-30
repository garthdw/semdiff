#!/usr/bin/env python3
"""Reduce a failure of the replay to a small pair of files that still fails.

    scripts/reduce.py CASE [--base REF] [--signature TEXT] [--valid COMMAND]
                           [--jobs N] [--out DIR]

CASE is a directory holding `old.<ext>` and `new.<ext>`, such as
`target/replay/branch/cases/<case>`. The reducer deletes lines while the
replay's checks still fail with the same signature (the kind of failure that
`scripts/replay` groups by) and each side still parses as it did. With
`--base`, the pair must also not fail that way at REF, so a regression doesn't
turn into an older bug. A parser can accept what the language doesn't, such as
a lone `fi` in shell: `--valid 'bash -n'` also requires COMMAND to accept each
side, given as its last argument. It deletes a line that both sides share from
both, so the change stays the same, and tries whole indented blocks before
lines.

The result goes to DIR, `target/reduce/<case>` by default. Make it generic
before it becomes a `tests/fixtures/replay` case.
"""

import argparse
import difflib
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEST_FILE = "crates/*/tests/staging_fuzz.rs"
CLOSERS = ("}", ")", "]", "end", "fi", "done", "esac", "</")


def units(old, new):
    """The pair as units to delete: an index into each side, or None on the
    side a line isn't on. A line both sides share is one unit."""
    found = []
    matcher = difflib.SequenceMatcher(None, old, new, autojunk=False)
    for tag, old_start, old_end, new_start, new_end in matcher.get_opcodes():
        if tag == "equal":
            found += zip(range(old_start, old_end), range(new_start, new_end))
        else:
            found += [(index, None) for index in range(old_start, old_end)]
            found += [(None, index) for index in range(new_start, new_end)]
    return found


def indentation(line):
    return len(line) - len(line.lstrip())


def blocks(lines):
    """The ranges of lines that each open a block: a line, the lines indented
    deeper below it, and the line that closes it."""
    found = []
    for start, line in enumerate(lines):
        if not line.strip():
            continue
        end = start + 1
        while end < len(lines) and (
            not lines[end].strip() or indentation(lines[end]) > indentation(line)
        ):
            end += 1
        if (
            end < len(lines)
            and indentation(lines[end]) == indentation(line)
            and lines[end].strip().startswith(CLOSERS)
        ):
            end += 1
        else:
            while not lines[end - 1].strip():
                end -= 1
        if end - start > 1:
            found.append(range(start, end))
    return found


def candidates(old, new):
    """Sets of units to delete, the largest first: each block, then runs of
    units in halving sizes."""
    pair = units(old, new)
    position = {}
    for index, (old_index, new_index) in enumerate(pair):
        position[0, old_index] = index
        position[1, new_index] = index
    found = []
    for side, lines in enumerate((old, new)):
        for block in blocks(lines):
            found.append(frozenset(position[side, line] for line in block))
    found.sort(key=len, reverse=True)
    size = len(pair) // 2
    while size >= 1:
        found += [frozenset(range(start, min(start + size, len(pair)))) for start in range(0, len(pair), size)]
        size //= 2
    return pair, found


def without(old, new, pair, deleted):
    gone_old = {pair[index][0] for index in deleted}
    gone_new = {pair[index][1] for index in deleted}
    return (
        [line for index, line in enumerate(old) if index not in gone_old],
        [line for index, line in enumerate(new) if index not in gone_new],
    )


def lines_of(path):
    """The lines with their own endings: `read_text` turns a CRLF into an LF."""
    return path.read_bytes().decode().splitlines(keepends=True)


class Case:
    def __init__(self, directory, name, scratch):
        olds = list(directory.glob("old.*"))
        if len(olds) != 1:
            sys.exit(f"expected one old.<ext> in {directory}")
        self.extension = olds[0].name.removeprefix("old.")
        self.old = lines_of(olds[0])
        self.new = lines_of(directory / f"new.{self.extension}")
        self.name = name or f"case.{self.extension}"
        self.scratch = scratch

    def written(self, old, new):
        """A new directory holding the pair."""
        directory = Path(tempfile.mkdtemp(dir=self.scratch))
        (directory / f"old.{self.extension}").write_text("".join(old))
        (directory / f"new.{self.extension}").write_text("".join(new))
        return directory

    def valid(self, command, old, new):
        """Whether `command` accepts each side."""
        directory = self.written(old, new)
        try:
            return all(
                subprocess.run(
                    [*shlex.split(command), directory / f"{side}.{self.extension}"],
                    capture_output=True,
                ).returncode
                == 0
                for side in ("old", "new")
            )
        finally:
            shutil.rmtree(directory)

    def run(self, executable, old, new, test="case_signatures"):
        """The `parses: ` line and the signatures that a test of `executable`
        prints for the pair."""
        directory = self.written(old, new)
        try:
            result = subprocess.run(
                [executable, test, "--ignored", "--exact", "--nocapture"],
                env={**os.environ, "SEMDIFF_CASE": str(directory), "SEMDIFF_CASE_NAME": self.name},
                capture_output=True,
                text=True,
                timeout=120,
            )
        except subprocess.TimeoutExpired:
            return None, set()
        finally:
            shutil.rmtree(directory)
        lines = result.stdout.splitlines()
        parses = next((line for line in lines if line.startswith("parses: ")), None)
        return parses, {line.removeprefix("signature: ") for line in lines if line.startswith("signature: ")}


def smallest(old, new, fails, jobs, progressed=lambda old, new: None):
    """The pair with the lines deleted that `fails` doesn't need."""
    with ThreadPoolExecutor(jobs) as pool:
        progress = True
        while progress:
            progress = False
            pair, tries = candidates(old, new)
            start = 0
            while start < len(tries):
                window = tries[start : start + jobs]
                reduced = [without(old, new, pair, deleted) for deleted in window]
                hit = next((index for index, ok in enumerate(pool.map(fails, reduced)) if ok), None)
                if hit is None:
                    start += len(window)
                    continue
                old, new = reduced[hit]
                progress = True
                progressed(old, new)
                # The units changed: carry on from about the same place.
                pair, tries = candidates(old, new)
                start += hit
    return old, new


def main():
    arguments = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    arguments.add_argument("case", type=Path)
    arguments.add_argument("--base", help="a ref where the pair must not fail this way")
    arguments.add_argument("--signature", help="the failure to keep; the first new one by default")
    arguments.add_argument("--valid", help="a command that must accept each side, such as 'bash -n'")
    arguments.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    arguments.add_argument("--out", type=Path)
    options = arguments.parse_args()

    if options.base and subprocess.run(
        ["git", "grep", "-q", "fn case_signatures", options.base, "--", TEST_FILE], cwd=ROOT
    ).returncode:
        sys.exit(f"{options.base} has no case_signatures test to compare with: merge it first.")

    def build(*ref):
        directory = subprocess.run(
            [ROOT / "scripts/replay-build", *ref], cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True
        ).stdout.strip()
        return str(Path(directory) / "staging_fuzz")

    branch = build()
    base = build(options.base) if options.base else None
    # The replay names the file it failed on in the first line of errors.txt.
    errors = options.case / "errors.txt"
    name = Path(errors.read_text().split("\n", 1)[0].split(" ")[-1]).name if errors.exists() else None
    scratch = ROOT / "target/reduce/scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    case = Case(options.case, name, scratch)
    if options.valid and not case.valid(options.valid, case.old, case.new):
        sys.exit(f"{options.valid!r} doesn't accept the pair as it is")

    parses, signatures = case.run(branch, case.old, case.new)
    if base:
        signatures -= case.run(base, case.old, case.new)[1]
    if options.signature:
        if options.signature not in signatures:
            sys.exit(f"no failure {options.signature!r} among {sorted(signatures)}")
        signature = options.signature
    elif signatures:
        signature = sorted(signatures)[0]
    else:
        sys.exit("the pair doesn't fail" + (f" in a way {options.base} doesn't" if base else ""))
    print(f"keeping {signature}", file=sys.stderr)

    def fails(pair):
        if options.valid and not case.valid(options.valid, *pair):
            return False
        found_parses, found = case.run(branch, *pair)
        if found_parses != parses or signature not in found:
            return False
        return not base or signature not in case.run(base, *pair)[1]

    def progressed(old, new):
        print(f"old {len(old)} lines, new {len(new)}", file=sys.stderr)

    old, new = smallest(case.old, case.new, fails, options.jobs, progressed)

    out = options.out or ROOT / "target/reduce" / options.case.name
    out.mkdir(parents=True, exist_ok=True)
    (out / f"old.{case.extension}").write_text("".join(old))
    (out / f"new.{case.extension}").write_text("".join(new))
    print(f"{out}: old {len(old)} lines, new {len(new)}; {signature}")


if __name__ == "__main__":
    main()
