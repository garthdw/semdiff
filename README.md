# semdiff

A diff viewer for git that shows which functions, classes and keys changed, instead of which lines.

![A semdiff of a shopping cart: each changed function has its own heading, with only the changed words in colour](docs/media/cart.png)

<details>
<summary>The same change in git diff</summary>

```diff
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

</details>

- **Read less.** Renamed, moved and reformatted code takes one line each, so what remains is the real change.
- **See the exact change.** semdiff highlights the words that changed, and shows a line once when most of it stayed the same.
- **Stage by meaning.** In [poorgit](https://github.com/garthdw/poorgit), stage a whole function or a single statement with one key.
- **Know what you affect.** Each changed function shows how many other functions and tests use it.

semdiff supports TypeScript, JavaScript, Rust, Go, Python, Lua, Swift, C#, C++, WGSL, Shell, Just, Make, Dockerfile, HTML, JSON, YAML, TOML, CSS and Markdown. Other files get a line diff with the changed words marked.

## Install

```sh
brew install garthdw/tap/semdiff
```

Or build it with Cargo:

```sh
cargo install --git https://github.com/garthdw/semdiff --locked semdiff
```

[Installation](docs/installation.md) also covers prebuilt binaries.

## Use

```sh
semdiff                   # unstaged changes
semdiff --staged          # staged changes
semdiff main...feature    # what a branch changed
semdiff -- src/           # only some files
```

To stage changes from the diff, [set up poorgit](docs/poorgit.md). To see changes beside the chat in Claude Code, [add the plugin](docs/claude-code.md). To get semdiff's output from `git diff` and `git show`, [add two aliases](docs/installation.md#use-semdiff-from-git).

## Documentation

- [Reading a diff](docs/reading-a-diff.md): what each symbol and colour means.
- [Staging](docs/staging.md): entities, change units and warnings.
- [Consumers](docs/consumers.md): who uses the code you changed.
- [Configuration](docs/configuration.md), [command line](docs/command-line.md) and [JSON output](docs/json.md).
- [Languages](docs/languages.md): what semdiff recognises in each.
- [Architecture](docs/architecture.md): how it works inside.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Acknowledgements

[sem](https://github.com/Ataraxy-Labs/sem) by Ataraxy Labs inspired semdiff: it showed how much clearer a change is as functions and classes than as lines. Parts of semdiff's impact analysis are adapted from its code.

## Licence

Licensed under either the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.
