//! `devlore config diff --since <version>` (issue #15; config.md, "Presets"):
//! what changed in the resolved config between an earlier release's bundled
//! defaults and presets and this binary's.
//!
//! The binary resolves the project's preset chain twice, once with the
//! earlier release's snapshot ([`baseline_inputs`] keeps only `extends`
//! from the project file, so neither side holds the project's own values),
//! and hands both trees here. [`diff`] lists every changed value with the
//! layer it now comes from; [`render`] prints them and says whether the
//! project, user or local file sets any of the changed keys (then the
//! change doesn't reach the project).

use std::sync::Arc;

use super::render::{flow, yaml_scalar};
use super::tree::{self, Layer, Node, Source, SourceKind, Value};
use super::{FileInput, Inputs};

/// One changed value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The dotted key, e.g. `spec.types.feature.sections`.
    pub key: String,
    /// What changed: `2 → 3`, `+ { id: risks, … }`, `- unit`,
    /// `(unset) → x`, `x → (unset)`.
    pub what: String,
    /// Where the value comes from now (or came from, when it is gone):
    /// `preset webapp`, `built-in default`.
    pub source: String,
}

/// The project file as a baseline: only its `extends`, so resolving it
/// gives the bundled defaults and the preset chain, and nothing the project
/// sets itself. `None` when there is no project file.
pub fn baseline_inputs(project: Option<&FileInput>) -> Inputs {
    let project = project.map(|file| {
        let source = Arc::new(Source {
            layer: Layer::Project,
            kind: SourceKind::File {
                path: file.path.clone(),
            },
            text: file.text.clone(),
        });
        let extends =
            tree::parse(&source)
                .ok()
                .and_then(|n| match n.get("extends").map(|e| &e.value) {
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => None,
                });
        FileInput {
            path: file.path.clone(),
            id: file.id.clone(),
            text: match extends {
                Some(e) => format!("extends: {}\n", serde_json::Value::from(e)),
                None => String::new(),
            },
        }
    });
    Inputs {
        project,
        ..Inputs::default()
    }
}

/// Names where a value came from, for the diff's last column.
fn source_name(node: &Node) -> String {
    match &node.origin.source.kind {
        SourceKind::Builtin => "built-in default".into(),
        SourceKind::BundledPreset { name, .. } => format!("preset {name}"),
        SourceKind::File { path } => format!("preset file {path}"),
        SourceKind::Env { var } => format!("env {var}"),
        SourceKind::Flag { arg } => format!("--set {arg}"),
    }
}

/// Every value that differs between `old` and `new` (whole resolved
/// trees), in `new`'s key order, then keys only `old` has. Maps are
/// compared key by key; a list is one value, shown as the items it gained
/// (`+`) and lost (`-`).
///
/// Changes are grouped by where they come from, presets first, then the
/// built-in defaults (as config.md's example lists them), each group in
/// key order.
pub fn diff(old: &Node, new: &Node) -> Vec<Change> {
    let mut out = Vec::new();
    diff_at("", Some(old), Some(new), &mut out);
    let rank = |c: &Change| {
        if c.source.starts_with("preset") {
            0
        } else if c.source == "built-in default" {
            1
        } else {
            2
        }
    };
    out.sort_by_key(rank);
    out
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn diff_at(path: &str, old: Option<&Node>, new: Option<&Node>, out: &mut Vec<Change>) {
    match (old.map(|n| &n.value), new.map(|n| &n.value)) {
        (Some(Value::Map(a)), Some(Value::Map(b))) => {
            for e in b {
                let before = a.iter().find(|x| x.key == e.key).map(|x| &x.node);
                diff_at(&join(path, &e.key), before, Some(&e.node), out);
            }
            for e in a.iter().filter(|x| !b.iter().any(|y| y.key == x.key)) {
                diff_at(&join(path, &e.key), Some(&e.node), None, out);
            }
        }
        (None, Some(Value::Map(b))) => {
            for e in b {
                diff_at(&join(path, &e.key), None, Some(&e.node), out);
            }
        }
        (Some(Value::Map(a)), None) => {
            for e in a {
                diff_at(&join(path, &e.key), Some(&e.node), None, out);
            }
        }
        (None, None) => {}
        _ => leaf(path, old, new, out),
    }
}

fn leaf(path: &str, old: Option<&Node>, new: Option<&Node>, out: &mut Vec<Change>) {
    let source = new.or(old).map(source_name).unwrap_or_default();
    let push = |out: &mut Vec<Change>, what: String| {
        out.push(Change {
            key: path.to_string(),
            what,
            source: source.clone(),
        })
    };
    let items = |n: Option<&Node>| -> Option<Vec<String>> {
        match n.map(|n| &n.value) {
            Some(Value::List(items)) => Some(items.iter().map(flow).collect()),
            _ => None,
        }
    };
    match (items(old), items(new)) {
        (Some(a), Some(b)) => {
            if a == b {
                return;
            }
            let mut any = false;
            for item in a.iter().filter(|i| !b.contains(i)) {
                any = true;
                push(out, format!("- {item}"));
            }
            for item in b.iter().filter(|i| !a.contains(i)) {
                any = true;
                push(out, format!("+ {item}"));
            }
            if !any {
                push(
                    out,
                    format!("{} → {}", flow(old.unwrap()), flow(new.unwrap())),
                );
            }
        }
        (None, Some(b)) if old.is_none() => {
            for item in b {
                push(out, format!("+ {item}"));
            }
        }
        (Some(a), None) if new.is_none() => {
            for item in a {
                push(out, format!("- {item}"));
            }
        }
        _ => {
            let show = |n: Option<&Node>| match n {
                None => "(unset)".to_string(),
                Some(n) if matches!(n.value, Value::List(_) | Value::Map(_)) => flow(n),
                Some(n) => yaml_scalar(n),
            };
            let (a, b) = (show(old), show(new));
            if a != b {
                push(out, format!("{a} → {b}"));
            }
        }
    }
}

/// A layer file that sets one of the changed keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overridden {
    pub key: String,
    /// `project (.devlore/config.yaml:12)`, as `config show --origin` says.
    pub at: String,
}

/// Which of `changes`' keys `layer` (a parsed project, user or local file)
/// sets: the key itself, or a parent set to something other than a map
/// (`null` removes the whole branch).
pub fn overridden(changes: &[Change], layer: &Node) -> Vec<Overridden> {
    let mut out: Vec<Overridden> = Vec::new();
    for c in changes {
        let parts: Vec<&str> = c.key.split('.').collect();
        let mut node = layer;
        let mut hit = None;
        for (i, part) in parts.iter().enumerate() {
            let Some(child) = node.get(part) else {
                break;
            };
            if i + 1 == parts.len() || !matches!(child.value, Value::Map(_)) {
                hit = Some(child);
                break;
            }
            node = child;
        }
        if let Some(n) = hit
            && !out.iter().any(|o| o.key == c.key)
        {
            out.push(Overridden {
                key: c.key.clone(),
                at: n.origin.to_string(),
            });
        }
    }
    out
}

/// What `config diff --since <version>` prints: one aligned line per change
/// (key, what changed, `(source)`), then whether the project's own files
/// set any of the changed keys.
pub fn render(since: &str, changes: &[Change], overridden: &[Overridden]) -> String {
    if changes.is_empty() {
        return format!(
            "No changes to devlore's built-in defaults or presets since {since} for this project.\n"
        );
    }
    let kw = changes
        .iter()
        .map(|c| c.key.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    let ww = changes
        .iter()
        .map(|c| c.what.chars().count())
        .max()
        .unwrap_or(0)
        + 3;
    let pad = |s: &str, w: usize| format!("{s}{}", " ".repeat(w.saturating_sub(s.chars().count())));
    let mut out = String::new();
    for c in changes {
        out.push_str(&format!(
            "{}{}({})\n",
            pad(&c.key, kw),
            pad(&c.what, ww),
            c.source
        ));
    }
    if overridden.is_empty() {
        out.push_str("No changes from your project, user or local files.\n");
    } else {
        for o in overridden {
            out.push_str(&format!(
                "{} is set by {}: that value wins, so the change above doesn't reach you.\n",
                o.key, o.at
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str, layer: Layer, kind: SourceKind) -> Node {
        tree::parse(&Arc::new(Source {
            layer,
            kind,
            text: text.into(),
        }))
        .unwrap()
    }

    fn preset(text: &str) -> Node {
        parse(
            text,
            Layer::Preset,
            SourceKind::BundledPreset {
                name: "webapp".into(),
                path: "content/presets/webapp.yaml".into(),
            },
        )
    }

    #[test]
    fn scalars_lists_and_keys_that_come_and_go() {
        let old = preset("a: { n: 2, l: [x, y], gone: 1 }\n");
        let new = preset("a: { n: 3, l: [y, z], new: { k: v } }\n");
        let changes = diff(&old, &new);
        let lines: Vec<String> = changes
            .iter()
            .map(|c| format!("{} {} ({})", c.key, c.what, c.source))
            .collect();
        assert_eq!(
            lines,
            [
                "a.n 2 → 3 (preset webapp)",
                "a.l - x (preset webapp)",
                "a.l + z (preset webapp)",
                "a.new.k (unset) → v (preset webapp)",
                "a.gone 1 → (unset) (preset webapp)",
            ]
        );
        assert!(diff(&old, &old).is_empty());
    }

    #[test]
    fn a_key_the_project_sets_is_named() {
        let changes = vec![Change {
            key: "workflow.review.fix_check_limit".into(),
            what: "2 → 3".into(),
            source: "built-in default".into(),
        }];
        let project = parse(
            "# c\nworkflow:\n  review:\n    fix_check_limit: 5\n",
            Layer::Project,
            SourceKind::File {
                path: ".devlore/config.yaml".into(),
            },
        );
        let o = overridden(&changes, &project);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].at, "project (.devlore/config.yaml:4)");
        let other = parse(
            "workflow: { qa: false }\n",
            Layer::Project,
            SourceKind::File { path: "p".into() },
        );
        assert!(overridden(&changes, &other).is_empty());
        let text = render("0.5.0", &changes, &o);
        assert!(text.contains("is set by project"), "{text}");
    }
}
