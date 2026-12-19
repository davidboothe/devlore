//! `devlore ac coverage <n>` (issue #15, spec.md): the pure parts. Which
//! tests carry which AC id, matched with `spec.ac.test_id_pattern`, and the
//! table the command prints.
//!
//! The binary lists the files git tracks and hands each line here; nothing
//! in this module reads a file.
//!
//! # Matching
//!
//! The pattern is a regular expression with two placeholders: `{issue}`,
//! the issue number, and `{n}`, an AC's number
//! (`"\\[#{issue}-AC{n}\\]"`). Both stand for whole numbers: a match whose
//! issue or AC number has another digit right before or after it doesn't
//! count, whatever the rest of the pattern says. So with the pattern
//! `#{issue}-AC{n}`, `#142-AC1` is not issue 42's AC1 and `#42-AC10` is not
//! its AC1, though the regular expression alone would find both.

use regex::Regex;

/// The level whose ACs QA checks, not tests.
pub const QA_LEVEL: &str = "qa";

/// A compiled `spec.ac.test_id_pattern` for one issue.
#[derive(Debug, Clone)]
pub struct IdMatcher {
    re: Regex,
}

/// Why a pattern can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError(pub String);

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl IdMatcher {
    /// Builds the matcher for issue `issue` from `pattern`, which must hold
    /// `{n}` exactly once and `{issue}` at most once.
    pub fn new(pattern: &str, issue: u64) -> Result<Self, PatternError> {
        let count = |p: &str| pattern.matches(p).count();
        if count("{n}") != 1 {
            return Err(PatternError(format!(
                "spec.ac.test_id_pattern `{pattern}` must contain `{{n}}` exactly once"
            )));
        }
        if count("{issue}") > 1 {
            return Err(PatternError(format!(
                "spec.ac.test_id_pattern `{pattern}` must contain `{{issue}}` at most once"
            )));
        }
        let source = pattern
            .replace("{issue}", &format!("(?P<issue>{issue})"))
            .replace("{n}", "(?P<n>[0-9]+)");
        let re = Regex::new(&source).map_err(|e| {
            PatternError(format!(
                "spec.ac.test_id_pattern `{pattern}` is not a regular expression: {e}"
            ))
        })?;
        Ok(IdMatcher { re })
    }

    /// The AC numbers `line` carries, each with the text that matched, in
    /// order of appearance.
    pub fn find(&self, line: &str) -> Vec<(u64, String)> {
        let digit_at = |i: usize| line.as_bytes().get(i).is_some_and(u8::is_ascii_digit);
        let digit_before = |i: usize| i > 0 && digit_at(i - 1);
        let whole = |m: regex::Match<'_>| !digit_before(m.start()) && !digit_at(m.end());
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= line.len() {
            let Some(caps) = self.re.captures_at(line, pos) else {
                break;
            };
            let all = caps.get(0).expect("group 0 always matches");
            let n = caps.name("n").expect("the pattern has {n}");
            let issue_ok = caps.name("issue").is_none_or(whole);
            if issue_ok
                && whole(n)
                && let Ok(id) = n.as_str().parse::<u64>()
            {
                out.push((id, all.as_str().to_string()));
                pos = all.end().max(all.start() + 1);
            } else {
                // Look again one character on: a whole match may start
                // inside this one. But never inside a run of digits: a
                // match starting there (after a digit) is never whole, and
                // retrying at each digit of a long run would rescan the
                // line once per digit.
                pos = all.start() + 1;
                while pos < line.len() && digit_before(pos) && digit_at(pos) {
                    pos += 1;
                }
            }
            while pos < line.len() && !line.is_char_boundary(pos) {
                pos += 1;
            }
        }
        out
    }

    /// Whether `line` carries AC `n`.
    pub fn matches(&self, line: &str, n: u64) -> bool {
        self.find(line).iter().any(|(id, _)| *id == n)
    }
}

/// A test that carries an AC id: where, and the id as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The file, relative to the repository root.
    pub path: String,
    /// 1-based.
    pub line: usize,
    /// The matched text, e.g. `[#42-AC1]`.
    pub text: String,
}

/// One AC of the spec: its number and level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcRow {
    pub id: u64,
    pub level: String,
}

/// Every hit for `ac` among `hits` (AC number, hit).
fn hits_for(ac: u64, hits: &[(u64, Hit)]) -> Vec<&Hit> {
    hits.iter()
        .filter(|(id, _)| *id == ac)
        .map(|(_, h)| h)
        .collect()
}

/// The coverage of a spec's ACs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    /// The table, as `ac coverage` prints it.
    pub table: String,
    /// The ACs no test carries (QA-level ones aside), in order.
    pub missing: Vec<u64>,
}

/// The `ac coverage` table for `acs`, given every hit found (AC number,
/// hit):
///
/// ```text
/// AC    LEVEL  TESTS
/// AC1   unit   app/export.test.ts:12  [#42-AC1]
/// AC4   story  -
/// AC5   qa     (qa level: checked by the QA role, not by tests)
/// 4 of 5 covered · 1 missing: AC4
/// ```
///
/// An AC at the `qa` level is checked by the QA role and counts as
/// covered. An AC with several tests gets one line per test. A missing AC
/// is a warning: the caller still exits 0.
pub fn table(acs: &[AcRow], hits: &[(u64, Hit)]) -> Coverage {
    let ids: Vec<String> = acs.iter().map(|a| format!("AC{}", a.id)).collect();
    let id_width = ids.iter().map(String::len).chain([4]).max().unwrap_or(4) + 2;
    let level_width = acs
        .iter()
        .map(|a| a.level.chars().count())
        .chain(["LEVEL".len()])
        .max()
        .unwrap_or(5)
        + 2;
    let pad = |s: &str, w: usize| format!("{s}{}", " ".repeat(w.saturating_sub(s.chars().count())));
    let mut out = format!(
        "{}{}TESTS\n",
        pad("AC", id_width),
        pad("LEVEL", level_width)
    );
    let mut missing = Vec::new();
    for (ac, id) in acs.iter().zip(&ids) {
        let lead = format!("{}{}", pad(id, id_width), pad(&ac.level, level_width));
        if ac.level == QA_LEVEL {
            out.push_str(&format!(
                "{lead}(qa level: checked by the QA role, not by tests)\n"
            ));
            continue;
        }
        let found = hits_for(ac.id, hits);
        if found.is_empty() {
            missing.push(ac.id);
            out.push_str(&format!("{lead}-\n"));
            continue;
        }
        for (i, hit) in found.iter().enumerate() {
            let start = if i == 0 {
                lead.clone()
            } else {
                " ".repeat(id_width + level_width)
            };
            out.push_str(&format!("{start}{}:{}  {}\n", hit.path, hit.line, hit.text));
        }
    }
    let covered = acs.len() - missing.len();
    out.push_str(&format!("{covered} of {} covered", acs.len()));
    if missing.is_empty() {
        out.push('\n');
    } else {
        let list: Vec<String> = missing.iter().map(|n| format!("AC{n}")).collect();
        out.push_str(&format!(
            " · {} missing: {}\n",
            missing.len(),
            list.join(", ")
        ));
    }
    Coverage {
        table: out,
        missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // CodeRabbit review: a long run of digits is scanned once, not once
    // per digit, and a whole id after it is still found.
    #[test]
    fn a_long_digit_run_is_not_rescanned_per_digit() {
        let m = IdMatcher::new("{n}", 42).unwrap();
        let line = format!("{} AC 7", "9".repeat(200_000));
        let started = std::time::Instant::now();
        let found = m.find(&line);
        assert_eq!(found.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [7]);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let bracketed = IdMatcher::new("\\[#{issue}-AC{n}\\]", 42).unwrap();
        assert!(bracketed.matches("[#142-AC1] [#42-AC1]", 1));
    }

    #[test]
    fn a_pattern_without_n_is_refused() {
        assert!(IdMatcher::new("\\[#{issue}\\]", 42).is_err());
        assert!(IdMatcher::new("{n}{n}", 42).is_err());
        assert!(IdMatcher::new("([{n}", 42).is_err());
    }

    #[test]
    fn an_unbracketed_pattern_is_still_anchored_on_whole_numbers() {
        let m = IdMatcher::new("#{issue}-AC{n}", 42).unwrap();
        assert!(m.matches("// #42-AC1", 1));
        assert!(!m.matches("// #142-AC1", 1));
        assert!(!m.matches("// #42-AC10", 1));
        assert!(m.matches("// #42-AC10", 10));
        assert!(!m.matches("// #421-AC1", 1));
        let m = IdMatcher::new("{issue}-AC{n}", 42).unwrap();
        // The first candidate (`142-AC1`'s `42-AC1`) isn't whole, the
        // second on the line is.
        assert_eq!(
            m.find("142-AC1 and 42-AC3"),
            vec![(3, "42-AC3".to_string())]
        );
    }

    #[test]
    fn several_ids_on_one_line_and_non_ascii_text() {
        let m = IdMatcher::new("\\[#{issue}-AC{n}\\]", 7).unwrap();
        assert_eq!(
            m.find("é [#7-AC1] ü [#7-AC2]"),
            vec![(1, "[#7-AC1]".into()), (2, "[#7-AC2]".into())]
        );
    }
}
