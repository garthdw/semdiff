//! Which entities of two versions of a file are the same, and the independent
//! edits that turn one version into the other, for staging any of them.

pub mod line_diff;
mod model;
pub mod pairing;
pub mod parsed;
mod plan;
pub mod token_diff;
#[doc(hidden)]
pub mod work;

pub use model::*;
pub use plan::*;
