# tree-sitter, forked for semdiff

The runtime and Rust bindings of
[tree-sitter](https://github.com/tree-sitter/tree-sitter) 0.27.3, as
published on crates.io, with semdiff's additions. The grammar crates are
unchanged: they hand their parse tables over through `tree-sitter-language`,
so this crate replaces the runtime only.

## Changes from upstream

- `Cargo.toml` is our own: no Wasm runtime and no bindgen, and the bindings come
  from the shipped `binding_rust/bindings.rs`.

## Moving to a newer upstream

Upstream's files arrived in one commit ("Import tree-sitter 0.27.3 as
published"). Import the new release the same way, then carry over each change
listed above.
