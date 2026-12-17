//! Strict checking of one layer against the key definitions: unknown keys,
//! wrong types and shared keys set where only personal keys may be.

use super::diagnostic::Diagnostic;
use super::schema::{Scope, Shape};
use super::tree::{Node, Value};

/// The hint under a shared key set at a personal layer (issue #8, Visuals).
pub const SHARED_HINT: &str = "shared keys are team policy: set them in .devlore/config.yaml";

/// Checks `root` (a whole layer) against `shape`, appending every error to
/// `out`. `root` must be a map or null.
pub fn validate_layer(root: &Node, shape: &Shape, out: &mut Vec<Diagnostic>) {
    match &root.value {
        Value::Null => {}
        Value::Map(_) => {
            check(root, shape, "", Scope::Shared, out);
            check_identity_names(root, out);
        }
        other => out.push(Diagnostic::at(
            format!("a config file must be a map, found {}", other.type_name()),
            &root.origin,
            "expected `key: value` lines",
        )),
    }
}

/// The name the human goes by (`DEVLORE_TOKEN_HUMAN`, the default keychain
/// entry `devlore-<owner>-human`, `devlore auth set human`).
const HUMAN: &str = "human";

/// Whether an identity called `name` would get the human's token sources:
/// its token variable, `DEVLORE_TOKEN_<NAME>` (uppercased, anything but
/// ASCII letters and digits as `_`), is `DEVLORE_TOKEN_HUMAN`. That covers
/// `human`, `Human` and `HUMAN`; `hu-man` (`HU_MAN`) is fine. Agents never
/// use the human's token (ADR 0006).
pub fn collides_with_human(name: &str) -> bool {
    name.len() == HUMAN.len()
        && name
            .chars()
            .zip(HUMAN.chars())
            .all(|(c, h)| c.is_ascii_alphanumeric() && c.to_ascii_lowercase() == h)
}

/// Rejects identities that would share the human's token sources.
fn check_identity_names(root: &Node, out: &mut Vec<Diagnostic>) {
    let Some(Node {
        value: Value::Map(entries),
        ..
    }) = root.get("identities")
    else {
        return;
    };
    for entry in entries {
        if matches!(entry.node.value, Value::Null) || !collides_with_human(&entry.key) {
            continue;
        }
        out.push(Diagnostic::at(
            format!(
                "`identities.{}`: the name is reserved for the human (the personal `{HUMAN}` key)",
                entry.key
            ),
            &entry.key_origin,
            "an identity can't share the human's token sources (DEVLORE_TOKEN_HUMAN); rename it",
        ));
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn check(node: &Node, shape: &Shape, path: &str, scope: Scope, out: &mut Vec<Diagnostic>) {
    // Null removes a key from lower layers; it's allowed for any key.
    if matches!(node.value, Value::Null) && !path.is_empty() {
        return;
    }
    let layer = node.origin.layer();
    match (shape, &node.value) {
        (Shape::Object(fields), Value::Map(entries)) => {
            for entry in entries {
                let key_path = join(path, &entry.key);
                let Some(field) = fields.iter().find(|f| f.name == entry.key) else {
                    let label = did_you_mean(&entry.key, fields.iter().map(|f| f.name))
                        .map(|s| format!("did you mean `{s}`?"))
                        .unwrap_or_else(|| "not a key devlore knows".into());
                    out.push(Diagnostic::at(
                        format!("unknown key `{key_path}`"),
                        &entry.key_origin,
                        &label,
                    ));
                    continue;
                };
                let field_scope = field.scope.unwrap_or(scope);
                if field_scope == Scope::Shared && !layer.allows_shared() {
                    out.push(Diagnostic::at(
                        format!(
                            "shared key `{}` can't be set in the {} layer",
                            shared_path(&key_path, &entry.node),
                            layer.name()
                        ),
                        &entry.key_origin,
                        SHARED_HINT,
                    ));
                    continue;
                }
                check(&entry.node, &field.shape, &key_path, field_scope, out);
            }
        }
        (Shape::Map(inner), Value::Map(entries)) => {
            for entry in entries {
                check(&entry.node, inner, &join(path, &entry.key), scope, out);
            }
        }
        (Shape::List(inner), Value::List(items)) => {
            for (i, item) in items.iter().enumerate() {
                if matches!(item.value, Value::Null) {
                    out.push(wrong_type(&format!("{path}[{i}]"), inner, item));
                } else {
                    check(item, inner, &format!("{path}[{i}]"), scope, out);
                }
            }
        }
        (Shape::IntConst(want), Value::Int(got)) => {
            if got != want {
                out.push(Diagnostic::at(
                    format!("invalid value for `{path}`: expected `{want}`, found `{got}`"),
                    &node.origin,
                    &format!("expected `{want}`"),
                ));
            }
        }
        (Shape::Str, Value::Str(_))
        | (Shape::Int, Value::Int(_))
        | (Shape::Bool, Value::Bool(_)) => {}
        (Shape::Enum(values), Value::Str(s)) => {
            if !values.contains(&s.as_str()) {
                let label = did_you_mean(s, values.iter().copied())
                    .map(|v| format!("did you mean `{v}`?"))
                    .unwrap_or_else(|| format!("expected {}", shape.describe()));
                out.push(Diagnostic::at(
                    format!(
                        "invalid value for `{path}`: expected {}, found `{s}`",
                        shape.describe()
                    ),
                    &node.origin,
                    &label,
                ));
            }
        }
        (Shape::AnyOf(shapes), _) => {
            let fits = shapes.iter().any(|s| {
                let mut errs = Vec::new();
                check(node, s, path, scope, &mut errs);
                errs.is_empty()
            });
            if !fits {
                out.push(wrong_type(path, shape, node));
            }
        }
        _ => out.push(wrong_type(path, shape, node)),
    }
}

/// Checks the `null`s in `upper`, a layer that may not set shared keys,
/// against `lower`, the merged layers below it: a `null` that would remove a
/// value set by a shared key (`roles.designer: null` over a project's
/// `roles.designer.extension`) is an error. Removing personal values is fine.
pub fn check_removals(upper: &Node, lower: &Node, shape: &Shape, out: &mut Vec<Diagnostic>) {
    if upper.origin.layer().allows_shared() {
        return;
    }
    removals(upper, Some(lower), shape, Scope::Shared, "", out);
}

fn removals(
    upper: &Node,
    lower: Option<&Node>,
    shape: &Shape,
    scope: Scope,
    path: &str,
    out: &mut Vec<Diagnostic>,
) {
    let Value::Map(entries) = &upper.value else {
        return;
    };
    for entry in entries {
        let (child_shape, child_scope) = match shape {
            Shape::Object(_) => match shape.field(&entry.key) {
                Some(f) => (&f.shape, f.scope.unwrap_or(scope)),
                None => continue,
            },
            Shape::Map(inner) => (&**inner, scope),
            _ => continue,
        };
        let key_path = join(path, &entry.key);
        let below = lower.and_then(|l| l.get(&entry.key));
        if matches!(entry.node.value, Value::Null) {
            let shared = below.and_then(|b| {
                if child_scope == Scope::Shared {
                    Some(key_path.clone())
                } else {
                    shared_value(b, child_shape, child_scope, &key_path)
                }
            });
            if let Some(shared) = shared {
                out.push(Diagnostic::at(
                    format!(
                        "shared key `{shared}` can't be removed in the {} layer",
                        entry.node.origin.layer().name()
                    ),
                    &entry.key_origin,
                    SHARED_HINT,
                ));
            }
        } else {
            removals(&entry.node, below, child_shape, child_scope, &key_path, out);
        }
    }
}

/// The path of the first value in `node` that a shared key set.
fn shared_value(node: &Node, shape: &Shape, scope: Scope, path: &str) -> Option<String> {
    match (&node.value, shape) {
        (Value::Map(entries), Shape::Object(_)) => entries.iter().find_map(|e| {
            let f = shape.field(&e.key)?;
            let s = f.scope.unwrap_or(scope);
            let p = join(path, &e.key);
            if s == Scope::Shared {
                Some(p)
            } else {
                shared_value(&e.node, &f.shape, s, &p)
            }
        }),
        (Value::Map(entries), Shape::Map(inner)) => entries
            .iter()
            .find_map(|e| shared_value(&e.node, inner, scope, &join(path, &e.key))),
        (Value::List(items), Shape::List(inner)) => items
            .iter()
            .enumerate()
            .find_map(|(i, n)| shared_value(n, inner, scope, &format!("{path}[{i}]"))),
        _ => None,
    }
}

fn wrong_type(path: &str, shape: &Shape, node: &Node) -> Diagnostic {
    let expected = shape.describe();
    Diagnostic::at(
        format!(
            "wrong type for `{path}`: expected {expected}, found {}",
            node.value.type_name()
        ),
        &node.origin,
        &format!("expected {expected}"),
    )
}

/// The key a shared-key error names: the outermost shared key, followed down
/// while its value is a map with exactly one key, so that
/// `merge: { rules: [...] }` reports `merge.rules`.
fn shared_path(path: &str, node: &Node) -> String {
    let mut path = path.to_string();
    let mut node = node;
    while let Value::Map(entries) = &node.value {
        let [only] = entries.as_slice() else { break };
        path = join(&path, &only.key);
        node = &only.node;
    }
    path
}

/// The first candidate exactly one edit (insertion, deletion or substitution)
/// away from `word`.
pub fn did_you_mean<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut candidates = candidates;
    candidates.find(|c| edit_distance(word, c) == 1)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_edit_away() {
        let keys = ["repo", "url", "kind"];
        assert_eq!(did_you_mean("repos", keys.into_iter()), Some("repo"));
        assert_eq!(did_you_mean("rpo", keys.into_iter()), Some("repo"));
        assert_eq!(did_you_mean("kinf", keys.into_iter()), Some("kind"));
        assert_eq!(did_you_mean("repository", keys.into_iter()), None);
        assert_eq!(did_you_mean("repo", keys.into_iter()), None);
    }
}
