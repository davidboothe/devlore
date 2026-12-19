//! Printing the resolved config: `config show`, `config show --resolved`,
//! `--origin` and `config get`.

use saphyr::{LoadableYamlNode, MarkedYamlOwned, ScalarOwned, YamlDataOwned};

use super::tree::{Node, Origin, Value};

/// The value as JSON, for the typed struct.
pub fn to_json(node: &Node) -> serde_json::Value {
    match &node.value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => (*b).into(),
        Value::Int(i) => (*i).into(),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Str(s) => s.clone().into(),
        Value::List(items) => items.iter().map(to_json).collect(),
        Value::Map(entries) => entries
            .iter()
            .map(|e| (e.key.clone(), to_json(&e.node)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
    }
}

/// Compact JSON that keeps map keys in order, e.g. `["unit","route"]`.
pub fn compact_json(node: &Node) -> String {
    match &node.value {
        Value::List(items) => {
            let items: Vec<String> = items.iter().map(compact_json).collect();
            format!("[{}]", items.join(","))
        }
        Value::Map(entries) => {
            let entries: Vec<String> = entries
                .iter()
                .map(|e| format!("{}:{}", json_str(&e.key), compact_json(&e.node)))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        _ => to_json(node).to_string(),
    }
}

fn json_str(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

/// Finds `key` (`merge.method`, `merge.rules[0].target`) in the tree.
pub fn lookup<'a>(tree: &'a Node, key: &str) -> Option<&'a Node> {
    if key.is_empty() {
        return None;
    }
    let mut node = tree;
    for part in key.split('.') {
        let (name, indexes) = match part.find('[') {
            Some(i) => (&part[..i], &part[i..]),
            None => (part, ""),
        };
        if !name.is_empty() {
            node = node.get(name)?;
        } else if indexes.is_empty() {
            return None;
        }
        let mut rest = indexes;
        while !rest.is_empty() {
            let close = rest.find(']')?;
            let index: usize = rest.strip_prefix('[')?[..close - 1].parse().ok()?;
            node = match &node.value {
                Value::List(items) => items.get(index)?,
                _ => return None,
            };
            rest = &rest[close + 1..];
        }
    }
    Some(node)
}

/// What `config get` prints: a scalar raw, a map or list as compact JSON.
pub fn get_output(node: &Node) -> String {
    match &node.value {
        Value::Str(s) => s.clone(),
        Value::List(_) | Value::Map(_) => compact_json(node),
        _ => to_json(node).to_string(),
    }
}

/// A scalar as YAML: plain when it reads back as the same string, otherwise
/// double-quoted.
pub fn yaml_scalar(node: &Node) -> String {
    match &node.value {
        Value::Str(s) => yaml_str(s),
        _ => to_json(node).to_string(),
    }
}

fn yaml_str(s: &str) -> String {
    let plain = !s.is_empty()
        && s.trim() == s
        && !s.contains(['\n', '#', '"', '\''])
        && reads_back(
            &format!("k: {s}"),
            |v| matches!(v, YamlDataOwned::Value(ScalarOwned::String(t)) if t == s),
        );
    if plain { s.to_string() } else { json_str(s) }
}

fn is_scalar(node: &Node) -> bool {
    !matches!(node.value, Value::List(_) | Value::Map(_))
}

/// A scalar inside a flow list: plain only when `[s]` reads back as a list
/// holding exactly the string `s`; otherwise double-quoted. That quotes
/// `unit,route`, `a]b`, `x: y`, `true`, `1` and `~`, and leaves `wiki:Scope`
/// plain.
fn flow_scalar(node: &Node) -> String {
    let Value::Str(s) = &node.value else {
        return yaml_scalar(node);
    };
    let plain = yaml_str(s) == *s
        && reads_back(&format!("k: [{s}]"), |v| match v {
            YamlDataOwned::Sequence(items) => matches!(
                items.as_slice(),
                [item] if matches!(&item.data, YamlDataOwned::Value(ScalarOwned::String(t)) if t == s)
            ),
            _ => false,
        });
    if plain { s.clone() } else { json_str(s) }
}

/// Whether `text` (a one-key map) parses and its value passes `check`.
fn reads_back(text: &str, check: impl Fn(&YamlDataOwned<MarkedYamlOwned>) -> bool) -> bool {
    MarkedYamlOwned::load_from_str(text)
        .ok()
        .and_then(|docs| docs.into_iter().next())
        .and_then(|doc| match doc.data {
            YamlDataOwned::Mapping(map) => map.into_iter().next().map(|(_, v)| v.data),
            _ => None,
        })
        .is_some_and(|v| check(&v))
}

/// A list of scalars in flow style: `[unit, route]`.
fn flow_list(items: &[Node]) -> String {
    let items: Vec<String> = items.iter().map(flow_scalar).collect();
    format!("[{}]", items.join(", "))
}

/// Lines with an optional origin, aligned into a `# origin` column.
struct Lines {
    lines: Vec<(String, Option<Origin>)>,
}

impl Lines {
    fn push(&mut self, text: String, origin: Option<&Origin>) {
        self.lines.push((text, origin.cloned()));
    }

    fn finish(self, with_origin: bool) -> String {
        let width = self
            .lines
            .iter()
            .filter(|(_, o)| o.is_some())
            .map(|(t, _)| t.chars().count())
            .max()
            .unwrap_or(0);
        let mut out = String::new();
        for (text, origin) in self.lines {
            match origin {
                Some(origin) if with_origin => {
                    let pad = width - text.chars().count() + 2;
                    out.push_str(&format!("{text}{}# {origin}\n", " ".repeat(pad)));
                }
                _ => {
                    out.push_str(&text);
                    out.push('\n');
                }
            }
        }
        out
    }
}

/// `config show --resolved`: one line per leaf, `key: value`, with
/// `# origin` when `with_origin`. Lists of scalars print whole, since a list
/// always comes from one layer; lists of maps print each item by index.
pub fn flat(tree: &Node, with_origin: bool) -> String {
    let mut lines = Lines { lines: Vec::new() };
    if let Value::Map(entries) = &tree.value {
        for e in entries {
            flat_node(&e.key, &e.node, &e.key_origin, &mut lines);
        }
    }
    lines.finish(with_origin)
}

fn flat_node(path: &str, node: &Node, key_origin: &Origin, lines: &mut Lines) {
    match &node.value {
        Value::Map(entries) if entries.is_empty() => {
            lines.push(format!("{path}: {{}}"), Some(key_origin));
        }
        Value::Map(entries) => {
            for e in entries {
                flat_node(&format!("{path}.{}", e.key), &e.node, &e.key_origin, lines);
            }
        }
        Value::List(items) if items.iter().all(is_scalar) => {
            lines.push(format!("{path}: {}", flow_list(items)), Some(key_origin));
        }
        Value::List(items) => {
            for (i, item) in items.iter().enumerate() {
                flat_node(&format!("{path}[{i}]"), item, &item.origin, lines);
            }
        }
        _ => lines.push(format!("{path}: {}", yaml_scalar(node)), Some(&node.origin)),
    }
}

/// `config show`: the resolved config as YAML, with `# origin` comments when
/// `with_origin`.
pub fn yaml(tree: &Node, with_origin: bool) -> String {
    let mut lines = Lines { lines: Vec::new() };
    if let Value::Map(entries) = &tree.value {
        yaml_map(entries, 0, &mut lines);
    }
    lines.finish(with_origin)
}

fn yaml_map(entries: &[super::tree::Entry], indent: usize, lines: &mut Lines) {
    let pad = " ".repeat(indent);
    for e in entries {
        let key = yaml_str(&e.key);
        match &e.node.value {
            Value::Map(children) if !children.is_empty() => {
                lines.push(format!("{pad}{key}:"), None);
                yaml_map(children, indent + 2, lines);
            }
            Value::Map(_) => lines.push(format!("{pad}{key}: {{}}"), Some(&e.key_origin)),
            Value::List(items) if items.iter().all(is_scalar) => {
                lines.push(
                    format!("{pad}{key}: {}", flow_list(items)),
                    Some(&e.key_origin),
                );
            }
            Value::List(items) => {
                lines.push(format!("{pad}{key}:"), None);
                yaml_list(items, indent + 2, lines);
            }
            _ => lines.push(
                format!("{pad}{key}: {}", yaml_scalar(&e.node)),
                Some(&e.node.origin),
            ),
        }
    }
}

fn yaml_list(items: &[Node], indent: usize, lines: &mut Lines) {
    let pad = " ".repeat(indent);
    for item in items {
        match &item.value {
            Value::Map(children) if !children.is_empty() => {
                let start = lines.lines.len();
                yaml_map(children, indent + 2, lines);
                let first = &mut lines.lines[start].0;
                *first = format!("{pad}- {}", &first[indent + 2..]);
            }
            Value::Map(_) => lines.push(format!("{pad}- {{}}"), Some(&item.origin)),
            Value::List(inner) if inner.iter().all(is_scalar) => {
                lines.push(format!("{pad}- {}", flow_list(inner)), Some(&item.origin));
            }
            Value::List(inner) => {
                lines.push(format!("{pad}-"), None);
                yaml_list(inner, indent + 2, lines);
            }
            _ => lines.push(format!("{pad}- {}", yaml_scalar(item)), Some(&item.origin)),
        }
    }
}

/// A value on one line, in YAML flow style: scalars as [`yaml_scalar`]
/// (inside a collection as in a flow list), lists as `[a, b]` and maps as
/// `{ id: risks, heading: Risks, required: false }`.
pub fn flow(node: &Node) -> String {
    flow_in(node, false)
}

fn flow_in(node: &Node, nested: bool) -> String {
    match &node.value {
        Value::List(items) => {
            let items: Vec<String> = items.iter().map(|i| flow_in(i, true)).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Map(entries) if entries.is_empty() => "{}".into(),
        Value::Map(entries) => {
            let entries: Vec<String> = entries
                .iter()
                .map(|e| format!("{}: {}", yaml_str(&e.key), flow_in(&e.node, true)))
                .collect();
            format!("{{ {} }}", entries.join(", "))
        }
        _ if nested => flow_scalar(node),
        _ => yaml_scalar(node),
    }
}
