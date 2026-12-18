//! `devlore spec validate`: every check in spec.md's validation table
//! (issue #10, AC6 to AC9). Every check is deterministic.
//!
//! Diagnostics come errors first, then warnings; within a level, in the
//! order of the table: header and type, required sections, unknown
//! sections, `when_ui`, `must_contain`, AC fields, AC ids against earlier
//! hand-offs, original request; then code references, unlabeled diagrams
//! and image hosts.
//!
//! Text inside code fences is not searched for code references or images.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::events::{AcFingerprint, fingerprint, request_hash};
use super::model::{Ac, Spec, ac_levels, acs_section_id, spec_type};
use super::read::{ReadBody, ReadError, read};
use super::render::tidy;
use crate::config::Config;
use crate::config::model::{LintLevel, MustContain, Required, RequiredWhen};

/// How serious a finding is. Errors block `submit`, `handoff` and
/// `approve`; warnings never block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Error,
    Warn,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
        }
    }
}

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub level: Level,
    /// What it's about: a section id, `AC3`, or `header`.
    pub subject: String,
    pub message: String,
}

impl Diagnostic {
    fn new(level: Level, subject: impl Into<String>, message: impl Into<String>) -> Self {
        Diagnostic {
            level,
            subject: subject.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for Diagnostic {
    /// `error  diagrams      required section is empty`, as in issue #10.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:<5}  {:<12}  {}",
            self.level.as_str(),
            self.subject,
            self.message
        )
    }
}

/// Whether any diagnostic is an error.
pub fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|d| d.level == Level::Error)
}

/// `2 errors, 2 warnings`.
pub fn summary(diagnostics: &[Diagnostic]) -> String {
    let count = |level| diagnostics.iter().filter(|d| d.level == level).count();
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    format!(
        "{}, {}",
        plural(count(Level::Error), "error"),
        plural(count(Level::Warn), "warning")
    )
}

/// Every diagnostic on its own line, then the [`summary`] line; ends with a
/// newline.
pub fn report(diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    for d in diagnostics {
        out.push_str(&d.to_string());
        out.push('\n');
    }
    out.push_str(&summary(diagnostics));
    out.push('\n');
    out
}

/// What validation needs from the spec's history (see
/// [`SpecState::history`](super::reduce::SpecState::history)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    /// Every earlier hand-off, in order.
    pub handoffs: Vec<HandoffRecord>,
    /// The original request's hash, recorded at `spec start`.
    pub request_hash: Option<String>,
}

/// The ACs recorded at one hand-off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandoffRecord {
    /// The hand-off's number, from 1.
    pub number: usize,
    pub acs: BTreeMap<u64, AcFingerprint>,
}

/// The AC id reuse rule (issue #10, AC7). An id recorded at an earlier
/// hand-off may only name the same criterion: one whose normalized WHEN or
/// THEN matches some version recorded for that id (rewording one of them is
/// an edit). Returns the number of the first hand-off that recorded the id
/// when `ac` is a different criterion, `None` when it's fine.
pub fn reused_at(ac: &Ac, history: &History) -> Option<usize> {
    let id = ac.id?;
    let now = fingerprint(ac);
    let recorded: Vec<(usize, &AcFingerprint)> = history
        .handoffs
        .iter()
        .filter_map(|h| h.acs.get(&id).map(|fp| (h.number, fp)))
        .collect();
    let same = recorded
        .iter()
        .any(|(_, fp)| fp.when == now.when || fp.then == now.then);
    if recorded.is_empty() || same {
        None
    } else {
        recorded.first().map(|(number, _)| *number)
    }
}

/// The next AC id never used: one more than every id recorded at a
/// hand-off or present in `spec`.
pub fn next_free_ac(spec: &Spec, history: &History) -> u64 {
    let recorded = history.handoffs.iter().flat_map(|h| h.acs.keys().copied());
    let present = spec.acs.iter().filter_map(|ac| ac.id);
    recorded.chain(present).max().unwrap_or(0) + 1
}

/// Reads and validates a body. A body whose header can't be read gives the
/// header error alone, and no spec.
pub fn validate_body(
    body: &str,
    config: &Config,
    history: &History,
) -> (Option<ReadBody>, Vec<Diagnostic>) {
    match read(body, config) {
        Ok(read) => {
            let diagnostics = validate(
                &read.spec,
                Some(read.original_request.as_deref().unwrap_or("")),
                config,
                history,
            )
            .into_iter()
            .map(|d| {
                // A body without the block reads as an empty request.
                if read.original_request.is_none() && d.subject == ORIGINAL_REQUEST {
                    Diagnostic::new(
                        d.level,
                        ORIGINAL_REQUEST,
                        "original request block is missing",
                    )
                } else {
                    d
                }
            })
            .collect();
            (Some(read), diagnostics)
        }
        Err(err) => (None, vec![header_error(&err)]),
    }
}

const HEADER: &str = "header";
const ORIGINAL_REQUEST: &str = "original";

fn header_error(err: &ReadError) -> Diagnostic {
    Diagnostic::new(Level::Error, HEADER, err.to_string())
}

/// Validates a spec. `original_request` is the text of the body's
/// original-request block (for JSON input, the text recorded at `spec
/// start`); `None` skips that check.
pub fn validate(
    spec: &Spec,
    original_request: Option<&str>,
    config: &Config,
    history: &History,
) -> Vec<Diagnostic> {
    let ty = match spec_type(config, &spec.spec_type) {
        Ok(ty) => ty,
        Err(err) => return vec![header_error(&ReadError::UnknownType(err))],
    };
    let mut out = Vec::new();
    let acs_id = acs_section_id(ty);
    let sections: Vec<_> = ty.sections.iter().flatten().collect();
    let text_of = |id: &str| -> Option<String> {
        if Some(id) == acs_id {
            let present = !spec.acs.is_empty() || spec.sections.contains_key(id);
            present.then(|| {
                if spec.acs.is_empty() {
                    String::new()
                } else {
                    "acs".into()
                }
            })
        } else {
            spec.sections.get(id).map(|t| tidy(t).to_string())
        }
    };

    // Required sections present and not empty; then unknown sections; then
    // `when_ui`.
    let required_check = |out: &mut Vec<Diagnostic>, id: &str, suffix: &str| match text_of(id) {
        None => out.push(Diagnostic::new(
            Level::Error,
            id,
            format!("required section is missing{suffix}"),
        )),
        Some(text) if text.is_empty() => out.push(Diagnostic::new(
            Level::Error,
            id,
            format!("required section is empty{suffix}"),
        )),
        Some(_) => {}
    };
    for s in &sections {
        if s.required == Some(Required::Always(true)) {
            required_check(&mut out, s.id.as_deref().unwrap_or(""), "");
        }
    }
    let known: BTreeSet<&str> = sections.iter().filter_map(|s| s.id.as_deref()).collect();
    for id in spec.sections.keys() {
        if !known.contains(id.as_str()) {
            out.push(Diagnostic::new(
                Level::Error,
                id,
                format!(
                    "unknown section: type `{}` has no such section",
                    spec.spec_type
                ),
            ));
        }
    }
    if acs_id.is_none() && !spec.acs.is_empty() {
        out.push(Diagnostic::new(
            Level::Error,
            "acs",
            format!(
                "type `{}` has no acceptance criteria section",
                spec.spec_type
            ),
        ));
    }
    if spec.ui {
        for s in &sections {
            if s.required == Some(Required::When(RequiredWhen::WhenUi)) {
                required_check(&mut out, s.id.as_deref().unwrap_or(""), " (ui is true)");
            }
        }
    }

    // must_contain, on sections that have text.
    for s in &sections {
        let (Some(id), Some(must)) = (s.id.as_deref(), s.must_contain) else {
            continue;
        };
        if Some(id) == acs_id {
            continue;
        }
        let Some(text) = spec.sections.get(id).filter(|t| !tidy(t).is_empty()) else {
            continue;
        };
        let (found, what) = match must {
            MustContain::Mermaid => (has_mermaid(text), "a ```mermaid block"),
            MustContain::Table => (has_table(text), "a markdown table"),
        };
        if !found {
            out.push(Diagnostic::new(
                Level::Error,
                id,
                format!("must contain {what}"),
            ));
        }
    }

    // AC fields.
    let levels = ac_levels(config);
    let mut acs: Vec<&Ac> = spec.acs.iter().collect();
    acs.sort_by_key(|ac| ac.id.unwrap_or(u64::MAX));
    let mut seen = BTreeSet::new();
    let mut duplicated = BTreeSet::new();
    for ac in &acs {
        let label = ac.label();
        if ac.id.is_none() {
            out.push(Diagnostic::new(Level::Error, &label, "missing id"));
        }
        if let Some(id) = ac.id
            && !seen.insert(id)
            && duplicated.insert(id)
        {
            out.push(Diagnostic::new(
                Level::Error,
                &label,
                "id is used more than once",
            ));
        }
        let level = ac.level.trim();
        if level.is_empty() {
            out.push(Diagnostic::new(Level::Error, &label, "missing level"));
        } else if !levels.iter().any(|l| l == level) {
            out.push(Diagnostic::new(
                Level::Error,
                &label,
                format!("level `{level}` is not one of: {}", levels.join(", ")),
            ));
        }
        for (word, value) in [("GIVEN", &ac.given), ("WHEN", &ac.when), ("THEN", &ac.then)] {
            if value.trim().is_empty() {
                out.push(Diagnostic::new(
                    Level::Error,
                    &label,
                    format!("missing {word}"),
                ));
            } else if value.trim().lines().any(|line| line.trim().is_empty()) {
                // A blank line ends the bullet in the rendered body, so the
                // rest would read back as `extra`.
                out.push(Diagnostic::new(
                    Level::Error,
                    &label,
                    format!(
                        "{}: a blank line ends the field; put more text in extra",
                        word.to_lowercase()
                    ),
                ));
            }
        }
    }
    if let Some(s) = sections
        .iter()
        .find(|s| s.id.as_deref() == acs_id && acs_id.is_some())
    {
        let min = s.min.unwrap_or(0);
        let n = spec.acs.len() as i64;
        if n > 0 && n < min {
            out.push(Diagnostic::new(
                Level::Error,
                acs_id.unwrap_or(""),
                format!("needs at least {min} acceptance criteria, has {n}"),
            ));
        }
    }

    // AC ids against earlier hand-offs.
    let next_free = next_free_ac(spec, history);
    for ac in &acs {
        if let Some(number) = reused_at(ac, history) {
            out.push(Diagnostic::new(
                Level::Error,
                ac.label(),
                format!(
                    "id was used at hand-off {number} for a different criterion; use a new id (next free: AC{next_free})"
                ),
            ));
        }
    }

    // Original request.
    if let (Some(recorded), Some(text)) = (&history.request_hash, original_request)
        && request_hash(text) != *recorded
    {
        out.push(Diagnostic::new(
            Level::Error,
            ORIGINAL_REQUEST,
            "original request changed",
        ));
    }

    // Warnings (and code references at their configured level), over every
    // text: sections in type order, unknown sections, then ACs.
    let mut texts: Vec<(String, &str)> = Vec::new();
    for s in &sections {
        if let Some(id) = s.id.as_deref()
            && let Some(text) = spec.sections.get(id)
        {
            texts.push((id.to_string(), text));
        }
    }
    for (id, text) in &spec.sections {
        if !known.contains(id.as_str()) {
            texts.push((id.clone(), text));
        }
    }
    for ac in &acs {
        for value in [&ac.given, &ac.when, &ac.then, &ac.extra] {
            texts.push((ac.label(), value));
        }
    }

    let lint = config
        .spec
        .as_ref()
        .and_then(|s| s.lint.as_ref())
        .and_then(|l| l.code_references)
        .unwrap_or(LintLevel::Warn);
    let lint_level = match lint {
        LintLevel::Off => None,
        LintLevel::Warn => Some(Level::Warn),
        LintLevel::Error => Some(Level::Error),
    };
    if let Some(level) = lint_level {
        for (subject, text) in &texts {
            for reference in code_references(text) {
                out.push(Diagnostic::new(
                    level,
                    subject,
                    format!("code reference `{reference}`: specs describe behavior, not files"),
                ));
            }
        }
    }

    let mut mermaid_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (subject, text) in &texts {
        for block in mermaid_blocks(text) {
            let n = mermaid_counts.entry(subject.as_str()).or_default();
            *n += 1;
            if !mentions_ac(&block) {
                out.push(Diagnostic::new(
                    Level::Warn,
                    subject,
                    format!("mermaid block {n} doesn't mention any AC"),
                ));
            }
        }
    }

    let branch = config.assets.as_ref().and_then(|a| a.branch.as_deref());
    for (subject, text) in &texts {
        for url in image_urls(text) {
            if !on_assets_branch(&url, branch) {
                let message = match branch {
                    Some(b) => format!("image `{url}` is not on the assets branch `{b}`"),
                    None => format!("image `{url}` is not a relative link"),
                };
                out.push(Diagnostic::new(Level::Warn, subject, message));
            }
        }
    }

    out.sort_by_key(|d| d.level);
    out
}

/// Lines outside code fences.
fn unfenced_lines(text: &str) -> Vec<&str> {
    let mut in_fence = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            lines.push(line);
        }
    }
    lines
}

/// The contents of every ```` ```mermaid ```` block.
fn mermaid_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    let mut in_other = false;
    for line in text.lines() {
        let t = line.trim();
        let is_fence = t.starts_with("```") || t.starts_with("~~~");
        match (&mut current, is_fence) {
            (Some(lines), false) => lines.push(line),
            (Some(_), true) => blocks.push(current.take().unwrap_or_default().join("\n")),
            (None, true) if in_other => in_other = false,
            (None, true) if t.trim_start_matches(['`', '~']).trim() == "mermaid" => {
                current = Some(Vec::new())
            }
            (None, true) => in_other = true,
            (None, false) => {}
        }
    }
    if let Some(lines) = current {
        blocks.push(lines.join("\n"));
    }
    blocks
}

fn has_mermaid(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim();
        (t.starts_with("```") || t.starts_with("~~~"))
            && t.trim_start_matches(['`', '~']).trim() == "mermaid"
    })
}

/// A `|` header line directly followed by a `|---|` separator line.
fn has_table(text: &str) -> bool {
    let lines = unfenced_lines(text);
    lines.windows(2).any(|pair| {
        let (head, sep) = (pair[0].trim(), pair[1].trim());
        head.starts_with('|')
            && sep.contains('|')
            && sep.contains('-')
            && sep.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
    })
}

/// Whether the text mentions `AC<k>`.
fn mentions_ac(text: &str) -> bool {
    text.match_indices("AC").any(|(i, _)| {
        text[i + 2..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// File references: `name.ext:42` (any path, line and column) and paths
/// with a `/` ending in `name.ext`. URLs and link targets don't count.
pub fn code_references(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in unfenced_lines(text) {
        for token in line.split_whitespace() {
            if token.contains("://") || token.contains("](") || token.starts_with("](") {
                continue;
            }
            let wrapper = |c: char| "`*_'\"()[]{}<>,;!?".contains(c);
            let token = token
                .trim_start_matches(wrapper)
                .trim_end_matches(|c: char| wrapper(c) || c == '.' || c == ':');
            if is_code_reference(token) && !found.iter().any(|f| f == token) {
                found.push(token.to_string());
            }
        }
    }
    found
}

fn is_code_reference(token: &str) -> bool {
    let valid_chars = token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-@~:".contains(c));
    if !valid_chars || token.is_empty() {
        return false;
    }
    // Strip `:line` and `:line:col`.
    let mut path = token;
    let mut has_line = false;
    while let Some((head, tail)) = path.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            path = head;
            has_line = true;
        } else {
            break;
        }
    }
    if path.contains(':') {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let file_like = !stem.is_empty()
        && (1..=6).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic());
    let has_path = path.contains('/') && path.split('/').skip(1).all(|seg| !seg.is_empty());
    file_like && (has_line || has_path)
}

/// Image URLs: `![alt](url)` and `<img src="url">`, outside code fences.
fn image_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for line in unfenced_lines(text) {
        let mut rest = line;
        while let Some(start) = rest.find("![") {
            rest = &rest[start + 2..];
            let Some(close) = rest.find("](") else { break };
            rest = &rest[close + 2..];
            let end = rest.find(')').unwrap_or(rest.len());
            let url = rest[..end].split_whitespace().next().unwrap_or("");
            let url = url.trim_matches(['<', '>']);
            if !url.is_empty() {
                urls.push(url.to_string());
            }
            rest = &rest[end..];
        }
        let mut rest = line;
        while let Some(start) = rest.find("<img") {
            rest = &rest[start + 4..];
            let Some(src) = rest.find("src=") else { break };
            rest = &rest[src + 4..];
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'');
            let url = match quote {
                Some(q) => rest[1..].split(q).next().unwrap_or(""),
                None => rest.split([' ', '>']).next().unwrap_or(""),
            };
            if !url.is_empty() {
                urls.push(url.to_string());
            }
        }
    }
    urls
}

/// An image is on the assets branch when a path segment of its URL is the
/// branch name (`…/raw/branch/devlore-assets/issues/42/…`,
/// `raw.githubusercontent.com/o/r/devlore-assets/…`). With no branch
/// configured, only relative links pass.
fn on_assets_branch(url: &str, branch: Option<&str>) -> bool {
    match branch {
        Some(branch) => {
            let path = url.split(['?', '#']).next().unwrap_or(url);
            path.split('/').any(|seg| seg == branch)
        }
        None => !url.contains("://") && !url.starts_with("//"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_references_find_files_and_paths_only() {
        let text = "See `app/export.ts:42`, export.ts:10:2 and docs/design/spec.md.\n\
                    Not: Node.js, e.g. this, and/or, 16:9, v1.2, https://x.io/a/b.ts, [x](a/b.md)";
        assert_eq!(
            code_references(text),
            ["app/export.ts:42", "export.ts:10:2", "docs/design/spec.md"]
        );
    }

    #[test]
    fn code_references_skip_fences() {
        assert!(code_references("```\napp/x.ts:1\n```").is_empty());
    }

    #[test]
    fn mermaid_blocks_are_found_and_labels_checked() {
        let text = "```mermaid\nflowchart LR\n  A --> B\n```\n\n```text\nx\n```\n\n```mermaid\nA -->|AC2| B\n```";
        let blocks = mermaid_blocks(text);
        assert_eq!(blocks.len(), 2);
        assert!(!mentions_ac(&blocks[0]));
        assert!(mentions_ac(&blocks[1]));
        assert!(!mentions_ac("ACME"));
    }

    #[test]
    fn tables_need_a_separator_line() {
        assert!(has_table("| a | b |\n| --- | :-: |\n| 1 | 2 |"));
        assert!(!has_table("| a | b |\n| 1 | 2 |"));
    }

    #[test]
    fn images_on_the_assets_branch_pass() {
        let text = "![a](https://f.io/o/r/raw/branch/devlore-assets/issues/1/x.png) \
                    <img src=\"https://imgur.com/x.png\" />";
        let urls = image_urls(text);
        assert_eq!(urls.len(), 2);
        assert!(on_assets_branch(&urls[0], Some("devlore-assets")));
        assert!(!on_assets_branch(&urls[1], Some("devlore-assets")));
        assert!(on_assets_branch("img/x.png", None));
        assert!(!on_assets_branch(&urls[1], None));
    }
}
