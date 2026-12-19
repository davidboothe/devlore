//! Layered config resolution (issue #8; ADRs 0018, 0019, 0021).
//!
//! The binary reads the files and the environment and hands them over as
//! values ([`Inputs`]); presets named by `extends` are fetched through a
//! [`PresetLoader`] the binary implements. This module parses every layer with
//! positions, checks it strictly against the key definitions in [`model`],
//! merges the layers, and returns the resolved tree (with the origin of every
//! value) together with the typed [`Config`].
//!
//! Layers, lowest priority first: built-in defaults, the preset chain, the
//! project file, the user file, the local file, `DEVLORE_CONFIG__*`
//! environment variables, then `--set` flags. Maps merge key by key, lists
//! replace whole and `null` removes a key.
//!
//! # Environment variables
//!
//! `DEVLORE_CONFIG__ROLES__REVIEWER__AGENT=codex` sets `roles.reviewer.agent`:
//! the name after the prefix is split on `__` and each segment is lowercased.
//! Segments that name a fixed key are used as written
//! (`DEVLORE_CONFIG__FORGE__DEFAULT_BRANCH` is `forge.default_branch`).
//! Segments that are keys of a free map (a role, an agent, a port, an auth
//! entry, ...) have every `_` turned into `-`, because variable names can't
//! hold `-` and ids like `spec-reviewer` use it:
//! `DEVLORE_CONFIG__ROLES__SPEC_REVIEWER__AGENT` sets
//! `roles.spec-reviewer.agent`, whatever the lower layers hold. A map key
//! that really contains `_` (or `/`, `.`) can't be set from the environment;
//! use `--set`, which takes keys exactly
//! (`--set roles.spec-reviewer.agent=claude`). Values of both are parsed as
//! YAML, so `true` is a boolean, `[a, b]` a list and an empty value `null`.
//! A plain word is a string. A value that isn't valid YAML is an error naming
//! the variable or flag: an unfinished `[a,`, or a value starting with a YAML
//! indicator such as `*` (an alias, so also globs like `*.md`), `&`, `!`,
//! `@`, `%` or `` ` ``. Quote it to set it as a string, for example
//! `--set 'branches.task_prefix="*"'` or `DEVLORE_CONFIG__X='"*.md"'`.

pub mod diagnostic;
pub mod diff;
pub mod json_schema;
pub mod migrate;
pub mod model;
pub mod render;
pub mod schema;
pub mod tree;
mod validate;

use std::sync::Arc;

pub use diagnostic::{ConfigError, Diagnostic};
pub use model::Config;
pub use tree::{Entry, Layer, Node, Origin, Source, SourceKind, Value};
pub use validate::collides_with_human;

use schema::{Describe, Field, Scope, Shape};

/// The built-in defaults: layer 1.
pub const DEFAULTS: &str = include_str!("defaults.yaml");

/// The prefix of environment variables that set config keys.
pub const ENV_PREFIX: &str = "DEVLORE_CONFIG__";

/// A config file the binary read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInput {
    /// How the file is shown in origins and errors, e.g. `.devlore/config.yaml`.
    pub path: String,
    /// The binary's handle for the file, passed back to the [`PresetLoader`]
    /// to resolve a relative `extends`; also identifies it for cycle checks.
    pub id: String,
    /// The file's contents.
    pub text: String,
}

/// Everything resolution reads, gathered by the binary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inputs {
    /// `.devlore/config.yaml`, when it exists.
    pub project: Option<FileInput>,
    /// `~/.config/devlore/config.yaml`, when it exists.
    pub user: Option<FileInput>,
    /// `.devlore/config.local.yaml`, when it exists.
    pub local: Option<FileInput>,
    /// `DEVLORE_CONFIG__*` variables as `(name, value)`, applied in this order.
    pub env: Vec<(String, String)>,
    /// `--set` arguments (`key=value`), applied in this order, after `env`.
    pub flags: Vec<String>,
}

/// Where a preset came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetOrigin {
    /// Bundled with devlore; `path` locates it in errors.
    Bundled { name: String, path: String },
    /// A local file, shown as `path`.
    File { path: String },
}

/// A preset fetched by a [`PresetLoader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetFile {
    /// The loader's handle for it: identifies it for cycle checks and is
    /// passed back when it extends something itself.
    pub id: String,
    /// Where it came from.
    pub origin: PresetOrigin,
    /// Its contents.
    pub text: String,
}

/// What an `extends` value names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetRef {
    /// A preset bundled with devlore, by name (`base`).
    Bundled(String),
    /// A file, relative to the file that extends it (`./presets/studio.yaml`).
    Path(String),
}

impl PresetRef {
    /// Classifies an `extends` value: a value with a `/` or ending in
    /// `.yaml` or `.yml` is a path, anything else a bundled preset's name.
    pub fn parse(reference: &str) -> Self {
        if reference.contains('/') || reference.ends_with(".yaml") || reference.ends_with(".yml") {
            Self::Path(reference.to_string())
        } else {
            Self::Bundled(reference.to_string())
        }
    }
}

/// Fetches presets named by `extends`. Implemented by the binary, which owns
/// all file access; which references are allowed is decided here, in core.
pub trait PresetLoader {
    /// Loads `reference`. For a [`PresetRef::Path`], `from` is the handle of
    /// the (non-bundled) file that names it.
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String>;
}

/// The resolved config.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The merged values with the origin of each, keys in schema order.
    pub tree: Node,
    /// The same values as the typed struct.
    pub config: Config,
}

/// The shape of a preset file: every key of [`Config`], plus `name`, which
/// names the preset and is never part of the resolved config. Every other
/// layer is checked against [`Config`]'s shape alone, so `name` anywhere but
/// a preset is an unknown key.
///
/// The JSON Schema is generated from this shape, because one schema serves
/// presets and project files alike; it therefore accepts `name` in any file,
/// and the resolver enforces that only presets may set it.
pub fn preset_shape() -> Shape {
    let Shape::Object(mut fields) = Config::shape() else {
        unreachable!("Config is an object");
    };
    fields.insert(
        0,
        Field {
            name: "name",
            doc: "The preset's name. Allowed only in preset files; never part of the resolved config.".into(),
            scope: Some(Scope::Shared),
            shape: Shape::Str,
        },
    );
    Shape::Object(fields)
}

/// Resolves config from every layer. Fails with every error found in the
/// layers, or with the first `extends` error.
pub fn resolve(inputs: &Inputs, presets: &dyn PresetLoader) -> Result<Resolved, ConfigError> {
    resolve_with_defaults(inputs, presets, DEFAULTS)
}

/// [`resolve`] with `defaults` as the built-in defaults in place of
/// [`DEFAULTS`]: an earlier release's, for `config diff --since`.
pub fn resolve_with_defaults(
    inputs: &Inputs,
    presets: &dyn PresetLoader,
    defaults: &str,
) -> Result<Resolved, ConfigError> {
    let shape = Config::shape();
    let preset_shape = preset_shape();
    let mut errors = Vec::new();

    let mut parse_layer = |source: Source| -> Option<Node> {
        let layer_shape = if source.layer == Layer::Preset {
            &preset_shape
        } else {
            &shape
        };
        match tree::parse(&Arc::new(source)) {
            Ok(node) => {
                validate::validate_layer(&node, layer_shape, &mut errors);
                Some(node)
            }
            Err(d) => {
                errors.push(d);
                None
            }
        }
    };
    let file_source = |layer, file: &FileInput| Source {
        layer,
        kind: SourceKind::File {
            path: file.path.clone(),
        },
        text: file.text.clone(),
    };

    let defaults = parse_layer(Source {
        layer: Layer::Default,
        kind: SourceKind::Builtin,
        text: defaults.to_string(),
    });
    let project = inputs
        .project
        .as_ref()
        .map(|f| (f, parse_layer(file_source(Layer::Project, f))));
    let user = inputs
        .user
        .as_ref()
        .and_then(|f| parse_layer(file_source(Layer::User, f)));
    let local = inputs
        .local
        .as_ref()
        .and_then(|f| parse_layer(file_source(Layer::Local, f)));

    // The preset chain, nearest first.
    let mut chain = Vec::new();
    if let Some((file, Some(node))) = &project {
        chain = load_chain(file, node, presets, &mut parse_layer)?;
    }
    if !errors.is_empty() {
        return Err(ConfigError {
            diagnostics: errors,
        });
    }

    let empty = || Node {
        value: Value::Map(Vec::new()),
        origin: Origin {
            source: Arc::new(Source {
                layer: Layer::Default,
                kind: SourceKind::Builtin,
                text: String::new(),
            }),
            line: 1,
            col: 1,
            width: 1,
        },
    };
    let mut merged = defaults.unwrap_or_else(empty);
    let file_layers = chain
        .into_iter()
        .rev()
        .chain(project.and_then(|(_, node)| node))
        .chain(user)
        .chain(local);
    for node in file_layers {
        let before = errors.len();
        validate::check_removals(&node, &merged, &shape, &mut errors);
        // A layer that broke the rules isn't merged, so the layers above it
        // are checked against the shared values it tried to remove.
        if errors.len() == before {
            merge_layer(&mut merged, without_name(node));
        }
    }

    let shape_ref = &shape;
    for (var, value) in &inputs.env {
        let source = Arc::new(Source {
            layer: Layer::Env,
            kind: SourceKind::Env { var: var.clone() },
            text: String::new(),
        });
        let Some(rest) = var.strip_prefix(ENV_PREFIX) else {
            continue;
        };
        let segments: Vec<String> = rest.split("__").map(str::to_lowercase).collect();
        if segments.iter().any(String::is_empty) {
            errors.push(Diagnostic::at(
                format!("can't read a config key from `{var}`"),
                &point(&source),
                "segments are separated by `__` and must not be empty",
            ));
            continue;
        }
        let keys = env_keys(&segments, shape_ref);
        apply_override(&mut merged, &source, &keys, value, shape_ref, &mut errors);
    }
    for arg in &inputs.flags {
        let source = Arc::new(Source {
            layer: Layer::Flag,
            kind: SourceKind::Flag { arg: arg.clone() },
            text: String::new(),
        });
        let Some((key, value)) = arg.split_once('=') else {
            errors.push(Diagnostic::at(
                format!("`--set` takes KEY=VALUE, got `{arg}`"),
                &point(&source),
                "e.g. --set roles.reviewer.agent=codex",
            ));
            continue;
        };
        let keys: Vec<String> = key.split('.').map(str::to_string).collect();
        if keys.iter().any(String::is_empty) {
            errors.push(Diagnostic::at(
                format!("can't read a config key from `{key}`"),
                &point(&source),
                "keys are separated by `.` and must not be empty",
            ));
            continue;
        }
        apply_override(&mut merged, &source, &keys, value, shape_ref, &mut errors);
    }
    if !errors.is_empty() {
        return Err(ConfigError {
            diagnostics: errors,
        });
    }

    let tree = in_schema_order(merged, &Config::shape());
    let config = serde_json::from_value(render::to_json(&tree)).map_err(|err| {
        Diagnostic::bare(format!(
            "internal error: the resolved config doesn't fit its type: {err}"
        ))
    })?;
    Ok(Resolved { tree, config })
}

/// A position-less origin in a variable or flag.
fn point(source: &Arc<Source>) -> Origin {
    Origin {
        source: Arc::clone(source),
        line: 1,
        col: 1,
        width: 1,
    }
}

/// Follows `extends` from the project file. Returns the presets nearest
/// first.
fn load_chain(
    project: &FileInput,
    project_node: &Node,
    loader: &dyn PresetLoader,
    parse_layer: &mut dyn FnMut(Source) -> Option<Node>,
) -> Result<Vec<Node>, ConfigError> {
    let mut seen = vec![project.id.clone()];
    let mut names = vec![project.path.clone()];
    let mut chain = Vec::new();
    let mut from = project.id.clone();
    let mut from_bundled = false;
    let mut next = extends_of(project_node);
    while let Some((reference, at)) = next {
        let preset_ref = PresetRef::parse(&reference);
        if from_bundled && matches!(preset_ref, PresetRef::Path(_)) {
            return Err(Diagnostic::at(
                format!("can't load preset `{reference}`: a bundled preset can only extend bundled presets"),
                &at,
                "named by `extends` here",
            )
            .into());
        }
        let preset = loader.load(&from, &preset_ref).map_err(|msg| {
            Diagnostic::at(
                format!("can't load preset `{reference}`: {msg}"),
                &at,
                "named by `extends` here",
            )
        })?;
        names.push(
            reference
                .strip_prefix("./")
                .unwrap_or(&reference)
                .to_string(),
        );
        if seen.contains(&preset.id) {
            return Err(Diagnostic::bare(format!("extends cycle: {}", names.join(" -> "))).into());
        }
        seen.push(preset.id.clone());
        let kind = match &preset.origin {
            PresetOrigin::Bundled { name, path } => SourceKind::BundledPreset {
                name: name.clone(),
                path: path.clone(),
            },
            PresetOrigin::File { path } => SourceKind::File { path: path.clone() },
        };
        let Some(node) = parse_layer(Source {
            layer: Layer::Preset,
            kind,
            text: preset.text.clone(),
        }) else {
            break;
        };
        next = extends_of(&node);
        from_bundled = matches!(preset.origin, PresetOrigin::Bundled { .. });
        from = preset.id;
        chain.push(node);
    }
    Ok(chain)
}

/// The `extends` value of a layer, with where it's written.
fn extends_of(node: &Node) -> Option<(String, Origin)> {
    match &node.get("extends")?.value {
        Value::Str(s) => Some((s.clone(), node.get("extends")?.origin.clone())),
        _ => None,
    }
}

/// Drops the file-only `name` key.
fn without_name(mut node: Node) -> Node {
    if let Value::Map(entries) = &mut node.value {
        entries.retain(|e| e.key != "name");
    }
    node
}

/// Merges `upper` over `merged` (both whole layers).
fn merge_layer(merged: &mut Node, upper: Node) {
    if matches!(upper.value, Value::Map(_))
        && let Some(node) = merge(Some(merged.clone()), upper)
    {
        *merged = node;
    }
}

/// Maps merge key by key, lists and scalars replace, `null` removes.
fn merge(lower: Option<Node>, upper: Node) -> Option<Node> {
    match (lower, upper.value) {
        (_, Value::Null) => None,
        (
            Some(Node {
                value: Value::Map(mut entries),
                ..
            }),
            Value::Map(upper_entries),
        ) => {
            for e in upper_entries {
                match entries.iter().position(|x| x.key == e.key) {
                    Some(i) => match merge(Some(entries[i].node.clone()), e.node) {
                        Some(node) => {
                            entries[i].node = node;
                            entries[i].key_origin = e.key_origin;
                        }
                        None => {
                            entries.remove(i);
                        }
                    },
                    None => {
                        if let Some(node) = merge(None, e.node) {
                            entries.push(Entry { node, ..e });
                        }
                    }
                }
            }
            Some(Node {
                value: Value::Map(entries),
                origin: upper.origin,
            })
        }
        (_, Value::Map(upper_entries)) => {
            let entries = upper_entries
                .into_iter()
                .filter_map(|e| merge(None, e.node.clone()).map(|node| Entry { node, ..e }))
                .collect();
            Some(Node {
                value: Value::Map(entries),
                origin: upper.origin,
            })
        }
        (_, value) => Some(Node {
            value,
            origin: upper.origin,
        }),
    }
}

/// Maps environment variable segments to keys (see the module docs).
fn env_keys(segments: &[String], shape: &Shape) -> Vec<String> {
    let mut keys = Vec::new();
    let mut shape = Some(shape);
    for seg in segments {
        let (key, next) = match shape {
            // A known key: as written (`default_branch`); an unknown one is
            // kept as written so the validator reports it.
            Some(Shape::Object(_)) => (
                seg.clone(),
                shape.and_then(|s| s.field(seg)).map(|f| &f.shape),
            ),
            // A free map key, such as a role id: `_` stands for `-`.
            Some(Shape::Map(inner)) => (seg.replace('_', "-"), Some(&**inner)),
            _ => (seg.clone(), None),
        };
        shape = next;
        keys.push(key);
    }
    keys
}

/// Applies one `key = value` override (an environment variable or a flag) as
/// a layer of its own.
fn apply_override(
    merged: &mut Node,
    source: &Arc<Source>,
    keys: &[String],
    value: &str,
    shape: &Shape,
    errors: &mut Vec<Diagnostic>,
) {
    let at = point(source);
    let value_source = Arc::new(Source {
        text: value.to_string(),
        ..(**source).clone()
    });
    let mut node = if value.trim().is_empty() {
        Node {
            value: Value::Null,
            origin: at.clone(),
        }
    } else {
        match tree::parse(&value_source) {
            Ok(node) => node,
            Err(d) => {
                errors.push(Diagnostic::at(
                    format!(
                        "can't read the value of `{}` as YAML: {}",
                        source.location(),
                        d.message.trim_start_matches("invalid YAML: ")
                    ),
                    &at,
                    "quote a string that isn't plain YAML, e.g. '\"*.md\"'",
                ));
                return;
            }
        }
    };
    retarget(&mut node, source);
    for key in keys.iter().rev() {
        node = Node {
            value: Value::Map(vec![Entry {
                key: key.clone(),
                key_origin: at.clone(),
                node,
            }]),
            origin: at.clone(),
        };
    }
    let before = errors.len();
    validate::validate_layer(&node, shape, errors);
    if errors.len() == before {
        validate::check_removals(&node, merged, shape, errors);
    }
    if errors.len() == before {
        merge_layer(merged, node);
    }
}

/// Points every origin in `node` at `source` (without the value's text).
fn retarget(node: &mut Node, source: &Arc<Source>) {
    node.origin = point(source);
    match &mut node.value {
        Value::List(items) => items.iter_mut().for_each(|n| retarget(n, source)),
        Value::Map(entries) => {
            for e in entries {
                e.key_origin = point(source);
                retarget(&mut e.node, source);
            }
        }
        _ => {}
    }
}

/// Orders object keys as the schema lists them; free maps keep merge order.
fn in_schema_order(mut node: Node, shape: &Shape) -> Node {
    match (&mut node.value, shape) {
        (Value::Map(entries), Shape::Object(fields)) => {
            let mut taken = std::mem::take(entries);
            for f in fields {
                if let Some(i) = taken.iter().position(|e| e.key == f.name) {
                    let mut e = taken.remove(i);
                    e.node = in_schema_order(e.node, &f.shape);
                    entries.push(e);
                }
            }
            entries.extend(taken);
        }
        (Value::Map(entries), Shape::Map(inner)) => {
            for e in entries.iter_mut() {
                e.node = in_schema_order(e.node.clone(), inner);
            }
        }
        (Value::List(items), Shape::List(inner)) => {
            for item in items.iter_mut() {
                *item = in_schema_order(item.clone(), inner);
            }
        }
        _ => {}
    }
    node
}
