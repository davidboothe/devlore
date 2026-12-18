//! The spec lifecycle's pure logic (issue #10; spec.md; ADRs 0003, 0011,
//! 0012, 0013).
//!
//! - [`model`]: the structured spec and `spec template`.
//! - [`render`]: spec → issue body, byte for byte deterministic.
//! - [`read`]: issue body → spec, tolerating edits made on the forge.
//! - [`validate`]: every check in spec.md's validation table.
//! - [`events`]: the typed fields of each spec event.
//! - [`reduce`]: the spec state from issue comments, with the trust rules.
//! - [`approval`]: the approval line, kept in this one place.
//!
//! Commands fetch, call these and write; nothing here does I/O.

pub mod approval;
pub mod events;
pub mod model;
pub mod read;
pub mod reduce;
pub mod render;
pub mod validate;

pub use model::{Ac, Spec};
