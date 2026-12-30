"""Record the example under "Try the settings" in docs/configuration.md.

usage: python3 scripts/docs_settings.py

Runs semdiff on the cart fixture with each `syntax`, `emphasis` and
`changed_lines`, and writes the rows that the page shows to
docs-site/assets/semdiff-settings.html, with a class for each colour that
docs-site/assets/css/custom.css gives a value.
scripts/docs-images runs it. Fails when the page's example is out of date.
"""

import html
import itertools
import os
import pathlib
import re
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor

import ansi2svg

ROOT = pathlib.Path(__file__).resolve().parent.parent
PAGE = ROOT / "docs/configuration.md"
OUT = ROOT / "docs-site/assets/semdiff-settings.html"

# A colour of its own for each setting, to tell which one painted a run.
SETTINGS = {
    f"#0000{number:02x}": f"{side}_{part}"
    for number, (side, part) in enumerate(
        [*itertools.product(["removed", "added"], ["foreground", "background", "emphasis"]),
         ("mixed", "foreground"), ("moved", "foreground"), ("renamed", "foreground")], start=1)
}
# `Highlight::sgr` for the dark theme in crates/semdiff-render/src/render/highlight.rs.
SYNTAX = {
    "#7f848e": "comment", "#c678dd": "keyword", "#98c379": "string", "#d19a66": "number",
    "#e5c07b": "type", "#61afef": "function", "#56b6c2": "property",
}
CLASSES = {colour: "sd-" + name.replace("_", "-") for colour, name in {**SETTINGS, **SYNTAX}.items()}


def example(config, *arguments):
    output = subprocess.run(
        [ROOT / "scripts/example", "cart", "--staged", "--config", config, *arguments, "--", "src/cart.ts"],
        check=True, capture_output=True, encoding="utf-8", env={**os.environ, "SEMDIFF_CONFIG": ""},
    ).stdout
    # scripts/example puts a title above semdiff's output.
    return output.split("\n", 1)[1]


def markup(look, text):
    classes = [CLASSES[colour] for colour in (look.fg, look.bg) if colour]
    classes += [f"sd-{name}" for name in ("bold", "dim", "strike") if getattr(look, name)]
    text = html.escape(text, quote=False)
    return f'<span class="{" ".join(classes)}">{text}</span>' if classes else text


def main():
    shown = re.search(r"^```semdiff \{settings=true\}\n(.*?)\n```$", PAGE.read_text("utf-8"), re.S | re.M)[1]
    with tempfile.NamedTemporaryFile("w", suffix=".toml") as config:
        config.write("[colors]\n" + "".join(f'{name} = "{colour}"\n' for colour, name in SETTINGS.items()))
        config.flush()
        if not example(config.name, "--color=never").startswith(shown + "\n"):
            raise SystemExit(f"{PAGE}: the example under 'Try the settings' is out of date")

        def record(setting):
            syntax, emphasis, order = setting
            flag = "--emphasis" if emphasis == "true" else "--no-emphasis"
            rows = ansi2svg.parse(example(config.name, "--color=always", f"--syntax={syntax}", flag, f"--changed-lines={order}"))
            lines = [
                "".join(markup(look, "".join(text for _, text in cells)) for _, _, cells, look in runs)
                for runs, _ in rows[:shown.count("\n") + 1]
            ]
            state = f'data-syntax="{syntax}" data-emphasis="{emphasis}" data-changed-lines="{order}"'
            return f"<template {state}>" + "\n".join(lines) + "</template>\n"

        settings = itertools.product(["off", "added", "all", "faded"], ["true", "false"], ["removed-first", "added-first"])
        with ThreadPoolExecutor(4) as pool:
            states = list(pool.map(record, settings))
    OUT.write_text("".join(states), "utf-8")


if __name__ == "__main__":
    main()
