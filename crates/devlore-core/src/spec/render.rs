//! Rendering a spec into its issue body (spec.md, "Writing a spec";
//! issue #10, AC3 and AC4).
//!
//! The body is, in order, separated by blank lines:
//!
//! 1. the header line, `<!-- devlore:spec v1 {"type":…,"ui":…} -->`, with
//!    keys in the fixed order `type`, `ui`, `parent`, `merge`;
//! 2. every section the spec has, in the type's order, as `## Heading`
//!    followed by its text; sections the type doesn't define come after, in
//!    id order, with the id as heading, so validation can report them;
//! 3. the original request, in a collapsed `<details>` block.
//!
//! Acceptance criteria are sorted by id. Criteria without a group come
//! first; the groups follow in order of their lowest AC id, each under a
//! `### Group` heading. Each criterion is `**ACn.** *(level)*`, then one
//! `- GIVEN`, `- WHEN`, `- THEN` bullet per non-empty field (continuation
//! lines indented two spaces), then a blank line and `extra` indented two
//! spaces, so tables and examples sit under the THEN bullet.
//!
//! The same input always gives the same bytes, and the body ends with one
//! newline.

use serde_json::Value;

use super::model::{Ac, Spec, acs_section_id};
use crate::config::model::SpecType;

/// Everything on the header line before the JSON.
pub const HEADER_PREFIX: &str = "<!-- devlore:spec v1 ";
/// Everything on the header line after the JSON.
pub const HEADER_SUFFIX: &str = " -->";
/// The `<summary>` of the original-request block.
pub const ORIGINAL_REQUEST_SUMMARY: &str = "<summary>Original request</summary>";

/// The header line, without a newline.
pub fn header_line(spec: &Spec) -> String {
    let mut fields = vec![
        format!("\"type\":{}", json_string(&spec.spec_type)),
        format!("\"ui\":{}", spec.ui),
    ];
    if let Some(parent) = spec.parent {
        fields.push(format!("\"parent\":{parent}"));
    }
    if let Some(merge) = &spec.merge {
        fields.push(format!("\"merge\":{}", json_string(merge)));
    }
    let json = format!("{{{}}}", fields.join(","))
        // `-->` would close the HTML comment early.
        .replace("-->", "--\\u003e");
    format!("{HEADER_PREFIX}{json}{HEADER_SUFFIX}")
}

fn json_string(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

/// The original-request block, without a trailing newline.
pub fn original_request_block(text: &str) -> String {
    format!(
        "<details>\n{ORIGINAL_REQUEST_SUMMARY}\n\n{}\n\n</details>",
        tidy(text)
    )
}

/// Renders the body. `ty` is the spec's type from config; `original_request`
/// is the text recorded at `spec start`, or `None` to leave the block out.
pub fn render(spec: &Spec, ty: &SpecType, original_request: Option<&str>) -> String {
    let mut blocks = vec![header_line(spec)];
    let acs_id = acs_section_id(ty);
    let mut known = Vec::new();
    for section in ty.sections.iter().flatten() {
        let id = section.id.as_deref().unwrap_or("");
        let heading = section.heading.as_deref().unwrap_or(id);
        known.push(id);
        if Some(id) == acs_id {
            if !spec.acs.is_empty() || spec.sections.contains_key(id) {
                let intro = spec.sections.get(id).map_or("", String::as_str);
                blocks.push(render_acs(heading, intro, &spec.acs));
            }
        } else if let Some(text) = spec.sections.get(id) {
            blocks.push(section_block(heading, text));
        }
    }
    for (id, text) in &spec.sections {
        if !known.contains(&id.as_str()) {
            blocks.push(section_block(id, text));
        }
    }
    if acs_id.is_none() && !spec.acs.is_empty() {
        // Nowhere to put them in this type: render under a heading named
        // after the field, so they survive a read and validation reports it.
        blocks.push(render_acs("acs", "", &spec.acs));
    }
    if let Some(request) = original_request {
        blocks.push(original_request_block(request));
    }
    let mut body = blocks.join("\n\n");
    body.push('\n');
    body
}

/// Drops leading blank lines and trailing whitespace.
pub(crate) fn tidy(text: &str) -> &str {
    let text = text.trim_end();
    let mut rest = text;
    while let Some((line, after)) = rest.split_once('\n') {
        if line.trim().is_empty() {
            rest = after;
        } else {
            break;
        }
    }
    rest
}

fn section_block(heading: &str, text: &str) -> String {
    let text = tidy(text);
    if text.is_empty() {
        format!("## {heading}")
    } else {
        format!("## {heading}\n{text}")
    }
}

/// The ACs in render order: sorted by id (missing ids last), ungrouped
/// first, then each group in order of its lowest id.
pub fn ordered_acs(acs: &[Ac]) -> Vec<&Ac> {
    let mut sorted: Vec<&Ac> = acs.iter().collect();
    sorted.sort_by_key(|ac| ac.id.unwrap_or(u64::MAX));
    let mut groups: Vec<&str> = vec![""];
    for ac in &sorted {
        if !groups.contains(&ac.group.as_str()) {
            groups.push(&ac.group);
        }
    }
    groups
        .iter()
        .flat_map(|group| sorted.iter().copied().filter(move |ac| ac.group == *group))
        .collect()
}

fn render_acs(heading: &str, intro: &str, acs: &[Ac]) -> String {
    let intro = tidy(intro);
    let mut parts = vec![if intro.is_empty() {
        format!("## {heading}")
    } else {
        format!("## {heading}\n{intro}")
    }];
    let mut group: Option<&str> = None;
    for ac in ordered_acs(acs) {
        if group != Some(ac.group.as_str()) {
            group = Some(&ac.group);
            if !ac.group.is_empty() {
                parts.push(format!("### {}", ac.group.trim()));
            }
        }
        parts.push(render_ac(ac));
    }
    parts.join("\n\n")
}

fn render_ac(ac: &Ac) -> String {
    let mut text = format!("**{}.**", ac.label());
    if !ac.level.trim().is_empty() {
        text.push_str(&format!(" *({})*", ac.level.trim()));
    }
    for (word, value) in [("GIVEN", &ac.given), ("WHEN", &ac.when), ("THEN", &ac.then)] {
        let value = tidy(value);
        if !value.is_empty() {
            text.push_str(&format!("\n- {word} {}", indent(value)));
        }
    }
    let extra = tidy(&ac.extra);
    if !extra.is_empty() {
        text.push_str("\n\n  ");
        text.push_str(&indent(extra));
    }
    text
}

/// Indents every line after the first by two spaces; blank lines stay empty.
fn indent(text: &str) -> String {
    text.split('\n')
        .enumerate()
        .map(|(i, line)| {
            if line.trim().is_empty() || i == 0 {
                line.trim_end().to_string()
            } else {
                format!("  {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
