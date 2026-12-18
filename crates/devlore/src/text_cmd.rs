//! `devlore skill show|load <name>` and `devlore role show <role>`: bundled
//! text, as stored or with project config and overrides applied.
//!
//! - `skill load` fills each `{{dotted.key}}` placeholder from the resolved
//!   config: a scalar as is, a list of scalars comma-separated, a map as
//!   compact JSON. A key the schema knows but the project hasn't set (a
//!   `base` project has no `commands`) reads as a visible note
//!   ([`unset_note`]); a key the schema doesn't know is an error, so a
//!   typo in a skill never reaches an agent.
//! - `role show` prints the universal role (`content/roles/<role>.md`),
//!   then the project's `.devlore/roles/<role>.md`, front matter stripped.
//!   `mode: append` (the default) adds the project's file under the
//!   universal text; `mode: replace` prints only the project's file
//!   (config.md, "Role overrides").

use std::path::Path;

use devlore_core::config::Config;
use devlore_core::config::render;
use devlore_core::config::schema::{Describe, Shape};
use devlore_core::config::tree::{Node, Value};

use crate::content::{self, ContentError, Source};
use crate::{Failure, Output};

/// Whether `name` can name a content file (no path separators, not `.`).
fn valid_name(name: &str) -> bool {
    content::skill_path(name).is_some()
}

fn read_text(source: &Source, rel: &str) -> Result<Option<String>, Failure> {
    match source.read(rel) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Failure::Message(format!("content file {rel} is not UTF-8"))),
        Err(ContentError::NotFound { .. }) => Ok(None),
        Err(err) => Err(Failure::Message(err.to_string())),
    }
}

/// The skill's `SKILL.md` as stored.
fn skill_text(source: &Source, name: &str) -> Result<String, Failure> {
    let no_skill = || Failure::Message(format!("no skill named '{name}'"));
    let path = content::skill_path(name).ok_or_else(no_skill)?;
    read_text(source, &path)?.ok_or_else(no_skill)
}

/// `devlore skill load <name>`: the skill with config values filled in.
pub fn skill_load(source: &Source, tree: &Node, name: &str) -> Result<Output, Failure> {
    let text = skill_text(source, name)?;
    fill(&text, tree)
        .map(Output::ok)
        .map_err(|e| Failure::Message(format!("skill '{name}': {e}")))
}

/// Replaces every `{{key}}` in `text` with the config value at `key`.
pub fn fill(text: &str, tree: &Node) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let close = after
            .find("}}")
            .ok_or_else(|| "a `{{` placeholder is never closed".to_string())?;
        let key = after[..close].trim();
        if !schema_knows(key) {
            return Err(format!(
                "`{{{{{key}}}}}`: `{key}` is not a config key devlore knows"
            ));
        }
        let value = render::lookup(tree, key).and_then(placeholder_value);
        out.push_str(&value.unwrap_or_else(|| unset_note(key)));
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// What an agent reads where a known key has no value: a note naming the
/// key, so the skill still loads on a project that hasn't set it.
pub fn unset_note(key: &str) -> String {
    format!("<{key} is not set: add it to .devlore/config.yaml>")
}

/// Whether `key` (`commands.verify`, `merge.rules[0].target`) names a
/// place the config schema has: an object's known field, any key of a
/// keyed collection, an index of a list.
pub fn schema_knows(key: &str) -> bool {
    let mut shape = Config::shape();
    for part in key.split('.') {
        let (name, indexes) = match part.split_once('[') {
            Some((name, rest)) => (name, rest.matches('[').count() + 1),
            None => (part, 0),
        };
        if name.is_empty() {
            return false;
        }
        let Some(next) = child(&shape, name) else {
            return false;
        };
        shape = next;
        for _ in 0..indexes {
            let Shape::List(item) = shape else {
                return false;
            };
            shape = *item;
        }
    }
    true
}

/// The shape under `name` in `shape`.
fn child(shape: &Shape, name: &str) -> Option<Shape> {
    match shape {
        Shape::Object(_) => shape.field(name).map(|f| f.shape.clone()),
        Shape::Map(value) => Some((**value).clone()),
        Shape::AnyOf(options) => options.iter().find_map(|s| child(s, name)),
        _ => None,
    }
}

/// How a config value reads in prose; `None` for null.
fn placeholder_value(node: &Node) -> Option<String> {
    match &node.value {
        Value::Null => None,
        Value::List(items) if items.iter().all(is_scalar) => Some(
            items
                .iter()
                .map(render::get_output)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        _ => Some(render::get_output(node)),
    }
}

fn is_scalar(node: &Node) -> bool {
    !matches!(node.value, Value::List(_) | Value::Map(_) | Value::Null)
}

/// How a project's role file combines with the universal role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Append,
    Replace,
}

/// Splits a role file into its mode and text. Front matter is an opening
/// `---` line, `key: value` lines, and a closing `---` line; only `mode`
/// is known.
pub fn front_matter(text: &str) -> Result<(Mode, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(after_open) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok((Mode::Append, text));
    };
    let mut mode = Mode::Append;
    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed == "---" {
            return Ok((mode, &after_open[offset..]));
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (key, value) = trimmed
            .split_once(':')
            .ok_or_else(|| format!("front matter line `{trimmed}` is not `key: value`"))?;
        let value = value.split('#').next().unwrap_or("").trim();
        match key.trim() {
            "mode" => {
                mode = match value {
                    "append" => Mode::Append,
                    "replace" => Mode::Replace,
                    other => {
                        return Err(format!(
                            "front matter `mode: {other}` is not one of: append, replace"
                        ));
                    }
                }
            }
            other => return Err(format!("unknown front matter key `{other}`")),
        }
    }
    Err("front matter has no closing `---`".into())
}

/// `devlore role show <role>`, for the project rooted at `root`.
pub fn role_show(source: &Source, root: &Path, role: &str) -> Result<Output, Failure> {
    let no_role = || Failure::Message(format!("no role named '{role}'"));
    if !valid_name(role) {
        return Err(no_role());
    }
    let universal = read_text(source, &format!("roles/{role}.md"))?;
    let shown = format!(".devlore/roles/{role}.md");
    let project =
        match std::fs::read_to_string(root.join(".devlore/roles").join(format!("{role}.md"))) {
            Ok(text) => Some(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(Failure::Message(format!("could not read {shown}: {err}"))),
        };
    let text = match (universal, project) {
        (None, None) => return Err(no_role()),
        (Some(universal), None) => universal,
        (universal, Some(project)) => {
            let (mode, own) =
                front_matter(&project).map_err(|e| Failure::Message(format!("{shown}: {e}")))?;
            let own = own.trim_start_matches(['\n', '\r']);
            match (mode, universal) {
                (Mode::Append, Some(universal)) => {
                    format!("{}\n\n{own}", universal.trim_end())
                }
                _ => own.to_string(),
            }
        }
    };
    let mut text = text;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(Output::ok(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_modes() {
        assert_eq!(front_matter("hi\n").unwrap(), (Mode::Append, "hi\n"));
        assert_eq!(
            front_matter("---\nmode: replace\n---\nhi\n").unwrap(),
            (Mode::Replace, "hi\n")
        );
        assert_eq!(
            front_matter("---\nmode: append   # default\n---\nhi").unwrap(),
            (Mode::Append, "hi")
        );
        assert!(front_matter("---\nmode: merge\n---\n").is_err());
        assert!(front_matter("---\ncolor: red\n---\n").is_err());
        assert!(front_matter("---\nmode: replace\n").is_err());
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn schema_keys() {
        for key in [
            "commands.verify",
            "spec.ac.levels",
            "merge.rules[0].target",
            "identities.agent.user",
        ] {
            assert!(schema_knows(key), "{key}");
        }
        for key in [
            "comands.verify",
            "spec.nope",
            "spec.ac.levels.x",
            "",
            "spec..ac",
        ] {
            assert!(!schema_knows(key), "{key}");
        }
    }
}
