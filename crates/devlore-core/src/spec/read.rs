//! Reading an issue body back into a [`Spec`] (spec.md, "Edits made directly
//! on the forge still work"; issue #10, AC5 and AC6).
//!
//! [`read`] parses what [`render`](super::render::render) writes, and also a
//! body a human edited on the forge, as long as the header line and the
//! `##` headings are intact:
//!
//! - A `##` heading the type defines maps to that section's id. Any other
//!   `##` heading is kept as a section whose id is the heading text, so
//!   validation reports it as unknown.
//! - In the acceptance criteria section, `### Group` starts a group and a
//!   line starting `**ACn.**` starts a criterion, with its level in
//!   `*(level)*` or `(level)` after it. `- GIVEN`, `- WHEN` and `- THEN`
//!   bullets (or `*` bullets) fill the fields; indented lines right under a
//!   bullet continue it. Anything else under a criterion is its `extra`,
//!   with up to two spaces of indent removed. Text before the first
//!   criterion is the section's intro, kept under its id in `sections`.
//!   A missing bullet reads as an empty field.
//! - The last `<details>` block whose summary is `Original request` is the
//!   original request; anything after it is dropped.
//! - Headings inside code fences are text. Text between the header and the
//!   first `##` heading is dropped.
//!
//! The criteria come back sorted by id, as rendering orders them.

use serde::Deserialize;

use super::model::{Ac, Spec, TypeError, acs_section_id, spec_type};
use super::render::{HEADER_PREFIX, HEADER_SUFFIX, ORIGINAL_REQUEST_SUMMARY, tidy};
use crate::config::Config;

/// A body read back: the spec and the original request's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBody {
    pub spec: Spec,
    /// The original-request block's text, if the body has one.
    pub original_request: Option<String>,
}

/// Why a body couldn't be read as a spec. Validation reports each as the
/// "Header block present, type known" error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The first line isn't a `devlore:spec v1` header.
    MissingHeader,
    /// The header's JSON doesn't parse, or has no `type`.
    MalformedHeader(String),
    /// The header names a type config doesn't define.
    UnknownType(TypeError),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::MissingHeader => {
                write!(f, "the first line is not a `devlore:spec v1` header")
            }
            ReadError::MalformedHeader(why) => write!(f, "the header is malformed: {why}"),
            ReadError::UnknownType(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ReadError {}

/// The header's fields.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Header {
    #[serde(rename = "type")]
    pub spec_type: String,
    #[serde(default)]
    pub ui: bool,
    #[serde(default)]
    pub parent: Option<u64>,
    #[serde(default)]
    pub merge: Option<String>,
}

/// Parses a header line. Unknown keys are ignored.
pub fn parse_header(line: &str) -> Result<Header, ReadError> {
    let line = line.trim();
    let json = line
        .strip_prefix(HEADER_PREFIX.trim_end())
        .and_then(|rest| rest.strip_suffix(HEADER_SUFFIX.trim_start()))
        .ok_or(ReadError::MissingHeader)?;
    serde_json::from_str(json.trim()).map_err(|e| ReadError::MalformedHeader(e.to_string()))
}

/// Reads a body. Fails only on the header; everything else is tolerated
/// and left for validation to judge.
pub fn read(body: &str, config: &Config) -> Result<ReadBody, ReadError> {
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = body.split('\n').collect();
    let header = parse_header(lines.first().copied().unwrap_or(""))?;
    let ty = spec_type(config, &header.spec_type).map_err(ReadError::UnknownType)?;
    let acs_id = acs_section_id(ty);

    let rest = &lines[1..];
    let (rest, original_request) = split_original_request(rest);

    let mut spec = Spec {
        spec_type: header.spec_type,
        ui: header.ui,
        parent: header.parent,
        merge: header.merge,
        ..Spec::default()
    };
    for (heading, section_lines) in split_sections(rest) {
        let id = ty
            .sections
            .iter()
            .flatten()
            .find(|s| {
                s.heading
                    .as_deref()
                    .is_some_and(|h| h.trim().eq_ignore_ascii_case(heading.trim()))
            })
            .and_then(|s| s.id.clone())
            .unwrap_or_else(|| heading.trim().to_string());
        if Some(id.as_str()) == acs_id || (acs_id.is_none() && id == "acs") {
            let (intro, acs) = parse_acs(&section_lines);
            spec.acs.extend(acs);
            if !intro.is_empty() {
                append(&mut spec, id, intro);
            }
        } else {
            let text = tidy(&section_lines.join("\n")).to_string();
            append(&mut spec, id, text);
        }
    }
    spec.acs.sort_by_key(|ac| ac.id.unwrap_or(u64::MAX));
    Ok(ReadBody {
        spec,
        original_request,
    })
}

/// Adds a section's text; a heading that appears twice has its texts joined.
fn append(spec: &mut Spec, id: String, text: String) {
    match spec.sections.get_mut(&id) {
        Some(existing) if !text.is_empty() => {
            if !existing.is_empty() {
                existing.push_str("\n\n");
            }
            existing.push_str(&text);
        }
        Some(_) => {}
        None => {
            spec.sections.insert(id, text);
        }
    }
}

/// Whether `line` opens or closes a code fence.
fn is_fence(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

/// Splits off the last original-request block outside code fences.
fn split_original_request<'a>(lines: &'a [&'a str]) -> (&'a [&'a str], Option<String>) {
    let mut in_fence = false;
    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || line.trim() != "<details>" {
            continue;
        }
        let summary = lines[i + 1..].iter().find(|l| !l.trim().is_empty());
        if summary.is_some_and(|s| s.trim() == ORIGINAL_REQUEST_SUMMARY) {
            start = Some(i);
        }
    }
    let Some(start) = start else {
        return (lines, None);
    };
    let block = &lines[start + 1..];
    let summary = block
        .iter()
        .position(|l| l.trim() == ORIGINAL_REQUEST_SUMMARY)
        .unwrap_or(0);
    let content = &block[summary + 1..];
    let end = content
        .iter()
        .rposition(|l| l.trim() == "</details>")
        .unwrap_or(content.len());
    let text = tidy(&content[..end].join("\n")).to_string();
    (&lines[..start], Some(text))
}

/// Splits lines into `##` sections, ignoring headings in code fences.
fn split_sections<'a>(lines: &[&'a str]) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut sections: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut in_fence = false;
    for &line in lines {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        if !in_fence && let Some(heading) = line.strip_prefix("## ") {
            sections.push((heading, Vec::new()));
            continue;
        }
        if let Some((_, body)) = sections.last_mut() {
            body.push(line);
        }
    }
    sections
}

/// Which field a bullet fills.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Given,
    When,
    Then,
}

/// A criterion being read.
struct Current<'a> {
    ac: Ac,
    /// The field the last bullet filled, while lines may continue it.
    last: Option<Field>,
    /// A blank line was seen since the last bullet or continuation.
    blank: bool,
    /// Set once the extra part has started: no more bullets.
    extra: Option<Vec<&'a str>>,
}

impl Current<'_> {
    fn finish(self) -> Ac {
        let mut ac = self.ac;
        if let Some(lines) = self.extra {
            let lines: Vec<&str> = lines.into_iter().map(dedent).collect();
            ac.extra = tidy(&lines.join("\n")).to_string();
        }
        ac
    }

    fn field(&mut self, field: Field) -> &mut String {
        match field {
            Field::Given => &mut self.ac.given,
            Field::When => &mut self.ac.when,
            Field::Then => &mut self.ac.then,
        }
    }
}

/// Removes up to two leading spaces.
fn dedent(line: &str) -> &str {
    line.strip_prefix("  ")
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line)
}

/// Parses `**ACn.**` with an optional level after it. `**AC?.**` (how an
/// AC without an id renders) and `**AC.**` read as no id.
fn parse_ac_line(line: &str) -> Option<(Option<u64>, String)> {
    let rest = line.trim().strip_prefix("**AC")?;
    let (id, rest) = rest.split_once(".**")?;
    let id = if id.is_empty() || id == "?" {
        None
    } else {
        Some(id.parse().ok()?)
    };
    let rest = rest.trim();
    let level = rest
        .strip_prefix("*(")
        .and_then(|r| r.strip_suffix(")*"))
        .or_else(|| rest.strip_prefix("_(").and_then(|r| r.strip_suffix(")_")))
        .or_else(|| rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')))
        .unwrap_or("");
    Some((id, level.trim().to_string()))
}

/// Parses a GIVEN / WHEN / THEN bullet.
fn parse_bullet(line: &str) -> Option<(Field, &str)> {
    let rest = line.trim_start();
    let rest = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))?
        .trim_start();
    for (word, field) in [
        ("GIVEN", Field::Given),
        ("WHEN", Field::When),
        ("THEN", Field::Then),
    ] {
        if let Some(value) = rest.strip_prefix(word)
            && (value.is_empty() || value.starts_with(' '))
        {
            return Some((field, value.trim()));
        }
    }
    None
}

/// Parses the acceptance criteria section: its intro and its criteria.
fn parse_acs(lines: &[&str]) -> (String, Vec<Ac>) {
    let mut intro: Vec<&str> = Vec::new();
    let mut acs = Vec::new();
    let mut group = String::new();
    let mut current: Option<Current> = None;
    let mut in_fence = false;

    for &line in lines {
        let fence = is_fence(line);
        if !in_fence && !fence {
            if let Some(heading) = line.strip_prefix("### ") {
                acs.extend(current.take().map(Current::finish));
                group = heading.trim().to_string();
                continue;
            }
            if let Some((id, level)) = parse_ac_line(line) {
                acs.extend(current.take().map(Current::finish));
                current = Some(Current {
                    ac: Ac {
                        id,
                        group: group.clone(),
                        level,
                        ..Ac::default()
                    },
                    last: None,
                    blank: false,
                    extra: None,
                });
                continue;
            }
        }
        if fence {
            in_fence = !in_fence;
        }
        let Some(cur) = current.as_mut() else {
            intro.push(line);
            continue;
        };
        if let Some(extra) = cur.extra.as_mut() {
            extra.push(line);
            continue;
        }
        if line.trim().is_empty() {
            cur.blank = true;
            continue;
        }
        if !fence && let Some((field, value)) = parse_bullet(line) {
            let slot = cur.field(field);
            if !slot.is_empty() {
                slot.push('\n');
            }
            slot.push_str(value);
            cur.last = Some(field);
            cur.blank = false;
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        match cur.last {
            Some(field) if !cur.blank && indented && !fence => {
                let slot = cur.field(field);
                slot.push('\n');
                slot.push_str(dedent(line).trim_end());
            }
            _ => cur.extra = Some(vec![line]),
        }
    }
    acs.extend(current.take().map(Current::finish));
    (tidy(&intro.join("\n")).to_string(), acs)
}
