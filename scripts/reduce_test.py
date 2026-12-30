# /// script
# requires-python = ">=3.9"
# dependencies = ["pytest"]
# ///
"""Tests for reduce.py: `uv run scripts/reduce_test.py`."""

import pathlib
import sys

import pytest

SCRIPTS = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import reduce  # noqa: E402


def lines(text):
    return text.splitlines(keepends=True)


def test_a_line_both_sides_share_is_one_unit():
    old = lines("a\nb\nc\n")
    new = lines("a\nB\nc\n")
    assert reduce.units(old, new) == [(0, 0), (1, None), (None, 1), (2, 2)]


def test_a_block_runs_to_its_closing_line():
    code = lines("fn a() {\n    x();\n\n    y();\n}\nfn b() {}\n")
    assert reduce.blocks(code) == [range(0, 5)]


def test_a_block_without_a_closer_ends_with_its_indentation():
    code = lines("def a():\n    return 1\ndef b():\n    return 2\n")
    assert reduce.blocks(code) == [range(0, 2), range(2, 4)]


def test_deleting_a_shared_block_takes_it_from_both_sides():
    old = lines("fn a() {\n}\nfn b() {\n    1\n}\n")
    new = lines("fn a() {\n}\nfn b() {\n    2\n}\n")
    pair, tries = reduce.candidates(old, new)
    shared = next(deleted for deleted in tries if len(deleted) == 2)
    assert reduce.without(old, new, pair, shared) == (
        lines("fn b() {\n    1\n}\n"),
        lines("fn b() {\n    2\n}\n"),
    )


def test_a_case_keeps_its_line_endings(tmp_path):
    (tmp_path / "old.js").write_bytes(b"a();\r\nb();\n")
    (tmp_path / "new.js").write_bytes(b"a();\r\n\r\nb();\n")
    case = reduce.Case(tmp_path, None, tmp_path)
    written = case.written(case.old, case.new)
    assert (written / "old.js").read_bytes() == b"a();\r\nb();\n"
    assert (written / "new.js").read_bytes() == b"a();\r\n\r\nb();\n"


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-q", "-p", "no:cacheprovider", __file__]))
