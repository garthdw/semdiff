---
title: Add a language
description: Write a plugin for a new language, from the grammar to the fixtures.
page_type: guide
weight: 30
---

# Add a language

A language is one file that implements the `LanguagePlugin` trait. `lua.rs` is a small, complete example for code, and `json.rs` for configuration.

## Prerequisites

- A tree-sitter grammar for the language, as a Rust crate that works with the upstream `tree-sitter` release that `crates/tree-sitter` forks.
- A working setup, as described in [CONTRIBUTING.md](https://github.com/garthdw/semdiff/blob/main/CONTRIBUTING.md).

## Write the plugin

1. Add the grammar to `[workspace.dependencies]` in the root `Cargo.toml`.
2. In `crates/semdiff-core/Cargo.toml`, add the grammar as an optional dependency. Add the feature `lang-<name> = ["dep:tree-sitter-<name>", "any-language"]`, and list it in `default`.
3. In `crates/semdiff/Cargo.toml`, add `lang-<name> = ["semdiff-core/lang-<name>"]`, and list it in `default`.
4. Create `crates/semdiff-core/src/languages/<name>.rs` with a unit struct that implements `LanguagePlugin`. The required methods give the name, label, extensions, grammar and entities. The rest have defaults that suit a language with braces.
5. In `languages.rs`, add the `mod` line and the entry in `PLUGINS`, both behind the feature.

Keep knowledge of the language inside its file. When shared code needs to treat it differently, add a method to the trait with a default. Don't compare names of languages.

## Test the plugin

1. Add unit tests to the plugin's file for `extract_entities`, the comments above an entity and the body of a declaration.
2. Add fixtures under `tests/fixtures/m1`, with the language as a prefix, such as `lua_cart`. Cover at least a signature change, a rename, a move, a formatting change and a syntax error.
3. If the language has consumers, add a `<prefix>_consumers` fixture under `tests/fixtures/m4`.
4. Register the fixtures as [Testing](testing.md#add-a-fixture) describes, and read each snapshot against the [rendering rules](rendering.md).
5. Run the tests with only your language, to check that its feature stands alone:

   ```sh
   cargo test -p semdiff-core --no-default-features --features lang-<name>
   ```

6. Stage a few changes by entity and by unit in poorgit. [Testing](testing.md#try-a-change-in-poorgit) shows how.

## Document the language

Add it to the table in [Languages](../languages.md), with a section on its entities and limits. Add its name to the `[languages]` comment in the config template in `config.rs`.
