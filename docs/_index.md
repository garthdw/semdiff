---
title: semdiff
description: A diff viewer for git that shows which functions, classes and keys changed, and stages them one at a time.
page_type: overview
weight: 0
---

# semdiff

semdiff is a diff viewer for git that understands code. It parses both versions of a file, pairs up the functions, classes and methods, and shows what changed inside each one.

![A semdiff of a shopping cart: each changed function has its own heading, with only the changed words in colour](media/cart.png)

```diff {summary="The same change in git diff"}
@@ -1,46 +1,45 @@
 import { Item } from "./item";
-import { log } from "./log";
+import { log, warn } from "./log";
 
-export function formatPrice(cents: number): string {
-  return "$" + (cents / 100).toFixed(2);
-}
-
-export function legacyTotal(items: Item[]): number {
-  return items.reduce((sum, item) => sum + item.price, 0);
+export function formatPrice(cents: number, currency = "$"): string {
+  return currency + (cents / 100).toFixed(2);
 }
 
 export class Cart {
   private items: Item[] = [];
 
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
 
-  removeItem(name: string): void {
+  deleteItem(name: string): void {
     this.items = this.items.filter((item) => item.name !== name);
   }
 
   total(): number {
     let sum = 0;
-    for (const item of this.items) {
-      sum += item.price * item.quantity;
-    }
+    for (const item of this.items) { sum += item.price * item.quantity; }
     return sum;
   }
 
-  clear(): void {
-    this.items = [];
-  }
-
   summary(): string {
-    const names = this.items.map((item) => item.name);
     if (this.items.length === 0) {
       return "empty";
     }
+    const names = this.items.map((item) => item.name);
     return names.join(", ");
   }
+
+  isEmpty(): boolean {
+    return this.items.length === 0;
+  }
 }
```

A line-based diff shows a renamed method as a deletion and an addition. semdiff shows it as one line: `removeItem → deleteItem, renamed`. Moves and reformatted code collapse in the same way, which leaves the changes that need reading.

## Getting started

1. [Install semdiff](installation.md).
2. Run `semdiff` in a git repository with unstaged changes.
3. Read [Reading a diff](reading-a-diff.md) to learn what each symbol means.

To stage changes from the diff, [set up poorgit](poorgit.md). To follow what an agent changes, [add semdiff to Claude Code](claude-code.md).

## Using semdiff

- [Installation](installation.md): Homebrew, prebuilt binaries and Cargo.
- [Reading a diff](reading-a-diff.md): the markers, headings and colours.
- [Staging](staging.md): how semdiff splits a change into pieces that you can stage.
- [Consumers](consumers.md): who uses the code you changed, and how far to trust the answer.
- [Use semdiff in poorgit](poorgit.md): the configuration and the keys.
- [Use semdiff in Claude Code](claude-code.md): a pane that lists what Claude changed.

## Reference

- [Configuration](configuration.md): the config file and choosing a file's language.
- [Command line](command-line.md): commands, flags and environment variables.
- [JSON output](json.md): the reports for scripts and editors.
- [Languages](languages.md): what counts as an entity in each language.

## Working on semdiff

- [Architecture](architecture.md): how semdiff works inside, and why.
- [Contributing](contributing/_index.md): the rendering rules, the tests and adding a language.
