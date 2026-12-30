---
title: Reading a diff
description: What the headings, markers and colours in semdiff's output mean, with an example of each.
page_type: concept
weight: 20
---

# Reading a diff

semdiff groups a file's changes by **entity**: a function, class, method, configuration key, HTML element or Markdown section. Each changed entity gets a heading, and semdiff highlights only the words that changed.

The site shows the examples here in semdiff's [colours](#colours), without syntax highlighting. Without colour, such as on GitHub or in a file, removed text appears as `[-this-]` and added text as `{+this+}`.

## The top of a file

```semdiff
src/cart.ts · TypeScript · 9 entities

  ↕ Cart › clear   → Cart › removeItem⇢deleteItem   ≡ Cart › total
```

`git diff` shows the moved, renamed and reformatted methods as removed and added lines, mixed with the changes to `addItem`:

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
```

In semdiff, the first line names the file, its language and how many entities changed. The second lists the entities that need no reading, because nothing inside them changed:

| Symbol | Meaning |
|--------|---------|
| `→` | Renamed. |
| `↕` | Moved. |
| `≡` | Only the formatting changed, or only the order of items whose order has no effect. |

## The order of files

Files come in path order, as in git. In a large change, that can put a new function after all the code that calls it. To read a change from the inside out, use `--order=dependency`:

```sh
semdiff --order=dependency                    # unstaged changes
semdiff --order=dependency --staged           # staged changes
semdiff --order=dependency main...feature     # what a branch changes
```

It shows the files in three groups:

1. Code. The file that the most other changed files use comes first, whether they use it directly or through other code.
2. Tests, in the same way.
3. Prose, lockfiles, and generated or third-party code.

In this change, `formatPrice` takes a currency. `totalLabel` passes it on, and `showCart` calls `totalLabel`. The dependency order starts at `formatPrice` and follows the new parameter outwards:

```semdiff
src/money.ts · TypeScript · 1 entity

── src/money.ts L1–3
~ export function formatPrice(cents: number{+, currency: string+}): string {
~   return {+currency+}[-"$"-] + (cents / 100).toFixed(2);
  }

src/cart.ts · TypeScript · 1 entity

── src/cart.ts L3–6
~ export function totalLabel(prices: number[]{+, currency: string+}): string {
    const total = prices.reduce((sum, price) => sum + price, 0);
~   return formatPrice(total{+, currency+});
  }

src/app.ts · TypeScript · 1 entity

── src/app.ts L3–5
~ export function showCart(prices: number[]{+, currency: string+}): void {
~   console.log(totalLabel(prices{+, currency+}));
  }

src/cart.test.ts · TypeScript · 1 entity

── src/cart.test.ts L3–5
  test("adds up the prices", () => {
~   expect(totalLabel([100, 250]{+, "€"+})).toBe("{+€+}[-$-]3.50");
  });

README.md · Markdown · 1 entity

── README.md L1–3
  # Shop

~ Prices are in {+any currency+}[-dollars-].
```

`git diff` shows the same change in path order. It starts with the prose, and ends with the function that explains the rest:

```diff {summary="The same change in git diff"}
diff --git a/README.md b/README.md
index 495d1bf..5da4f60 100644
--- a/README.md
+++ b/README.md
@@ -1,3 +1,3 @@
 # Shop
 
-Prices are in dollars.
+Prices are in any currency.
diff --git a/src/app.ts b/src/app.ts
index 8a6b698..1c8f3b4 100644
--- a/src/app.ts
+++ b/src/app.ts
@@ -1,5 +1,5 @@
 import { totalLabel } from "./cart";
 
-export function showCart(prices: number[]): void {
-  console.log(totalLabel(prices));
+export function showCart(prices: number[], currency: string): void {
+  console.log(totalLabel(prices, currency));
 }
diff --git a/src/cart.test.ts b/src/cart.test.ts
index 72eb721..a85805a 100644
--- a/src/cart.test.ts
+++ b/src/cart.test.ts
@@ -1,5 +1,5 @@
 import { totalLabel } from "./cart";
 
 test("adds up the prices", () => {
-  expect(totalLabel([100, 250])).toBe("$3.50");
+  expect(totalLabel([100, 250], "€")).toBe("€3.50");
 });
diff --git a/src/cart.ts b/src/cart.ts
index 4dfc0d2..6d82783 100644
--- a/src/cart.ts
+++ b/src/cart.ts
@@ -1,6 +1,6 @@
 import { formatPrice } from "./money";
 
-export function totalLabel(prices: number[]): string {
+export function totalLabel(prices: number[], currency: string): string {
   const total = prices.reduce((sum, price) => sum + price, 0);
-  return formatPrice(total);
+  return formatPrice(total, currency);
 }
diff --git a/src/money.ts b/src/money.ts
index b09c55f..025b2f9 100644
--- a/src/money.ts
+++ b/src/money.ts
@@ -1,3 +1,3 @@
-export function formatPrice(cents: number): string {
-  return "$" + (cents / 100).toFixed(2);
+export function formatPrice(cents: number, currency: string): string {
+  return currency + (cents / 100).toFixed(2);
 }
```

A file only moves up for the entities that changed in it, and not for ones that the change deleted or only reformatted. Files that use each other, or that nothing else in the change uses, stay in path order. Conflicted files come before everything else.

semdiff finds uses in the same way as [consumers](consumers.md#what-semdiff-reads), so files in other languages count as unused. To always use this order, set `order = "dependency"` in the [config file](configuration.md#display). It doesn't apply to a diff that semdiff reads from another program, as in poorgit.

## Entity headings

```semdiff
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

Code that belongs to no function or class, such as imports, appears under the name `module`. In JSON, YAML, TOML and CSS it is `top level`, in HTML `page` and in Markdown `intro`.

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

```semdiff
~ export function formatPrice(cents: number{+, currency = "$"+}): string {
~   return {+currency+}[-"$"-] + (cents / 100).toFixed(2);
```

`git diff` shows whole lines, and mixes in `legacyTotal`, a deleted function that semdiff shows on its own:

```diff {summary="The same change in git diff"}
-export function formatPrice(cents: number): string {
-  return "$" + (cents / 100).toFixed(2);
-}
-
-export function legacyTotal(items: Item[]): number {
-  return items.reduce((sum, item) => sum + item.price, 0);
+export function formatPrice(cents: number, currency = "$"): string {
+  return currency + (cents / 100).toFixed(2);
 }
```

In semdiff, the first line shows the new parameter. On the second, `currency` replaced `"$"`. New text comes before the text it replaces, so the line reads as the code now stands.

When most of a line changed, a `~` line would be hard to read. semdiff then shows the old line and the new one, without highlights:

```semdiff
-       throw new Error("invalid quantity");
+       warn("invalid quantity for " + item.name);
```

`git diff` puts the two lines further apart, because `clear` moved to the place above `addItem`:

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
```

### Lines that moved

When lines move inside an entity, semdiff marks where they were and where they are now:

```semdiff
── Cart L34–40
    summary(): string {
‹     const names = this.items.map((item) => item.name);
      if (this.items.length === 0) {
        return "empty";
      }
›     const names = this.items.map((item) => item.name);
      return names.join(", ");
    }
```

```diff {summary="The same change in git diff"}
   summary(): string {
-    const names = this.items.map((item) => item.name);
     if (this.items.length === 0) {
       return "empty";
     }
+    const names = this.items.map((item) => item.name);
     return names.join(", ");
   }
```

### Hidden lines

```semdiff
  ⋯ 8 unchanged lines
```

semdiff shows three unchanged lines around each change and counts the rest. To show more, pass `--context`, such as `-U 10`.

## Wrapped code

Putting an `if` around existing code indents every line inside it. semdiff shows only the lines that you added:

```semdiff
── L1–5
  export function a() {
+   if (item) {
      const a = 0;
+   }
  }
```

```diff {summary="The same change in git diff"}
 export function a() {
-  const a = 0;
+  if (item) {
+    const a = 0;
+  }
 }
```

In Python, where indentation decides what a line belongs to, a line that leaves its block counts as a change.

### JSX elements

A new wrapper around JSX works in the same way. Here, a `Card` now surrounds the whole section, which indents every line. `git diff` marks 20 lines, and semdiff marks three:

```semdiff
── L3–17
  export function CartSummary({ items, total }: SummaryProps) {
    return (
+     <Card shadow="small">
        <section className="summary">
          <h2>Your cart</h2>
          <ul>
            {items.map((item) => (
              <li key={item.id}>{item.name}</li>
            ))}
          </ul>
~         <Price amount={total} {+size="large"+} />
        </section>
+     </Card>
    );
  }
```

```diff {summary="The same change in git diff"}
 export function CartSummary({ items, total }: SummaryProps) {
   return (
-    <section className="summary">
-      <h2>Your cart</h2>
-      <ul>
-        {items.map((item) => (
-          <li key={item.id}>{item.name}</li>
-        ))}
-      </ul>
-      <Price amount={total} />
-    </section>
+    <Card shadow="small">
+      <section className="summary">
+        <h2>Your cart</h2>
+        <ul>
+          {items.map((item) => (
+            <li key={item.id}>{item.name}</li>
+          ))}
+        </ul>
+        <Price amount={total} size="large" />
+      </section>
+    </Card>
   );
 }
```

The `~` line shows that `Price` also gained an attribute, which is easy to miss among re-indented lines.

A new attribute can make an element too long for one line, so that a formatter such as Prettier puts each attribute on its own line. semdiff marks only the new attribute:

```semdiff
        <Quantity
          value={item.quantity}
+         max={item.product.stock}
          onChange={onChange}
        />
        <Button
~         variant="{+danger+}[-plain-]"
          onClick={onRemove}
          aria-label={`Remove ${item.name}`}
```

```diff {summary="The same change in git diff"}
-      <Quantity value={item.quantity} onChange={onChange} />
+      <Quantity
+        value={item.quantity}
+        max={item.product.stock}
+        onChange={onChange}
+      />
       <Button
-        variant="plain"
+        variant="danger"
         onClick={onRemove}
         aria-label={`Remove ${item.name}`}
```

`Quantity` took one line before it gained `max`. `Button` only has a new `variant`, and would look the same if it had also taken one line before.

The same works in reverse. When an element loses an attribute and then fits on one line, semdiff shows that line once, with the old attribute marked as removed.

## Colours

| Colour | Meaning |
|--------|---------|
| Green background | Added text. |
| Red background with a line through it | Removed text. |
| Green line | An added line, or one that only gained text. |
| Red line | A removed line. |
| Red `~` | A line that only lost text. |
| Orange `~` | A line that both lost and gained text. |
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
| `minified, line diff` | Lines of over 5,000 characters hold most of one version. |
| `new file` or `deleted file` | There is no other version to compare with. |

In a plain line diff, semdiff still marks the words that changed. Where it can, it names the enclosing blocks from the indentation:

```semdiff
── menu › main › items
              }
              quit {
                  label: "Quit";
~                 key: "{+x+}[-q-]";
              }
          }
```

```diff {summary="The same change in git diff"}
@@ -9,7 +9,7 @@ menu {
             }
             quit {
                 label: "Quit";
-                key: "q";
+                key: "x";
             }
         }
```

## Images

semdiff shows the old and new version of a PNG, JPEG, GIF, WebP or SVG side by side, with their sizes. kitty and Ghostty show the real image. Other terminals show an approximation made of coloured blocks:

![The old and new versions of assets/shapes.png side by side, drawn in coloured blocks. The header gives the size of each](media/image-preview.png)

```diff {summary="The same change in git diff"}
Binary files a/assets/shapes.png and b/assets/shapes.png differ
```
