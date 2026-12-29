---
title: Consumers
description: How semdiff finds the code and tests that use what you changed, and when its answer can be incomplete.
page_type: concept
weight: 40
---

# Consumers

A **consumer** is code that uses an entity, such as a function that calls it. semdiff shows how many consumers each changed entity has, so you can see what a change might affect:

```semdiff
── L1–3  ↳ 3 consumers · 1 test · 1 possible
~ export function formatPrice(cents: number{+, currency = "$"+}): string {
```

`git diff` shows the changed lines, without a count:

```diff {summary="The same change in git diff"}
-export function formatPrice(cents: number): string {
-  return "$" + (cents / 100).toFixed(2);
-}
-
-export function legacyTotal(prices: number[]): number {
-  return prices.reduce((sum, price) => sum + price, 0);
+export function formatPrice(cents: number, currency = "$"): string {
+  return currency + (cents / 100).toFixed(2);
 }
```

semdiff works this out from your source files. It runs no compiler or language server, and sends nothing over the network.

## What the counts mean

| Count | Meaning |
|-------|---------|
| `3 consumers` | Three entities use this one directly. |
| `1 test` | One test uses it directly. Tests don't count as consumers. |
| `1 possible` | One more place mentions the name, and semdiff can't tell whether it means this entity. |
| `~1 consumer still references it` | The entity no longer exists, but one place still mentions its name. The `~` marks a match by name. |

A heading without counts has no consumers, or the counts are not ready yet.

## Possible consumers

The source alone doesn't explain every use. Code can pass a function as a value, call it on an object of unknown type, or look it up by a string. semdiff doesn't guess. It lists each such place as possible.

A mention that surely means something else isn't listed: a local variable or a parameter with the same name, or a plain name that leads to another entity. A member such as `cart.total` on an object of unknown type is always listed.

When an answer has no possible consumers, semdiff found every mention of the name and accounted for it. Two limits remain:

- Code outside the repository is invisible to semdiff.
- In Lua, every answer includes possible consumers, because semdiff can't follow all calls through module tables.

## When the counts appear

Counting reads the whole repository, so a diff never waits for it. If the counts for the current state aren't ready, semdiff shows the diff without them and counts in the background. The next diff shows them.

semdiff keeps its results in `.git/semdiff`, which git doesn't commit. The folder is safe to delete. It holds up to about 500 MB, and semdiff removes entries that go unused for 14 days.

To stop the background work, for example in a temporary repository, set `SEMDIFF_NO_WARM=1`.

## The full list

In [poorgit](poorgit.md), press `i` on an entity to list its consumers, and then `d` to include consumers of those consumers. On the command line, use [`semdiff impact`](command-line.md#semdiff-impact).

## What semdiff reads

semdiff looks for consumers in the [languages that support them](languages.md). It skips:

- Files that git ignores, and hidden files.
- Generated and third-party code, such as `node_modules`, `vendor` and minified files.
- Test fixtures and benchmarks.

To skip more files, list them in a `.semignore` file at the root of the repository, in the format of a `.gitignore`. For a range of commits, semdiff reads the `.semignore` and `.semrc` of the last commit.

semdiff recognises tests by the conventions of each language, such as `#[test]` in Rust and `_test.go` files in Go. If your tests live in a folder with an unusual name, add it to a `.semrc` file at the root:

```ini
test-dirs = checks, acceptance
```
