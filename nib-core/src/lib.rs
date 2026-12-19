//! nib-core: UI-free editor core — buffer, selections, undo tree.
//!
//! No rendering, windowing, or platform dependencies; everything here is
//! testable headlessly. The UI crate drives this via `Buffer` commands.

pub mod buffer;
pub mod search;
pub mod selection;
pub mod undo;

pub use buffer::{Buffer, CaseTransform, LineEnding};
pub use search::{Match, Matcher, SearchOptions};
pub use selection::Selection;

pub use ropey::Rope;
