//! The check table `forge setup`, `forge protect` and `doctor` print: one
//! row per area, each with `✓` (passed), `!` (a warning), `✗` (failed) or
//! `-` (not checked) items, then a summary line.
//!
//! ```text
//! Tokens      ✓ agent (keychain)   ✓ reviewer (keychain)
//! Forge       ✓ labels   ✓ assets branch devlore-assets
//!             ✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies
//! 1 failed
//! ```
//!
//! Items share a line while it stays within [`WIDTH`] characters.

/// A check's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Pass,
    Warn,
    Fail,
    /// Not checked, or information only.
    Skip,
}

impl Mark {
    fn symbol(self) -> &'static str {
        match self {
            Mark::Pass => "✓",
            Mark::Warn => "!",
            Mark::Fail => "✗",
            Mark::Skip => "-",
        }
    }
}

/// How wide a line of items may grow before the next item wraps.
pub const WIDTH: usize = 90;
/// The row label's column.
const LABEL: usize = 12;

#[derive(Debug, Default)]
pub struct Report {
    lines: Vec<String>,
    failed: usize,
    warned: usize,
}

impl Report {
    pub fn new() -> Self {
        Self::default()
    }

    /// A row of marked items.
    pub fn row(&mut self, label: &str, items: &[(Mark, String)]) {
        let mut line = format!("{label:<LABEL$}");
        let mut first = true;
        for (mark, text) in items {
            match mark {
                Mark::Fail => self.failed += 1,
                Mark::Warn => self.warned += 1,
                _ => {}
            }
            let item = format!("{} {text}", mark.symbol());
            if first {
                line.push_str(&item);
                first = false;
            } else if line.chars().count() + 3 + item.chars().count() <= WIDTH {
                line.push_str("   ");
                line.push_str(&item);
            } else {
                self.lines.push(line);
                line = format!("{:<LABEL$}{item}", "");
            }
        }
        self.lines.push(line);
    }

    /// A row of plain text (no mark), e.g. `Launcher    local  (why)`.
    pub fn plain(&mut self, label: &str, text: &str) {
        self.lines.push(format!("{label:<LABEL$}{text}"));
    }

    /// An indented detail line under the last row.
    pub fn detail(&mut self, text: &str) {
        self.lines.push(format!("{:<LABEL$}  {text}", ""));
    }

    pub fn failed(&self) -> usize {
        self.failed
    }

    /// The table and its summary line.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line.trim_end());
            out.push('\n');
        }
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if self.failed > 0 {
            parts.push(plural(self.failed, "failed", "failed"));
        }
        if self.warned > 0 {
            parts.push(plural(self.warned, "warning", "warnings"));
        }
        if parts.is_empty() {
            out.push_str("All checks passed.\n");
        } else {
            out.push_str(&parts.join(", "));
            out.push('\n');
        }
        out
    }
}
