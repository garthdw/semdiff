//! What a language gives semdiff, and what it is written with. A language is a
//! crate of its own that implements `LanguagePlugin`; the rest of semdiff
//! knows it only through that, and gets the languages of a build as a
//! `LanguageSet`.

pub mod data_formats;
pub mod extract;
mod ir;
mod language;
mod language_set;
pub mod syntax;
#[doc(hidden)]
pub mod testing;
pub mod tokens;

pub use ir::*;
pub use language::*;
pub use language_set::LanguageSet;

// Fixed-seed foldhash: quick on the short keys of source text, with the same
// iteration order on every run of a build. The seed is public, so a crafted
// file could force collisions; that costs time, never correctness.
pub type FastMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::FixedState>;
pub type FastSet<T> = std::collections::HashSet<T, foldhash::fast::FixedState>;
