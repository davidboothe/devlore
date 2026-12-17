//! Config errors, rendered with `path:line:col` and the offending line, as in
//! issue #8's Visuals.

use std::fmt;
use std::sync::Arc;

use super::tree::{Origin, Source};

/// One config error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// The headline, after `error: `.
    pub message: String,
    /// Where it points, when it points anywhere.
    pub origin: Option<Origin>,
    /// The note under the caret (or after `=` when there's no line to show).
    pub label: String,
}

impl Diagnostic {
    /// An error pointing at `origin`.
    pub fn at(message: String, origin: &Origin, label: &str) -> Self {
        Self {
            message,
            origin: Some(origin.clone()),
            label: label.to_string(),
        }
    }

    /// An error that points nowhere.
    pub fn bare(message: String) -> Self {
        Self {
            message,
            origin: None,
            label: String::new(),
        }
    }

    /// The source it points into.
    pub fn source(&self) -> Option<&Arc<Source>> {
        self.origin.as_ref().map(|o| &o.source)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error: {}", self.message)?;
        let Some(origin) = &self.origin else {
            return Ok(());
        };
        let source = &origin.source;
        if !source.has_lines() {
            write!(f, "\n  --> {}", source.location())?;
            if !self.label.is_empty() {
                write!(f, "\n   = {}", self.label)?;
            }
            return Ok(());
        }
        let num = origin.line.to_string();
        let pad = " ".repeat(num.len());
        write!(
            f,
            "\n{pad} --> {}:{}:{}",
            source.location(),
            origin.line,
            origin.col
        )?;
        let Some(line) = source.text.lines().nth(origin.line - 1) else {
            return Ok(());
        };
        let indent: String = line
            .chars()
            .take(origin.col - 1)
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();
        let carets = "^".repeat(origin.width);
        let label = if self.label.is_empty() {
            String::new()
        } else {
            format!(" {}", self.label)
        };
        write!(
            f,
            "\n{pad}  |\n {num} | {line}\n{pad}  | {indent}{carets}{label}",
            line = line.trim_end()
        )
    }
}

/// Why config couldn't be resolved: one or more errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// Every error found, in the order found.
    pub diagnostics: Vec<Diagnostic>,
}

impl From<Diagnostic> for ConfigError {
    fn from(d: Diagnostic) -> Self {
        Self {
            diagnostics: vec![d],
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                f.write_str("\n\n")?;
            }
            write!(f, "{d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}
