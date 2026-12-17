//! A YAML value that remembers where every part of it came from.

use std::fmt;
use std::sync::Arc;

use saphyr::{LoadableYamlNode, MarkedYamlOwned, ScalarOwned, YamlDataOwned};

use super::diagnostic::Diagnostic;

/// A config layer, lowest priority first (ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// 1. Built into devlore.
    Default,
    /// 2. A preset in the `extends` chain.
    Preset,
    /// 3. `.devlore/config.yaml`.
    Project,
    /// 4. `~/.config/devlore/config.yaml`.
    User,
    /// 5. `.devlore/config.local.yaml`.
    Local,
    /// 6a. A `DEVLORE_CONFIG__*` environment variable.
    Env,
    /// 6b. A `--set key=value` flag.
    Flag,
}

impl Layer {
    /// The layer's name in origins and errors.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Preset => "preset",
            Self::Project => "project",
            Self::User => "user",
            Self::Local => "local",
            Self::Env => "env",
            Self::Flag => "flag",
        }
    }

    /// Whether shared keys may be set here (layers 1 to 3, ADR 0019).
    pub fn allows_shared(self) -> bool {
        self <= Self::Project
    }
}

/// Where a layer's text came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// devlore's built-in defaults.
    Builtin,
    /// A preset bundled with devlore, by name. `path` locates it in errors.
    BundledPreset { name: String, path: String },
    /// A file, shown as `path`, with its text for error snippets.
    File { path: String },
    /// An environment variable.
    Env { var: String },
    /// A `--set` flag; `arg` is its `key=value`.
    Flag { arg: String },
}

/// One input to resolution: a layer and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Which layer.
    pub layer: Layer,
    /// Where it came from.
    pub kind: SourceKind,
    /// The text, when there is one, for error snippets.
    pub text: String,
}

impl Source {
    /// Where errors in this source point, without line and column.
    pub fn location(&self) -> String {
        match &self.kind {
            SourceKind::Builtin => "built-in defaults".into(),
            SourceKind::BundledPreset { path, .. } | SourceKind::File { path } => path.clone(),
            SourceKind::Env { var } => var.clone(),
            SourceKind::Flag { arg } => format!("--set {arg}"),
        }
    }

    /// Whether positions in this source are lines and columns of a file.
    pub fn has_lines(&self) -> bool {
        matches!(
            self.kind,
            SourceKind::Builtin | SourceKind::BundledPreset { .. } | SourceKind::File { .. }
        )
    }
}

/// Where a value or key came from: a source and a position in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The layer and file, variable or flag.
    pub source: Arc<Source>,
    /// 1-based line; meaningful only when the source has lines.
    pub line: usize,
    /// 1-based column, in characters.
    pub col: usize,
    /// Width of the thing at this position, in characters (at least 1).
    pub width: usize,
}

impl Origin {
    /// The layer it came from.
    pub fn layer(&self) -> Layer {
        self.source.layer
    }
}

/// How `config show --origin` names an origin, as in issue #8's Visuals:
/// `project (.devlore/config.yaml:6)`, `preset base`, `env (VAR)`,
/// `flag (--set)`, `default`.
impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let layer = self.layer().name();
        match &self.source.kind {
            SourceKind::Builtin => write!(f, "{layer}"),
            SourceKind::BundledPreset { name, .. } => write!(f, "{layer} {name}"),
            SourceKind::File { path } => write!(f, "{layer} ({path}:{})", self.line),
            SourceKind::Env { var } => write!(f, "{layer} ({var})"),
            SourceKind::Flag { .. } => write!(f, "{layer} (--set)"),
        }
    }
}

/// A value with its origin.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// The value.
    pub value: Value,
    /// Where the value starts.
    pub origin: Origin,
}

/// A YAML value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null` or `~` or nothing: removes the key from lower layers.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A floating point number.
    Float(f64),
    /// A string.
    Str(String),
    /// A list.
    List(Vec<Node>),
    /// A map, in source order.
    Map(Vec<Entry>),
}

impl Value {
    /// How an error message describes this value's type.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "a boolean",
            Self::Int(_) => "an integer",
            Self::Float(_) => "a number",
            Self::Str(_) => "a string",
            Self::List(_) => "a list",
            Self::Map(_) => "a map",
        }
    }
}

/// A map entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The key.
    pub key: String,
    /// Where the key is.
    pub key_origin: Origin,
    /// The value.
    pub node: Node,
}

impl Node {
    /// The entry for `key`, when this is a map.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.value {
            Value::Map(entries) => entries.iter().find(|e| e.key == key).map(|e| &e.node),
            _ => None,
        }
    }
}

/// Parses `source.text` as one YAML document.
///
/// An empty document is an empty map. Every scalar, list and map is kept with
/// its line and column.
pub fn parse(source: &Arc<Source>) -> Result<Node, Diagnostic> {
    let docs = MarkedYamlOwned::load_from_str(&source.text).map_err(|err| {
        let m = err.marker();
        Diagnostic::at(
            format!("invalid YAML: {}", err.info()),
            &origin_at(source, m.line(), m.col(), 1),
            "",
        )
    })?;
    let mut docs = docs.into_iter();
    let Some(doc) = docs.next() else {
        return Ok(Node {
            value: Value::Null,
            origin: origin_at(source, 1, 0, 1),
        });
    };
    if let Some(extra) = docs.next() {
        let origin = span_origin(source, &extra);
        return Err(Diagnostic::at(
            "expected one YAML document, found more".into(),
            &origin,
            "a second document starts here",
        ));
    }
    convert(source, &doc)
}

fn origin_at(source: &Arc<Source>, line: usize, col0: usize, width: usize) -> Origin {
    Origin {
        source: Arc::clone(source),
        line: line.max(1),
        col: col0 + 1,
        width: width.max(1),
    }
}

fn span_origin(source: &Arc<Source>, node: &MarkedYamlOwned) -> Origin {
    let start = node.span.start;
    let end = node.span.end;
    let flow_close = matches!(
        node.data,
        YamlDataOwned::Sequence(_) | YamlDataOwned::Mapping(_)
    ) && matches!(source.text.chars().nth(end.index()), Some(']' | '}'));
    let width = if end.line() == start.line() && end.index() > start.index() {
        // A flow collection's span ends on its closing bracket.
        end.index() - start.index() + usize::from(flow_close)
    } else {
        // A block collection: underline to the end of its first line.
        source
            .text
            .lines()
            .nth(start.line().saturating_sub(1))
            .map(|l| l.chars().count().saturating_sub(start.col()))
            .unwrap_or(1)
    };
    origin_at(source, start.line(), start.col(), width)
}

fn convert(source: &Arc<Source>, node: &MarkedYamlOwned) -> Result<Node, Diagnostic> {
    let origin = span_origin(source, node);
    let value = match &node.data {
        YamlDataOwned::Value(scalar) => scalar_value(scalar),
        YamlDataOwned::Representation(text, _, _) => Value::Str(text.clone()),
        YamlDataOwned::Sequence(items) => Value::List(
            items
                .iter()
                .map(|item| convert(source, item))
                .collect::<Result<_, _>>()?,
        ),
        YamlDataOwned::Mapping(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (key, value) in map {
                let key_origin = span_origin(source, key);
                let key = match &key.data {
                    YamlDataOwned::Value(ScalarOwned::String(s)) => s.clone(),
                    _ => {
                        return Err(Diagnostic::at(
                            "config keys must be strings".into(),
                            &key_origin,
                            "not a string",
                        ));
                    }
                };
                entries.push(Entry {
                    key,
                    key_origin,
                    node: convert(source, value)?,
                });
            }
            Value::Map(entries)
        }
        YamlDataOwned::Tagged(_, inner) => return convert(source, inner),
        YamlDataOwned::Alias(_) => {
            return Err(Diagnostic::at(
                "YAML aliases are not supported in config".into(),
                &origin,
                "alias",
            ));
        }
        YamlDataOwned::BadValue => {
            return Err(Diagnostic::at(
                "invalid YAML value".into(),
                &origin,
                "can't read this value",
            ));
        }
    };
    Ok(Node { value, origin })
}

fn scalar_value(scalar: &ScalarOwned) -> Value {
    match scalar {
        ScalarOwned::Null => Value::Null,
        ScalarOwned::Boolean(b) => Value::Bool(*b),
        ScalarOwned::Integer(i) => Value::Int(*i),
        ScalarOwned::FloatingPoint(f) => Value::Float(f.into_inner()),
        ScalarOwned::String(s) => Value::Str(s.clone()),
    }
}
