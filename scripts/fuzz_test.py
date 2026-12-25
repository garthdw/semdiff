# /// script
# requires-python = ">=3.9"
# dependencies = ["pytest"]
# ///
"""Tests for fuzz.py: `uv run scripts/fuzz_test.py`."""

import pathlib
import sys

import pytest

SCRIPTS = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import fuzz  # noqa: E402

OUTPUT = """
known failures passed over, by open case:
    12  const_moved: module staging: rows show -[] +[]
     3  if_moved: function staging: rows show -[…] +[]

Test failed: new failure: class staging: <id> changes nothing
: fuzz.ts::class::A []: after
=== fuzz.ts before
class A {}

=== after

class A {}
===.
minimal failing input: (old, new) = (
"""

SOURCE = """replayed!(
    fixed: [
        await_it_added,
    ],
    open: [
        bom_added,
        crlf_became_lf, // #7
    ],
);
"""


def test_a_failure_keeps_the_exact_texts():
    assert fuzz.failure(OUTPUT) == (
        "class staging: <id> changes nothing",
        "ts",
        "class A {}\n",
        "\nclass A {}",
    )


def test_a_panic_is_no_new_failure():
    assert fuzz.failure("Test failed: index out of bounds\nminimal failing input") is None


def test_known_failures_are_counted_by_case():
    assert fuzz.passed_over(OUTPUT) == {"const_moved": 12, "if_moved": 3}


def test_a_case_that_others_cover_is_dropped():
    found = {
        "a": (10, {"a"}),
        "b": (90, {"a", "b"}),
        "c": (50, {"c"}),
        "d": (40, {"c", "d"}),
    }
    assert sorted(fuzz.cover(found)) == ["b", "d"]


def test_an_open_case_goes_in_order_with_its_issue():
    source = fuzz.with_open_case(SOURCE, "const_moved", 1)
    assert "        bom_added,\n        const_moved, // #1\n        crlf_became_lf, // #7\n    ]" in source


def test_a_name_is_used_once():
    for name in ("await_it_added", "crlf_became_lf"):
        with pytest.raises(SystemExit):
            fuzz.with_open_case(SOURCE, name, None)


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-q", "-p", "no:cacheprovider", __file__]))
