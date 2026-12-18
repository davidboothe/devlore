//! The build lifecycle's pure logic: from an approved spec to a merged PR
//! (issue #11; README §1, §4, §5; forge.md, "Events" and "Merge policy";
//! ADRs 0004, 0007, 0008, 0020).
//!
//! - [`events`]: the typed fields of each build event.
//! - [`validate`]: what every submit command checks before it writes.
//! - [`reduce`]: finding states, review, drift, QA, escalations and merge
//!   approvals from the issue's and PR's comments, with the trust rules.
//! - [`inputs`]: the [`Context`] the functions below read.
//! - [`next`]: the one next action.
//! - [`stage`]: the derived stage, and the guards `stage set` checks.
//! - [`merge`]: the merge gates and who may merge.
//!
//! Commands fetch, call these and write; nothing here does I/O.

pub mod events;
pub mod inputs;
pub mod merge;
pub mod next;
pub mod reduce;
pub mod stage;
pub mod validate;

pub use inputs::Context;
pub use next::{Action, next};
pub use reduce::{BuildState, reduce};
pub use stage::{Stage, stage};
