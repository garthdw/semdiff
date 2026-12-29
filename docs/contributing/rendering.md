---
title: Rendering rules
description: What semdiff draws for a file and its entities, including headings, blocks, collapsing and fallbacks.
page_type: reference
weight: 10
---

# Rendering rules

These rules define semdiff's output. [Row rules](rendering-rows.md) covers the lines inside a block. [Reading a diff](../reading-a-diff.md) explains the result to users.

The snapshots in `crates/semdiff-render/tests/snapshots` hold the code to these rules. Agree on a change to a rule before you change the code, and update this page with it. Each rule names a fixture that shows it, which you can run with `scripts/example <fixture>`.

## File header

```semdiff
src/cart.ts · TypeScript · 9 entities

  ↕ Cart › clear   → Cart › removeItem⇢deleteItem   ≡ Cart › total
```

- The first line gives the path, the language and the number of changed entities. A renamed file shows both paths, `src/old_name.ts → src/new_name.ts`.
- The list names only the entities whose block shows no rows, because semdiff found a rename, a move or new formatting and no other change. The other blocks name themselves.
- `--width` sets where the list wraps.
- `--no-header` drops the line and the list. A binary file keeps its header, as it has nothing else to show.

| Change | Plain | Nerd Font | Colour |
|--------|-------|-----------|--------|
| Modified | `*` | U+F459 | none |
| Added | `+` | U+F457 | green |
| Deleted | `−` | U+F458 | red |
| Renamed | `→` | U+F45A | cyan |
| Formatting only | `≡` | U+F474 | dim |
| Moved | `↕` | U+F443 | amber |

The modified symbol is `*`, because `~` already marks rows.

## Blocks

Each changed entity gets a block: a heading, then its changed rows with context. Blocks follow the order of the new file. A module block goes where its first change is.

- A class gets no block when all its changes are inside members that have their own.
- Consecutive top-level added entities separated only by blank lines share one heading spanning their lines (such as `── L2–8 added`), when each is named by its first row and carries no other status, nested blocks, or consumer counts (`added_above_syntax_error`, `salvaged_below_insert`). Blank lines between them stay blank.
- A member's block sits inside its parent's block when both have rows, indented by two columns (`nested_in_statement`, `md_prose`). The parent's rows continue after it.
- semdiff never counts the lines of a nested block as unchanged lines.
- When every row of a block starts with the same 16 or more columns of indentation, semdiff removes that indentation. Rows keep their indentation relative to each other.

### Lines staged with an added or deleted entity

`semdiff patch` can stage a line outside an entity with it. When git deletes a stray `/**` along with the function above it, the `/**` goes with that function (`stray_doc_comment_opener`). The block of an added or deleted entity therefore also shows each line with code that it stages next to it, with the blank lines between:

```semdiff
── L3–5 deleted
- function clear(cart: string[]): void {
-   cart.length = 0;
- }
- 
- /**
```

- The heading keeps the lines of the entity itself.
- The module entity has no block for such a line, as it doesn't stage it.

### Module blocks

Text outside every entity belongs to the module entity. Its name is `module` in code, `top level` in JSON, YAML, TOML and CSS, `page` in HTML and `intro` in Markdown.

Its lines are often far apart, so semdiff splits the block where it would hide lines in between (`module_only`). Each part has its own heading with its own lines. When only whitespace between entities changed, the heading adds `whitespace between entities` (`crlf_file`).

### Fields

In JSON and YAML, a changed field is a row of its parent's block, without a heading (`json_keys_rows`). Two or more changed fields share a block even when nothing else in the parent changed. One changed field alone keeps its own block.

A renamed field is a `~` row with the change to its key marked, and doesn't collapse.

## Headings

```semdiff
── Cart › removeItem → deleteItem L24–26 renamed, body unchanged
```

A heading holds the breadcrumb, the lines in the new file and what happened. For a deleted entity, the lines are those of the old file.

- The heading leaves out the entity's own name when the first row of the block shows it.
- The name stays when the block starts with a `⋯` row, when the entity moved or has a new name, and when the name is an index such as `ports[2]`.
- The file's path comes first when the output covers more than one file.
- The breadcrumb skips a parent that only holds nested entities. The entity around it gets `{}`.
- In JavaScript and TypeScript, an entity declared inside a call argument adds the enclosing call and object keys before its own name (such as `widgets.use › options › heading`), without changing its parent or ID.

| Change | Text after the breadcrumb |
|--------|---------------------------|
| Added or deleted | `L42–44 added`, `L8–10 deleted` |
| Renamed | `L24–26 renamed, body unchanged`, with `old → new` in the breadcrumb |
| Moved | `moved L35 → L11, unchanged` |
| Reformatted | `L28–32 formatting only` |
| Reordered | `L5–14 reordered` |

- When entities change places, the fewest that explain the new order read as moved. Of sets as small, it is the one whose lines moved furthest. Once a file is partly staged, both halves name the entities that moved between `HEAD` and the working tree, so staging one doesn't turn another into a move (`class_members_reversed`).
- A moved entity doesn't read `unchanged` when one of its members changed (`moved_class_member_deleted`).
- In colour, the words of a move are amber and those of a rename cyan. The lines and the rest are dim.

### Counts of consumers

```semdiff
── L1–3  ↳ 3 consumers · 1 test · 1 possible
```

- Counts come last in the heading, in dim text. They cover direct uses only.
- semdiff leaves out a count of zero, and the whole text when all are zero or unknown.
- `possible` appears when the answer is incomplete. Above 99 it reads `99+ possible`.
- A deleted entity reads `↳ ~1 consumer still references it`. The `~` marks a match by name.

## Collapsed entities

An entity with only a new name, place or format collapses to its heading. The `[collapse]` settings turn this off for each kind.

- A change to the entity's own name is not a change to its body. This includes the last part of a qualified name, and the type of a Rust `impl` (`rust_type_rename`).
- A deleted entity shows all its lines. With `deleted = true`, it shows the first and a count.

### Moves to another parent

A heading isn't enough to show where such an entity went, so its block shows the place (`move_between_classes`):

```semdiff
── Circle › scale → Square › scale moved L10 → L16, unchanged
  export class Square {
  ⋯ 3 unchanged lines
+ 
›   scale(factor: number): void {
  ⋯ 2 unchanged lines
  }
```

- The rows are the parent's first line, the entity's first line marked `›`, and the line after it. The parent's line is context, even where git's diff adds it because the parent changed places with another entity (`lone_class_member_moved`).
- When the parent is new, its own block already shows the place, so the heading stands alone.
- An entry that moved within a list whose order matters also shows the entry above it. In CSS the order of all rules matters, so a rule that moved at the top level shows the rule above it too (`css_rule_order`). Neither shows when lines between the two changed, because the `⋯` row would call them unchanged.
- An entity added to a parent that was already there shows its place in the same way (`go_consts`).
- Renaming a parent doesn't move its members.
- An HTML element put around others doesn't move them either (`html_wrap_entities`). Its block shows its two tags, with a `⋯` row for each entity between them.

### Members that moved in or out

When an entity is new or deleted, one of its members can come from elsewhere or survive elsewhere. The member has its own block, and one dim row stands in its place:

```semdiff
  ⋯ area, moved to Circle
  ⋯ label, moved from Circle
```

A line with code of the entity itself is always shown, also when a member shares it. The dim row then follows that line (`one_line_class_member_moved`):

```semdiff
- export class Tax { rate(): number { return 0.2; } }
  ⋯ rate, moved to Order
```

When both changed, each has a block with that line, and only its own change marked in it (`one_line_class_and_member_edited`). A member added or deleted whole shows all of the line, so the entity doesn't repeat it. When the rest of the line stays, only the member is marked (`one_line_method_deleted`):

```semdiff
~ export class Tax { [-rate(): number { return 0.2; }-] }
```

With a syntax error semdiff can't tell their changes apart, so only the member's block shows the line (`py_missing_colon`). It marks every change on the line, the entity's too (`edits_beside_syntax_error`).

## Files without entity blocks

| Header ends in | When |
|----------------|------|
| `new file`, `deleted file` | There is no other version. The file shows every line, without entities. |
| `line diff` | No language takes the file. |
| `syntax error, line diff` | An error leaves the edges of entities unclear, so one entity could show the lines of another. |
| `too slow to parse, line diff` | Parsing one version took over 500 ms. |
| `minified, line diff` | Lines of over 5,000 bytes hold most of one version. |

An error inside one entity turns only that block into a line diff. `--json` still lists the entities of new and deleted files.

### Line diffs

- Changed lines pair up and mark changed words, as in a block. A line that kept none of its words is a `-` and a `+` row.
- Rows use `⋯`, never `@@`.
- A hunk that starts inside a block names the blocks around it, outermost first (`scoped_line_diff`). semdiff finds them by indentation, among lines that end in `{`, `[`, `(` or `:`.
- A line whose only change is whitespace shows it: `␍` for a carriage return, and the spaces for indentation.

```semdiff
── menu.conf › menu › main › items
              }
              quit {
                  label: "Quit";
~                 key: "{+x+}[-q-]";
              }
```

## Images

```semdiff
assets/shapes.png · PNG 160×120 → 160×120 · 1.7 KiB → 1.6 KiB
```

- The header gives the format, the sizes in pixels and the sizes in bytes. It says `unreadable` for a version that doesn't decode.
- The old and new version sit side by side under `old` and `new`, at most 16 rows high.
- semdiff draws with kitty graphics in kitty, in Ghostty, or when `SEMDIFF_GRAPHICS=kitty`. Elsewhere it draws with half blocks, and shows transparency as a checkerboard.
- Without colour, only the header appears.
- An SVG also shows its line diff.
- A version over 64 MiB is a plain binary file.
