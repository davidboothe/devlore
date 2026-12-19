//! Pure logic for devlore.
//!
//! This crate has no network access, no filesystem access and no clock: it
//! takes its inputs as values (ADR 0004). `tests/boundary.rs` enforces that
//! no crate that does I/O can enter its dependency tree.

#![forbid(unsafe_code)]

pub mod assets;
pub mod build;
pub mod config;
pub mod coverage;
pub mod event;
pub mod hash;
pub mod install;
pub mod milestone;
pub mod protect;
pub mod run;
pub mod selfupdate;
pub mod spec;
