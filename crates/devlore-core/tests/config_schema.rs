//! `unit` tests for issue #8's JSON Schema (AC14): every bundled preset and
//! every file under `tests/fixtures/config/valid/` passes it, and every file
//! under `tests/fixtures/config/invalid/` fails it. The resolver's own strict
//! checks agree on every fixture, since both come from the same definitions.

use std::fs;
use std::path::{Path, PathBuf};

use devlore_core::config::json_schema::json_schema;
use devlore_core::config::{FileInput, Inputs, PresetFile, PresetLoader, PresetRef, resolve};
use saphyr::{LoadableYamlNode, ScalarOwned, YamlOwned};
use serde_json::Value;

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    files
}

/// YAML to JSON, independently of devlore's own tree.
fn to_json(yaml: &YamlOwned) -> Value {
    match yaml {
        YamlOwned::Value(ScalarOwned::Null) => Value::Null,
        YamlOwned::Value(ScalarOwned::Boolean(b)) => (*b).into(),
        YamlOwned::Value(ScalarOwned::Integer(i)) => (*i).into(),
        YamlOwned::Value(ScalarOwned::FloatingPoint(f)) => f.into_inner().into(),
        YamlOwned::Value(ScalarOwned::String(s)) => s.clone().into(),
        YamlOwned::Sequence(items) => items.iter().map(to_json).collect(),
        YamlOwned::Mapping(map) => map
            .iter()
            .map(|(k, v)| {
                let key = match k {
                    YamlOwned::Value(ScalarOwned::String(s)) => s.clone(),
                    other => panic!("non-string key {other:?}"),
                };
                (key, to_json(v))
            })
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => panic!("unsupported YAML node {other:?}"),
    }
}

fn file_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap();
    let docs = YamlOwned::load_from_str(&text)
        .unwrap_or_else(|e| panic!("{}: invalid YAML: {e}", path.display()));
    match docs.first() {
        // An empty file is an empty map.
        None => Value::Object(serde_json::Map::new()),
        Some(doc) => to_json(doc),
    }
}

fn validator() -> jsonschema::Validator {
    jsonschema::validator_for(&json_schema()).expect("the generated schema compiles")
}

/// Accepts any `extends`, as an empty preset, so a fixture is checked alone.
struct EmptyPresets;

impl PresetLoader for EmptyPresets {
    fn load(&self, _from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let (PresetRef::Bundled(name) | PresetRef::Path(name)) = reference;
        Ok(PresetFile {
            id: name.clone(),
            origin: devlore_core::config::PresetOrigin::File { path: name.clone() },
            text: String::new(),
        })
    }
}

fn resolves_as_project(path: &Path) -> bool {
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: ".devlore/config.yaml".into(),
            text: fs::read_to_string(path).unwrap(),
        }),
        ..Inputs::default()
    };
    resolve(&inputs, &EmptyPresets).is_ok()
}

/// Serves one file as the preset `./preset.yaml`; anything it extends is
/// empty.
struct OnePreset(String);

impl PresetLoader for OnePreset {
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        if from == ".devlore/config.yaml" {
            return Ok(PresetFile {
                id: "preset".into(),
                origin: devlore_core::config::PresetOrigin::File {
                    path: ".devlore/preset.yaml".into(),
                },
                text: self.0.clone(),
            });
        }
        EmptyPresets.load(from, reference)
    }
}

/// Resolves the file as a preset that a project extends.
fn resolves_as_preset(path: &Path) -> bool {
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: ".devlore/config.yaml".into(),
            text: "extends: ./preset.yaml\n".into(),
        }),
        ..Inputs::default()
    };
    resolve(&inputs, &OnePreset(fs::read_to_string(path).unwrap())).is_ok()
}

/// Presets (bundled, or a fixture named `*-preset.yaml`) resolve as presets;
/// every other fixture as a project file.
fn resolves(path: &Path, preset: bool) -> bool {
    if preset {
        resolves_as_preset(path)
    } else {
        resolves_as_project(path)
    }
}

fn is_preset_fixture(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().ends_with("-preset.yaml"))
}

// [#8-AC14]
#[test]
fn bundled_presets_pass_the_schema() {
    let validator = validator();
    for path in yaml_files(&manifest_dir().join("../../content/presets")) {
        let json = file_json(&path);
        let errors: Vec<String> = validator
            .iter_errors(&json)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", path.display());
        assert!(resolves(&path, true), "{} doesn't resolve", path.display());
    }
}

// [#8-AC14]
#[test]
fn valid_fixtures_pass_the_schema() {
    let validator = validator();
    for path in yaml_files(&manifest_dir().join("tests/fixtures/config/valid")) {
        let json = file_json(&path);
        let errors: Vec<String> = validator
            .iter_errors(&json)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", path.display());
        assert!(
            resolves(&path, is_preset_fixture(&path)),
            "{} doesn't resolve",
            path.display()
        );
    }
}

// [#8-AC14]
#[test]
fn invalid_fixtures_fail_the_schema() {
    let validator = validator();
    for path in yaml_files(&manifest_dir().join("tests/fixtures/config/invalid")) {
        let json = file_json(&path);
        assert!(
            !validator.is_valid(&json),
            "{} passed the schema",
            path.display()
        );
        assert!(!resolves(&path, false), "{} resolved", path.display());
        assert!(
            !resolves(&path, true),
            "{} resolved as a preset",
            path.display()
        );
    }
}

#[test]
fn schema_marks_scopes_and_allows_null() {
    let schema = json_schema();
    let props = &schema["properties"];
    assert_eq!(props["merge"]["x-devlore-scope"], "shared");
    assert_eq!(
        props["version"]["anyOf"][0],
        serde_json::json!({ "const": 1 })
    );
    assert_eq!(props["roles"]["x-devlore-scope"], "personal");
    assert_eq!(props["human"]["x-devlore-scope"], "personal");
    let role = &props["roles"]["additionalProperties"]["properties"];
    assert_eq!(role["extension"]["x-devlore-scope"], "shared");
    assert_eq!(role["agent"]["x-devlore-scope"], "personal");
    let validator = validator();
    assert!(validator.is_valid(&serde_json::json!({ "spec": { "types": { "mechanic": null } } })));
}

#[test]
fn a_null_file_passes_the_schema_and_the_resolver() {
    let path = manifest_dir().join("tests/fixtures/config/valid/null.yaml");
    let json = file_json(&path);
    assert_eq!(
        json,
        Value::Null,
        "the raw `~` is validated, not a stand-in"
    );
    assert!(validator().is_valid(&json));
    assert!(resolves_as_project(&path));
    // Only null and maps: other roots still fail.
    assert!(!validator().is_valid(&serde_json::json!([])));
    assert!(!validator().is_valid(&serde_json::json!("x")));
}
