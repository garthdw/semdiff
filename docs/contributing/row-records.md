---
title: Row records
description: The escape sequences that tell a program which lines, entity and change unit each row of semdiff's output shows.
page_type: reference
weight: 20
---

# Row records

A program that displays semdiff's output can ask for a record in front of each row. With the records, it can stage what the user selects, or open the right line in an editor. poorgit works this way.

The records extend [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec), a convention for diff tools. The `e`, `s` and `b` records are [extensions](https://github.com/garthdw/osc1717e/blob/main/docs/extensions.md) to it. Terminals ignore them all.

## Asking for records

Set `OSC1717=V1` in semdiff's environment. A program that also reads other versions can list them, as in `OSC1717=V1,V2`. The output then starts with a handshake, even when there is nothing to show:

```text
ESC ] 1717 ; 1 BEL
```

The handshake lets a program run semdiff on empty input to find out whether it sends records. semdiff also adds the margin with [change units](rendering-rows.md#change-units).

## Format

```text
ESC ] 1717 ; 1 ; <type> ; <field> ; <field> ; <file> BEL
```

There are no spaces in the actual record. `<file>` is the path from the root of the repository. It comes last, because it can contain `;`. A row can have several records.

| Type | Fields | The row shows |
|------|--------|---------------|
| `f` | both empty | The header of a file. |
| `c` | new line, empty | An unchanged line. |
| `a` | new line, empty | An added line. |
| `d` | new line, old line | A deleted line. |
| `e` | new range, old range | A range of changed lines. |
| `s` | unit, entity ID | Part of an entity. |
| `b` | entity ID, breadcrumb | The heading of an entity. |

Skip records of a type you don't know.

### Deleted lines

The new line of a `d` record is the place in the new file where the line would be, as git's hunk header gives it. Use it to open an editor, and use the old line to stage.

### Ranges

An `e` record stands for changes that the row covers together, such as `24-26`. Ranges count from 1 and include their last line. Either range can be empty.

- A `~` row covers its old and its new line. It leaves one out when git's diff doesn't change it, or when another entity stages it, such as the function that a changed constant moved out of.
- An unmarked row covers all the old lines that its new line joins. When code is laid out over more lines than it had, the extra rows at its end cover only their new lines.
- A heading covers every changed line of its entity. Whole-added and whole-deleted entities use their own line range (minus separately shown members). A moved entity uses its old and its new range in the same way, also where git's diff leaves a line of the move unchanged. A declaration can move between a statement and a whole-added or whole-deleted entity, and each then stages its own end. The declaration's heading covers only the statement's end, and the entity's heading covers the other. Between two statements, the heading covers both ends. A member that leaves a class that moves too has its own ranges, and the class leaves them out. A moved entity also leaves out a line that a change unit of another entity edits, such as one that gains trailing spaces. Other entities use one record per run of changes in git's diff. When git leaves out the code at one end of a change, because it matches that code with a copy elsewhere, the records compare the two ends of the change instead. That happens when a class is renamed and a new class takes its old name.
- No row covers a line that git's diff changes and staging doesn't. When a class moves below a function, git can show the function as moved above the class instead. semdiff shows one of the two as moved, and the other one as unchanged. In the same way, a line that a change unit has on both sides is unchanged, even when git matches it with a copy elsewhere. Of two lines with the same text, a row can therefore name the one that git's diff leaves alone. To stage it, use the `s` record.

For entities that changed in place, the line numbers are git's. Git can match the closing brace of one function with that of another, so staging the lines of an `e` record can leave a stray brace. To stage an entity or a unit, use the `s` record and `semdiff stage` instead.

### Entities and units

An `s` record comes first among the records of its row. It appears on every row of an entity's block, except `⋯` rows.

- The unit is empty for a row outside every unit. On a heading, a number means that the heading stands for that unit, such as a move. So does the heading of a collapsed entity for its one unit without rows, such as a rename.
- A declaration inside a statement, such as a function inside an `if`, stages with that statement. When one unit stages the statement, the heading of the declaration has the entity ID and the unit of the statement. If the entity of that unit is collapsed, no row shows the statement, so the heading also covers the lines of the unit.
- The entity ID is percent-encoded. Decode it before you pass it to `semdiff stage --entity`.
- A file that doesn't support staging by entity has no `s` records.

### Breadcrumbs

A `b` record follows the `s` record of a heading. It also follows the one of a blank line that stages with a nested entity, because that row can come before the heading. It holds the names in the heading, such as `Cart › addItem`, percent-encoded. Use it as a title. Don't split the entity ID instead, because names can contain `::`.

## Staging a selection

1. Find the `s` record of the selected row, and decode the entity ID.
2. Run [`semdiff stage`](../command-line.md#semdiff-stage) with the ID, and with the units if the user selected units.
3. Render again. IDs and unit numbers can differ after each change you stage.

If `semdiff stage` fails, show its message: it has staged nothing.
