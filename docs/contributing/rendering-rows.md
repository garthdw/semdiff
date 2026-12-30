---
title: Row rules
description: How semdiff marks the lines inside a block, which words it highlights, and what it treats as unchanged.
page_type: reference
weight: 15
---

# Row rules

A block consists of rows, each with a marker, a space and the text of one line. There are no line numbers. [Rendering rules](rendering.md) covers the headings around the rows.

| Marker | Meaning |
|--------|---------|
| `-` | Removed. |
| `+` | Added. |
| `~` | Changed in part, and shown once. |
| `‹`, `›` | Moved inside the entity: where it was, and where it is. |
| none | Unchanged. |

Without colour, changed text appears as `[-removed-]` and `{+added+}`, as in `git diff --word-diff`.

## Changed lines

When a line pairs with its new version, the change decides its rows:

| Change | Rows |
|--------|------|
| Only gained text | One `~` row: the new line, with the additions marked. |
| Only lost text | One `~` row: the old line, with the removals marked. |
| One piece replaced by another | One `~` row, with the new piece directly before the old one. |
| Several changes, with more text kept than changed | One `~` row. |
| Mostly changed | A `-` row directly followed by a `+` row, without marks inside them. |

```semdiff
~ export function formatPrice(cents: number{+, currency = "$"+}): string {
~   return {+currency+}[-"$"-] + (cents / 100).toFixed(2);
```

The comparison of kept and changed text counts characters other than whitespace. Two rules take priority over it:

- When the first word of the line changed on both sides, such as `log(id);` to `if (id) {`, the two lines are separate statements, and become a `-` and a `+` row.
- When each change replaces one name with another around the same punctuation, the line stays one `~` row: `~ {+s+}[-c-].{+Side+}[-Radius-] *= factor`.

A line that keeps under half of its tokens has no partner when a line it shares them with has a better match (`edited_beside_replaced`). The added `log` line has a `2` too, but the old `pay` line belongs with the new one:

```semdiff
~   pay({ id: 1, total: cart.total[-, retries: 2-] });
-   close(cart);
+   log({ level: 2, size: cart.size });
```

Lines without a partner come in groups, removed lines before added lines. Siblings that now take more lines each keep their own group (`tsx_reflow_neighbours`).

### Rewritten code

An unbroken run of `-` and `+` rows shows all its removed lines and then all its added lines, without marks, even when some of the lines have a partner (`rust_rewritten_branch`):

```semdiff
-   if let Some(place) = self.place {
-     self.place = place.checked_sub(1);
-     let item = self.place.and_then(|at| saved.iter().rev().nth(at));
-   }
+   let older = key == Key::Up;
+   let saved = saved.iter().rev();
```

- A `~` row or an unchanged line ends the run.
- Statements that touch are one run, even when that puts the rows of a change unit apart (`rust_interwoven_statements`).
- A moved line is part of the run only between lines of one change unit.
- An edited line at the start or end of its statement, with marks on both its rows, keeps its place and its marks (`rust_edits_beside_lines`). With `emphasis = false` there are no marks to compare, so it joins the run.

### Added lines first

With `changed_lines = "added-first"`, the `+` rows of each run come before its `-` rows. When an edited line keeps its place beside the run, its two rows swap places. Only the order differs, so marks, moves and change units stay the same.

### Smaller marks

- When the new text starts or ends with the old text, or the reverse, semdiff marks only the difference: `return 3{+3+};`.
- When only the number at the end of a word changed, semdiff marks only its digits: `es202{+2+}[-0-]`.
- Neighbouring changes and the whitespace between them merge into one mark: `{+, currency = "$"+}`.
- A mark that continues on the next line starts after that line's indentation.
- When the file gained or lost its last line break, `⏎` marks it: `~ three{+⏎+}`. A line that also moved shows only as a move (`eof_line_beside_moves`).

## Rows without marks

A mark tells the reader that the rest of the line stayed the same. semdiff leaves marks out where that would mislead:

- On a line that is wholly added or removed.
- In a run of `-` rows with no `+` row beside it, or the reverse.
- In a run that has both, when only one side would have marks.
- In [rewritten code](#rewritten-code).

## Code on more or fewer lines

When one line became several, or several became one, semdiff draws the new lines once and marks in place what they gained and lost (`tsx_value_in_reflow`, `reflow_with_comma`):

```semdiff
~     <Button [-compact-]
~       variant="{+danger+}[-plain-]"
        onClick={onClear}
+       aria-label="Remove every item"
      >
```

A joined line shows what each old line lost (`joined_without_argument`):

```semdiff
~   call(first, [-second,-] third[-,-]);
```

- Text lost where the new code has a line break goes at the end of the line above it, unless the line below has new text in its place.
- A new line that kept no word is a `+` row.
- When the run changed as much as it kept, or a line would have more than four changes, the old lines are `-` rows and the new lines are `+` rows. The same goes for a run that kept its code in another order, that lost text which is new on another line, or whose first word changed.

## Moved lines

Lines that leave one place in an entity and appear in another are `‹` and `›` rows (`statement_moves`).

- The lines have to match, except for their indentation and a `,` or `;` at the end of the last one.
- The run has to contain code, not only brackets.
- A run directly after its own copy is a change of indentation, and not a move.
- Two lines that swapped places are moves too.
- A statement outside every entity that moved past an entity shows both rows even when git keeps its line, as staging its unit moves it (`import_and_call_swapped_around_const`).

## Unchanged lines

- Three lines of context surround each change, or the number in `--context`.
- `⋯ 8 unchanged lines` replaces the rest, even when it hides only one line.
- A line keeps its place as context when all its tokens matched, although its indentation or line breaks changed. Wrapping code in an `if` therefore marks only the new lines (`wrap_in_if`, `tsx_wrap`).
- A line removed and added again with the same text is context when git keeps it.
- A blank line that git keeps is context, and the lines on each side of it pair separately (`md_blank_line_paired_below_quote`). The exceptions are a blank line that a change unit stages where git changes no other like it, and one that lies between the two ends of a pair of code lines. Two ends in different change units don't count as a pair here, because each unit draws its own (`else_unwrapped_above_blank_line`).

## Words

semdiff compares code by token. It compares text inside strings, comments, docstrings, JSX, HTML and Markdown by word, with punctuation separate:

```semdiff
~     "@acme/component-styles": "^2.{+12.0+}[-10.1-]",
```

- Punctuation alone between two changes is part of them, which is why `12.0` is one mark.
- Code inside an interpolated string still counts by token.
- A change of spacing inside a string is a change. A change of its indentation is not.
- In JSON, a comma between entries is not a change by itself.
- In HTML, whitespace that shows on the page is a token: a mark can hold a space alone (`html_inline_space`, `html_pre`).
- In an unordered list, items match by name. [Languages](../languages.md) says which lists count.

## Colours

| Part | Dark theme | Light theme |
|------|------------|-------------|
| `-` row, and the `~` of a row that only lost text | `#ff9999` | `#961820` |
| Removed text | background `#a3303c` | background `#ffa0a0` |
| `+` row, and a `~` row that only gained text | `#98e098` | `#146428` |
| Added text | background `#2e8b4a` | background `#96dca0` |
| `~` of a row that both lost and gained text | `#ff9e57` | `#bc4c00` |

- After its `~`, a row that lost text keeps the terminal's own text colour. Its removed text has a line through it, in red.
- `›` rows are amber, and `‹` rows a fainter amber.
- With `emphasis = false`, marked text takes the colour of its row instead of a background, and the rest of the row keeps the terminal's colour. Marked whitespace keeps its background, as it has no text to colour.

## Change units

When a program asks for [row records](row-records.md), a margin numbers the change units:

```semdiff
── Cart L15–22
u1 ─ ~   addItem(item: Item{+, quantity = 1+}): void {
u2 ┌ ~     if ([-item.-]quantity <= 0) {
   │ -       throw new Error("invalid quantity");
   │ +       warn("invalid quantity for " + item.name);
   │ +       return;
   └       }
u3 ─ ~     this.items.push({+{ ...+}item{+, quantity }+});
```

- A unit of one row gets `─`. A longer one gets a bracket.
- A unit whose rows are apart gets a bracket, with its number, for each run.
- A unit is one changed statement, key, item or paragraph. Neighbouring units stay separate.
- A statement that changed only inside one of its blocks has no unit of its own. Its rows around the block are context, and each statement in the block that changed is a unit.
- A block put around statements or taken away, such as an `if`, is one unit with the edits inside it and a new comment directly above it.
- A statement that moved within a body, or outside every entity, is one unit: its `‹` and `›` rows, and those of the statements next to it that moved with it.
- A move with other changes is a unit without rows. The heading stands for it.
- Blank lines stage with the change below them. Where git changes the one below the change instead, that one is the changed row (`blank_lines_beside_units`). Git can also keep the blank line and change the line it moved past. The changed row still gets the unit that stages it.
- The rows of a unit show exactly what staging it changes.
