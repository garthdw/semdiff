---
title: Reading a diff
description: What the headings, markers and colours in semdiff's output mean, with an example of each.
page_type: concept
weight: 20
---

# Reading a diff

semdiff groups a file's changes by **entity**: a function, class, method, configuration key or Markdown section. Each changed entity gets a heading, and semdiff highlights only the words that changed.

The screenshots here show semdiff's default [colours](#colours) in a dark terminal. Without colour, such as in a file, semdiff marks removed text as `[-this-]` and added text as `{+this+}`.

## The top of a file

![The top of src/cart.ts: TypeScript, 9 entities. Below it, Cart › clear in amber has moved, removeItem in cyan is now deleteItem, and Cart › total in grey has new formatting](media/file-header.png)

The first line names the file, its language and how many entities changed. The second lists the entities that need no reading, because nothing inside them changed:

| Symbol | Meaning |
|--------|---------|
| `→` | Renamed. |
| `↕` | Moved. |
| `≡` | Only the formatting changed, or only the order of items whose order has no effect. |

## Entity headings

```text
── Cart L15–22
```

A heading gives the entity's parents, separated by `›`, and its lines in the new file. It leaves out the name of the entity itself when the first line below the heading shows it. After the lines, a heading says what else happened:

| Heading | Meaning |
|---------|---------|
| `── Cart L42–44 added` | The entity is new. |
| `── L8–10 deleted` | The entity no longer exists. The lines are those of the old file. |
| `── Cart › removeItem → deleteItem L24–26 renamed, body unchanged` | Only the name changed. |
| `── Cart › clear moved L35 → L11, unchanged` | The entity moved within the file. |
| `── Circle › scale → Square › scale moved L10 → L16, unchanged` | The entity moved to another parent. |
| `── Cart › total L28–32 formatting only` | Only whitespace or line breaks changed. |

Code that belongs to no function or class, such as imports, appears under the name `module`. In JSON, YAML and TOML it is `top level`, and in Markdown `intro`.

A count such as `↳ 3 consumers · 1 test` after a heading tells you who uses the entity. [Consumers](consumers.md) explains it.

## Line markers

| Marker | Meaning |
|--------|---------|
| `-` | A removed line. |
| `+` | An added line. |
| `~` | A line that changed in part. It appears once, with the changes marked inside it. |
| `‹` | A line that moved away from here. |
| `›` | A line that moved to here. |
| none | An unchanged line, for context. |

### Lines that changed in part

A `~` line saves you from comparing a `-` line and a `+` line by eye:

![Two lines marked ~. In the first, the new parameter has a green background. In the second, currency has a green background, and the old dollar string after it a red one with a line through it](media/changed-in-part.png)

The first line gained a parameter. On the second, `currency` replaced `"$"`. New text comes before the text it replaces, so the line reads as the code now stands.

When most of a line changed, a `~` line would be hard to read. semdiff then shows the old line and the new one, without highlights:

![A red line marked - that throws an error, above a green line marked + that calls warn](media/replaced-line.png)

### Lines that moved

When lines move inside an entity, semdiff marks where they were and where they are now:

![The line that declares names appears twice in amber: dimmed and marked ‹ above an if statement, and bright and marked › below it. The lines around it are grey](media/moved-line.png)

### Hidden lines

```text
  ⋯ 8 unchanged lines
```

semdiff shows three unchanged lines around each change and counts the rest. To show more, pass `--context`, such as `-U 10`.

## Wrapped code

Putting an `if` around existing code indents every line inside it. semdiff shows only the lines that you added:

![The first and last lines of an if statement are green and marked +. The line inside it is grey, without a marker](media/wrapped-code.png)

In Python, where indentation decides what a line belongs to, a line that leaves its block counts as a change.

## Colours

| Colour | Meaning |
|--------|---------|
| Green background | Added text. |
| Red background with a line through it | Removed text. |
| Green line | An added line, or one that only gained text. |
| Red line | A removed line. |
| Amber | A move. |
| Cyan | A new name. |
| Grey | Context, line numbers and formatting. |

You can change the colours, or turn the backgrounds off, in the [configuration](configuration.md).

## Files shown line by line

Some files appear as a plain line diff, without entities. The first line of the file gives the reason:

| First line ends in | Reason |
|--------------------|--------|
| `line diff` | semdiff has no parser for the language, or you turned it off. |
| `syntax error, line diff` | A syntax error makes the entities unreliable. An error inside one entity affects only that entity. |
| `too slow to parse, line diff` | Parsing one version took longer than half a second. |
| `new file` or `deleted file` | There is no other version to compare with. |

In a plain line diff, semdiff still marks the words that changed. Where it can, it names the enclosing blocks from the indentation:

![A heading reads menu › main › items. Below it, in a line marked ~, the new key x has a green background and the old key q a red one](media/line-diff.png)

## Images

semdiff shows the old and new version of a PNG, JPEG, GIF, WebP or SVG side by side, with their sizes. kitty and Ghostty show the real image. Other terminals show an approximation made of coloured blocks:

![The old and new versions of assets/shapes.png side by side, drawn in coloured blocks. The header gives the size of each](media/image-preview.png)
