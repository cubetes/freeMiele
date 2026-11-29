//! The brand-neutral core: what every appliance brand shares.

mod command;
mod model;
mod sse;

pub use command::*;
pub use model::*;
pub use sse::Sse;
