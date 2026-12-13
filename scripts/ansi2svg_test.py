# /// script
# requires-python = ">=3.9"
# dependencies = ["pytest"]
# ///
"""Tests for ansi2svg.py: `uv run scripts/ansi2svg_test.py`."""

import pathlib
import re
import subprocess
import sys
import xml.etree.ElementTree as ElementTree

import pytest

SCRIPTS = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import ansi2svg  # noqa: E402

FIXTURE = SCRIPTS.parent / "tests/fixtures/screenshot/attributes.txt"
SVG = "{http://www.w3.org/2000/svg}"


def styled(params):
    look = ansi2svg.apply(ansi2svg.Look(), params)
    return {name: value for name, value in vars(look).items() if value}


@pytest.mark.parametrize(
    "params, expected",
    [
        ("9", {"strike": True}),
        ("8", {"hidden": True}),
        ("21", {"underline": ansi2svg.DOUBLE}),
        # tmux writes attribute codes of 10 and up as tens:units.
        ("4:3", {"underline": ansi2svg.CURLY}),
        ("4:5", {"underline": ansi2svg.DASHED}),
        ("5:3", {"overline": True}),
        ("4:3;58:5:33", {"underline": ansi2svg.CURLY, "underline_colour": "#0087ff"}),
        ("58;2;255;0;0", {"underline_colour": "#ff0000"}),
        ("38:2::1:2:3", {"fg": "#010203"}),
        ("38:2:1:2:3", {"fg": "#010203"}),
        ("48;5;33;1", {"bg": "#0087ff", "bold": True}),
        # An unknown colour form takes nothing after it.
        ("38;1", {"bold": True}),
        ("48;9;4", {"strike": True, "underline": ansi2svg.SINGLE}),
        ("38;5;300", {"fg": "#eeeeee"}),
        ("38;2;300;0;0", {"fg": "#ff0000"}),
        ("38;2;1;2", {}),
        ("1;0", {}),
    ],
)
def test_apply(params, expected):
    assert styled(params) == expected


def runs(line):
    [(row, _)] = ansi2svg.parse(line)
    return [(start, end, cells) for start, end, cells, _ in row]


def test_other_escape_sequences_take_no_cells():
    line = "\x1b[2Ka\x1b]8;;https://example.com\x1b\\b\x1b]8;;\x1b\\"
    assert runs(line) == [(0, 2, [[0, "a"], [1, "b"]])]


def test_stray_control_characters_are_dropped():
    assert runs("a\x1b") == [(0, 1, [[0, "a"]])]


# Cell columns as tmux 3.8 gives them (`#{cursor_x}` after printing each).
@pytest.mark.parametrize(
    "line, cells",
    [
        ("éx", [[0, "é"], [1, "x"]]),
        ("é​x", [[0, "é​"], [1, "x"]]),
        ("กิx", [[0, "กิ"], [1, "x"]]),
        ("a­x", [[0, "a"], [1, "­"], [2, "x"]]),
        ("❤️x", [[0, "❤️"], [2, "x"]]),
        ("\U0001f468‍\U0001f469x", [[0, "\U0001f468‍\U0001f469"], [2, "x"]]),
        ("\U0001f1fa\U0001f1f8x", [[0, "\U0001f1fa"], [1, "\U0001f1f8"], [2, "x"]]),
    ],
)
def test_cells_match_tmux(line, cells):
    [(_, _, actual)] = runs(line)
    assert actual == cells


def test_combining_mark_joins_its_base_across_a_style_change():
    assert runs("\x1b[31me\x1b[4ḿx") == [(0, 1, [[0, "é"]]), (1, 2, [[1, "x"]])]


@pytest.mark.parametrize(
    "ch, arms",
    [
        ("─", {"l": "light", "r": "light"}),
        ("╒", {"d": "light", "r": "double"}),
        ("╽", {"u": "light", "d": "heavy"}),
        ("┹", {"l": "heavy", "u": "heavy", "r": "light"}),
        ("╩", {"u": "double", "l": "double", "r": "double"}),
    ],
)
def test_box_arms_from_names(ch, arms):
    assert ansi2svg.ARMS[ch] == arms


def test_box_arcs_dashes_and_diagonals():
    assert ansi2svg.ARCS["╭"] == {"d": "light", "r": "light"}
    assert ansi2svg.DASH_LINES["┅"] == ("heavy", 3, "r")
    assert "╱" not in ansi2svg.ARMS and "╱" not in ansi2svg.ARCS


def test_double_corner_lines_meet():
    gap, double = ansi2svg.GAP, ansi2svg.LINE_WIDTHS["double"]
    # ╔'s right arm: the outer line reaches the far side of the down arm's
    # outer line, the inner line stops on the down arm's inner line.
    assert ansi2svg.arm_lines(ansi2svg.ARMS["╔"], "r") == [
        ("u", pytest.approx(-(gap + double / 2))),
        ("d", pytest.approx(gap - double / 2)),
    ]


def test_corner_arm_reaches_across_the_line_it_meets():
    # ┍: the heavy right arm covers the light down arm's width, no more.
    [(side, start)] = ansi2svg.arm_lines(ansi2svg.ARMS["┍"], "r")
    assert side is None
    assert start == pytest.approx(-ansi2svg.LINE_WIDTHS["light"] / 2)


@pytest.fixture(scope="module")
def rendered(tmp_path_factory):
    target = tmp_path_factory.mktemp("svg") / "attributes.svg"
    subprocess.run([sys.executable, "-I", str(SCRIPTS / "ansi2svg.py"), str(FIXTURE), str(target)],
                   check=True)
    return ElementTree.parse(target).getroot()


def test_fixture_has_no_leaked_escape_codes(rendered):
    text = "".join(span.text or "" for span in rendered.iter(f"{SVG}tspan"))
    assert not re.search(r"\d[;:]?\d*m", text), text
    assert "hidden" not in text


def test_fixture_draws_every_decoration(rendered):
    lines = list(rendered.iter(f"{SVG}line"))
    assert any(line.get("stroke-dasharray") == "1,2" for line in lines)
    assert any(line.get("stroke-dasharray") == "4,2" for line in lines)
    assert any(line.get("stroke") == "#ff0000" for line in lines)
    # Strikethrough, in the run's own colour, sits above the baseline.
    assert any(line.get("stroke") == ansi2svg.BASIC[1] for line in lines)


def test_fixture_box_lines_are_one_path_per_colour_and_weight(rendered):
    # Curly underlines are the only other paths, and the only ones with `q`.
    strokes = [(path.get("stroke"), path.get("stroke-width"), path.get("opacity"))
               for path in rendered.iter(f"{SVG}path") if "q" not in path.get("d")]
    assert strokes and len(strokes) == len(set(strokes))


@pytest.mark.parametrize("columns, cells", [("0", 3), ("10", 10)])
def test_columns_is_a_least_width(tmp_path, columns, cells):
    source, target = tmp_path / "in.txt", tmp_path / "out.svg"
    source.write_text("abc\n")
    subprocess.run([sys.executable, "-I", str(SCRIPTS / "ansi2svg.py"), str(source), str(target),
                    "", columns], check=True)
    width = ElementTree.parse(target).getroot().get("width")
    assert width == f"{ansi2svg.PAD * 2 + cells * ansi2svg.CELL_W:.0f}"


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-q", "-p", "no:cacheprovider", __file__]))
