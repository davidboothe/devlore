//! Strict checking of one layer against the key definitions: unknown keys,
//! wrong types and shared keys set where only personal keys may be.

use super::diagnostic::Diagnostic;
use super::schema::{Scope, Shape};
use super::tree::{Entry, Node, Value};

/// The hint under a shared key set at a personal layer (issue #8, Visuals).
pub const SHARED_HINT: &str = "shared keys are team policy: set them in .devlore/config.yaml";

/// Checks `root` (a whole layer) against `shape`, appending every error to
/// `out`. `root` must be a map or null.
pub fn validate_layer(root: &Node, shape: &Shape, out: &mut Vec<Diagnostic>) {
    match &root.value {
        Value::Null => {}
        Value::Map(_) => check(root, shape, "", Scope::Shared, out),
        other => out.push(Diagnostic::at(
            format!("a config file must be a map, found {}", other.type_name()),
            &root.origin,
            "expected `key: value` lines",
        )),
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
                if let Some(d) = shared_removal(entry, &key_path, &field.shape, field_scope) {
                    out.push(d);
                    continue;
                }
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
                let key_path = join(path, &entry.key);
                if let Some(d) = shared_removal(entry, &key_path, inner, scope) {
                    out.push(d);
                    continue;
                }
                check(&entry.node, inner, &key_path, scope, out);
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

/// A `null` at a personal layer that would remove a shared key below it:
/// `roles: ~` or `roles.designer: null` drops `roles.*.extension`.
fn shared_removal(
    entry: &Entry,
    key_path: &str,
    shape: &Shape,
    scope: Scope,
) -> Option<Diagnostic> {
    let layer = entry.node.origin.layer();
    if !matches!(entry.node.value, Value::Null) || layer.allows_shared() || scope == Scope::Shared {
        return None;
    }
    let below = shared_descendant(shape, scope)?;
    Some(Diagnostic::at(
        format!(
            "shared key `{key_path}.{below}` can't be removed in the {} layer",
            layer.name()
        ),
        &entry.key_origin,
        SHARED_HINT,
    ))
}

/// The path, relative to a value of `shape`, of the first shared key inside
/// it; `*` stands for any key of a free map.
fn shared_descendant(shape: &Shape, scope: Scope) -> Option<String> {
    match shape {
        Shape::Object(fields) => fields.iter().find_map(|f| {
            let s = f.scope.unwrap_or(scope);
            if s == Scope::Shared {
                Some(f.name.to_string())
            } else {
                shared_descendant(&f.shape, s).map(|rest| format!("{}.{rest}", f.name))
            }
        }),
        Shape::Map(inner) => shared_descendant(inner, scope).map(|rest| format!("*.{rest}")),
        Shape::List(inner) => shared_descendant(inner, scope).map(|rest| format!("[*].{rest}")),
        Shape::AnyOf(shapes) => shapes.iter().find_map(|s| shared_descendant(s, scope)),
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
