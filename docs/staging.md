---
title: Staging
description: How semdiff splits a change into entities and change units, and how it warns about pieces that depend on each other.
page_type: concept
weight: 30
---

# Staging

Git stages hunks, which are runs of nearby changed lines. One hunk can hold the end of one function and the start of the next. semdiff stages by meaning instead: a whole entity, or one change unit inside it.

[poorgit](poorgit.md) stages this way with a key press. The [`semdiff stage`](command-line.md#semdiff-stage) command does the same for scripts and other tools, and the deprecated [`semdiff patch`](command-line.md#semdiff-patch) prints the patch instead.

## Change units

A change unit is the smallest piece that semdiff stages: one changed statement in code, or one changed key, item or paragraph in other files. In poorgit, a margin numbers the units of each entity:

```semdiff
── Cart L15–22
u1 ─ ~   addItem(item: Item{+, quantity = 1+}): void {
u2 ┌ ~     if ([-item.-]quantity <= 0) {
   │ -       throw new Error("invalid quantity");
   │ +       warn("invalid quantity for " + item.name);
   │ +       return;
   └       }
u3 ─ ~     this.items.push({+{ ...+}item{+, quantity }+});
u4 ─ ~     log("added "[- + item.name-]);
         }
```

- The first line of a function, its signature, is a unit of its own. A body can move off the line of the signature or the closing brace, or onto it. Then the statements on that line are one unit with the signature. So are lines added between them and the signature or brace, such as a comment above the statement.
- A statement whose condition or other text changed is one unit with its blocks, like the whole `if` above.
- When only the statements inside one block of a statement changed, those statements are units of their own. This applies to braced blocks in Rust, Go, JavaScript, TypeScript, C#, C++ and WGSL, inside an entity. The statement stays one unit when its rows could not show those units apart:
  - git's diff pairs its own lines around the block, such as its `}`, with other lines, or pairs a line of the block differently from staging;
  - two statements of the block share a line;
  - a line of the block moved to or from somewhere outside the statement.
- Statements that share a line are one unit, such as `cd "$dir"; make`. A comment at the end of a statement's line goes with the statement.
- A block added around existing code, such as a new `if`, is one unit with the code inside it.
- A statement that moved within a body, or outside every entity, is one unit with both of its ends, so staging it never leaves it twice or not at all. Statements that moved together are one unit. HTML tags are the exception: each end is a unit, as a tag that moves nests the page anew.
- An entity that moved and also changed has its move as a separate unit.

`git diff` puts these lines in one hunk with the rest of the file, and mixes in `clear`, a method that moved:

```diff {summary="The same change in git diff"}
-  addItem(item: Item): void {
-    if (item.quantity <= 0) {
-      throw new Error("invalid quantity");
+  clear(): void {
+    this.items = [];
+  }
+
+  addItem(item: Item, quantity = 1): void {
+    if (quantity <= 0) {
+      warn("invalid quantity for " + item.name);
+      return;
     }
-    this.items.push(item);
-    log("added " + item.name);
+    this.items.push({ ...item, quantity });
+    log("added ");
   }
```

When an entity moves to another indentation, such as a function that becomes a method, its first unit is the move. A later unit staged before the move gets the indentation of the old place, so the staged code stays valid. The rows show it as it is after the move.

## Entities staged as a whole

An entity that is new or deleted has no units, so it stages as a whole. The same applies to one that only moved, changed its name or changed its formatting.

Some changes only make sense together. When a method moves into a class that is also new, staging the method stages the class. When a method moves out of a deleted class that was on one line with it, each stages the other. When you delete or move a function and also delete, edit or move the comment above it, staging the function can stage the comment. This happens when the comment would otherwise end up right above the next function, as if it were that function's own. When you put a new heading above a paragraph, the paragraph becomes part of the new section. Staging the section then also takes the paragraph out of its old place. If you put another new section between the two, staging that one stages both, so that it doesn't take the paragraph instead. semdiff then prints `also stages:` with the ID of the other entity.

## Warnings

Staging one piece can leave the staged version broken, such as a call to a function whose import is not staged yet. semdiff stages what you asked for, and prints a warning:

```text
warning: usesIntroduced: u2 uses `quantity`, introduced in u1
```

| Warning | Meaning |
|---------|---------|
| `usesIntroduced` | The piece uses a name that another unstaged piece adds. |
| `removesStillUsed` | The piece removes a name that code outside it still uses. |
| `syntaxError` | The staged version has a syntax error that neither version has. |

A warning never blocks staging. It compares names inside the file only, so it can't catch every problem.

## Files without entities

semdiff can't stage by entity in a minified file, a binary file or a language without a parser. `semdiff stage` then fails and says why. Stage such a file by line or by hunk instead.

## Syntax errors

A syntax error can make the edges of entities unreliable, so semdiff refuses to stage the entities it touches:

- An entity with a syntax error inside it.
- An entity inside another entity whose own text, outside its children, has a syntax error.
- The module entity, when a syntax error is outside every entity.
- An entity whose staging takes along the changes of a refused one.

`semdiff stage` fails on a refused entity and says why. Its `unstageable` warning in `semdiff entities --json` says the same. You can still stage the other entities of the file.

semdiff refuses the whole file when it can't tell where the error leaves the edges:

- An error is on one side only, or on lines that changed.
- An error outside every entity spans more than one line, or the parser made the whole file an error.
- Error recovery stretched an entity over lines of another.

## How a patch stays exact

semdiff doesn't pick hunks out of git's diff, because hunks don't follow the edges of functions. It builds the file as it looks with only your chosen pieces changed, then writes the patch from the staged version to that text. Before it offers any pieces, semdiff checks two things:

- Applying none of them gives the old file.
- Applying all of them gives the new file, byte for byte.

If either check fails, semdiff treats the file as one it can't stage by entity.
