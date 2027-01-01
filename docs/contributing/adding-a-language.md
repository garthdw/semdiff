---
title: Add a language
description: Write a plugin for a new language, from the grammar to the fixtures.
page_type: guide
weight: 30
---

# Add a language

A language is a crate that implements the `LanguagePlugin` trait of `crates/semdiff-lang-api`. `crates/semdiff-lang-lua` is a small, complete example for code, and `crates/semdiff-lang-json` for configuration.

## Prerequisites

- A tree-sitter grammar for the language, as a Rust crate that works with the upstream `tree-sitter` release that `crates/tree-sitter` forks.
- A working setup, as described in [CONTRIBUTING.md](https://github.com/garthdw/semdiff/blob/main/CONTRIBUTING.md).

## Write the plugin

1. Add the grammar to `[workspace.dependencies]` in the root `Cargo.toml`.
2. Create `crates/semdiff-lang-<name>` with a `Cargo.toml` like that of another language, and add the crate to `[workspace.dependencies]`.
3. In its source file, write a unit struct that implements `LanguagePlugin`, and list it in `PLUGINS`. The required methods give the grammar, the entities and a `LanguageInfo` with the name, label and extensions. For files known by their whole name, such as `Makefile`, set `file_names` too, and `not_variants` if the name can take an ending, as in `Dockerfile.dev`. The rest have defaults that suit a language with braces.
4. If other code can use the entities of the language, implement `LanguageGraph` too, and return it from `graph`. A configuration format has none.
5. In `crates/semdiff-languages/Cargo.toml`, add the crate as an optional dependency and the feature `lang-<name> = ["dep:semdiff-lang-<name>"]`, and list it in `default`. Add its `PLUGINS` to `ALL` in the source file, behind the feature.
6. In `crates/semdiff/Cargo.toml`, add `lang-<name> = ["semdiff-languages/lang-<name>"]`, and list it in `default`.

Keep knowledge of the language inside its crate. When shared code needs to treat it differently, add a field to `LanguageInfo` or a method to a trait, with a default. Don't compare names of languages. What a plugin reads from a manifest for its own use goes in a type of the plugin, kept as the `details` of the `Manifest`.

## Test the plugin

1. Add unit tests to the plugin's file for its entities, the comments above an entity and the body of a declaration. `semdiff_lang_api::testing` has helpers. Run them with `cargo test -p semdiff-lang-<name>`.
2. Add fixtures under `tests/fixtures/m1`, with the language as a prefix, such as `lua_cart`. Cover at least a signature change, a rename, a move, a formatting change and a syntax error.
3. If the language has consumers, add a `<prefix>_consumers` fixture under `tests/fixtures/m4`.
4. Register the fixtures as [Testing](testing.md#add-a-fixture) describes, and read each snapshot against the [rendering rules](rendering.md).
5. Check that a build with only your language has no warnings:

   ```sh
   cargo clippy -p semdiff --no-default-features --features lang-<name> --all-targets -- -D warnings
   ```

6. Stage a few changes by entity and by unit in poorgit. [Testing](testing.md#try-a-change-in-poorgit) shows how.

## Document the language

Add it to the table in [Languages](../languages.md), with a section on its entities and limits. Add its name to the `[languages]` comment in the config template in `crates/semdiff/src/config.rs`.
