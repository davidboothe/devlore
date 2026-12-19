//! The `devlore` commands as a library, so tests can run them in-process
//! against the fake forge. `main.rs` parses arguments, gathers what a
//! command needs (config, forge handles, files, stdin) and prints the
//! [`Output`].
//!
//! Commands fetch, call `devlore_core` and write: the spec logic (render,
//! read, validate, the reducer) lives in core.

#![forbid(unsafe_code)]

pub mod ac_cmd;
pub mod asset_cmd;
pub mod build_cmd;
pub mod config_cmd;
pub mod content;
pub mod doctor_cmd;
pub mod forge_cmd;
pub mod init_cmd;
pub mod milestone_cmd;
pub mod presence;
pub mod report;
pub mod run_cmd;
pub mod self_cmd;
pub mod spec_cmd;
pub mod text_cmd;

pub use config_cmd::Failure;

/// What a command printed, and whether it succeeded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    /// Notes and warnings, printed to stderr even on success.
    pub stderr: String,
    /// False exits 1 (e.g. `spec validate` with errors).
    pub success: bool,
}

impl Output {
    /// A successful command that printed `stdout`.
    pub fn ok(stdout: impl Into<String>) -> Self {
        Output {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
        }
    }
}

/// A file a command reads, with the name it was given as (for messages).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFile {
    pub name: String,
    pub text: String,
}

impl InputFile {
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        InputFile {
            name: name.into(),
            text: text.into(),
        }
    }

    /// Reads `path` from disk.
    pub fn read(path: &str) -> Result<Self, Failure> {
        std::fs::read_to_string(path)
            .map(|text| InputFile::new(path, text))
            .map_err(|e| Failure::Message(format!("could not read {path}: {e}")))
    }
}
