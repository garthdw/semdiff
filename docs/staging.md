---
title: Staging
description: How semdiff splits a change into entities and change units, and how it warns about pieces that depend on each other.
page_type: concept
weight: 30
---

# Staging

Git stages hunks, which are runs of nearby changed lines. One hunk can hold the end of one function and the start of the next. semdiff stages by meaning instead: a whole entity, or one change unit inside it.

[poorgit](poorgit.md) stages this way with a key press. The [`semdiff patch`](command-line.md#semdiff-patch) command does the same for scripts and other tools.

## Change units

A change unit is the smallest piece that semdiff stages: one changed statement in code, or one changed key, item or paragraph in other files. In poorgit, a margin numbers the units of each entity:

```text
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

- The first line of a function, its signature, is a unit of its own.
- A statement is never split. The whole `if` above is one unit.
- A block added around existing code, such as a new `if`, is one unit with the code inside it.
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

## Entities staged as a whole

An entity that is new or deleted has no units, so it stages as a whole. The same applies to one that only moved, changed its name or changed its formatting.

Some changes only make sense together. When a method moves into a class that is also new, staging the method stages the class. semdiff then prints `also stages:` with the ID of the other entity.

## Warnings

Staging one piece can leave the staged version broken, such as a call to a function whose import is not staged yet. semdiff stages what you asked for, and prints a warning:

```text
warning: usesIntroduced: u2 uses `quantity`, introduced in u1
```

| Warning | Meaning |
|---------|---------|
| `usesIntroduced` | The piece uses a name that another unstaged piece adds. |
| `removesStillUsed` | The piece removes a name that code outside it still uses. |
| `syntaxError` | The staged version doesn't parse. |

A warning never blocks staging. It compares names inside the file only, so it can't catch every problem.

## Files without entities

semdiff can't stage by entity in a file with a syntax error, a minified file, a binary file or a language without a parser. `semdiff patch` then fails and says why. Stage such a file by line or by hunk instead.

## How a patch stays exact

semdiff doesn't pick hunks out of git's diff, because hunks don't follow the edges of functions. It builds the file as it looks with only your chosen pieces changed, then writes the patch from the staged version to that text. Before it offers any pieces, semdiff checks two things:

- Applying none of them gives the old file.
- Applying all of them gives the new file, byte for byte.

If either check fails, semdiff treats the file as one it can't stage by entity.
