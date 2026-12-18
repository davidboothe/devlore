//! Forge backends for devlore: the [`Forge`] trait, the HTTP layer the
//! backends share, token lookup, the Gitea and GitHub backends, an
//! in-process fake (feature `fake`; shared across processes through a state
//! file with `fake-state`) and the contract suite every backend
//! passes (feature `contract`).
//!
//! - [`forge`]: the trait. One handle acts as one identity's account.
//! - [`types`], [`comment`]: what the trait takes and returns; comments are
//!   rendered (marker, actor header, body) here, never in a backend.
//! - [`http`]: `Transport` (real, scripted, fault-injecting) and
//!   `HttpClient` (retries, rate limits, pagination, redacted logging).
//! - [`idempotent`]: event-id keyed writes that survive a lost response.
//! - [`auth`]: finding an identity's token.

#![forbid(unsafe_code)]

pub mod auth;
pub mod comment;
pub mod connect;
mod contents;
pub mod error;
pub mod forge;
pub mod gitea;
pub mod github;
pub mod http;
pub mod idempotent;
pub mod types;

#[cfg(feature = "contract")]
pub mod contract;
#[cfg(feature = "fake")]
pub mod fake;

pub use comment::{ActorHeader, NewComment};
pub use error::{ForgeError, Result};
pub use forge::Forge;
pub use types::*;
