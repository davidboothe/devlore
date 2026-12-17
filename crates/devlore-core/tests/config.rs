//! `unit` tests for issue #8's config resolution (AC7 to AC10, AC12).

use std::collections::HashMap;

use devlore_core::config::model::{Launcher, Via};
use devlore_core::config::render::{flat, get_output, lookup, to_json, yaml};
use devlore_core::config::{
    FileInput, Inputs, Layer, PresetFile, PresetLoader, PresetOrigin, PresetRef, Resolved, resolve,
};

const BASE: &str = include_str!("../../../content/presets/base.yaml");
const CONTENT_PLANNER: &str = include_str!("fixtures/config/valid/content-planner.yaml");
const PERSONAL_OVERRIDE: &str = include_str!("fixtures/config/valid/personal-override.yaml");
const LOOSENING_ATTEMPT: &str = include_str!("fixtures/config/scenarios/loosening-attempt.yaml");
const STUDIO_PRESET: &str = include_str!("fixtures/config/valid/studio-preset.yaml");
const STUDIO_PROJECT: &str = include_str!("fixtures/config/valid/studio-project.yaml");

const PROJECT: &str = ".devlore/config.yaml";
const USER: &str = "~/.config/devlore/config.yaml";
const LOCAL: &str = ".devlore/config.local.yaml";

/// Presets in memory: `base` is bundled, anything with a `/` is a file whose
/// id is its path, resolved relative to the extending file's directory.
#[derive(Default)]
struct Presets {
    files: HashMap<String, String>,
}

impl Presets {
    fn with(mut self, path: &str, text: &str) -> Self {
        self.files.insert(path.to_string(), text.to_string());
        self
    }
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

impl PresetLoader for Presets {
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let bundled = |name: &str, text: &str| PresetFile {
            id: format!("bundled:{name}"),
            origin: PresetOrigin::Bundled {
                name: name.into(),
                path: format!("content/presets/{name}.yaml"),
            },
            text: text.into(),
        };
        match reference {
            PresetRef::Bundled(name) if name == "base" => Ok(bundled(name, BASE)),
            // A bundled preset that (wrongly) names a local file.
            PresetRef::Bundled(name) if name == "rogue" => Ok(bundled(name, "extends: ./x.yaml\n")),
            PresetRef::Bundled(_) => Err("no bundled preset with that name".into()),
            PresetRef::Path(rel) => {
                let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
                let path = normalize(&format!("{dir}/{rel}"));
                let text = self.files.get(&path).ok_or("no such file")?;
                Ok(PresetFile {
                    id: path.clone(),
                    origin: PresetOrigin::File { path },
                    text: text.clone(),
                })
            }
        }
    }
}

fn file(path: &str, text: &str) -> Option<FileInput> {
    Some(FileInput {
        path: path.into(),
        id: path.into(),
        text: text.into(),
    })
}

fn ok(inputs: &Inputs, presets: &Presets) -> Resolved {
    match resolve(inputs, presets) {
        Ok(r) => r,
        Err(err) => panic!("resolution failed:\n{err}"),
    }
}

fn err(inputs: &Inputs, presets: &Presets) -> String {
    match resolve(inputs, presets) {
        Ok(r) => panic!("expected an error, resolved to:\n{}", flat(&r.tree, true)),
        Err(err) => err.to_string(),
    }
}

fn get(r: &Resolved, key: &str) -> Option<String> {
    lookup(&r.tree, key).map(get_output)
}

fn origin(r: &Resolved, key: &str) -> String {
    lookup(&r.tree, key).unwrap().origin.to_string()
}

fn launcher_layers() -> Inputs {
    Inputs {
        user: file(USER, "launcher: orca\n"),
        local: file(LOCAL, "launcher: local\n"),
        ..Inputs::default()
    }
}

// [#8-AC7]
#[test]
fn flag_wins_over_local_and_user() {
    let inputs = Inputs {
        flags: vec!["launcher=auto".into()],
        ..launcher_layers()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(get(&r, "launcher").as_deref(), Some("auto"));
    assert_eq!(
        lookup(&r.tree, "launcher").unwrap().origin.layer(),
        Layer::Flag
    );
    assert_eq!(origin(&r, "launcher"), "flag (--set)");
    assert_eq!(r.config.launcher, Some(Launcher::Auto));
}

// [#8-AC7]
#[test]
fn without_the_flag_local_wins_over_user() {
    let r = ok(&launcher_layers(), &Presets::default());
    assert_eq!(get(&r, "launcher").as_deref(), Some("local"));
    assert_eq!(
        lookup(&r.tree, "launcher").unwrap().origin.layer(),
        Layer::Local
    );
    assert_eq!(
        origin(&r, "launcher"),
        "local (.devlore/config.local.yaml:1)"
    );
    assert_eq!(r.config.launcher, Some(Launcher::Local));
}

// [#8-AC7]
#[test]
fn flag_wins_over_env_and_env_over_files() {
    let env = vec![("DEVLORE_CONFIG__LAUNCHER".to_string(), "orca".to_string())];
    let with_env = Inputs {
        env: env.clone(),
        ..launcher_layers()
    };
    let r = ok(&with_env, &Presets::default());
    assert_eq!(get(&r, "launcher").as_deref(), Some("orca"));
    assert_eq!(origin(&r, "launcher"), "env (DEVLORE_CONFIG__LAUNCHER)");

    let with_both = Inputs {
        env,
        flags: vec!["launcher=auto".into()],
        ..launcher_layers()
    };
    let r = ok(&with_both, &Presets::default());
    assert_eq!(get(&r, "launcher").as_deref(), Some("auto"));
    assert_eq!(origin(&r, "launcher"), "flag (--set)");
}

// [#8-AC7]
#[test]
fn layers_override_in_order_from_defaults_up() {
    // Built-in default, then preset, then project.
    let r = ok(&Inputs::default(), &Presets::default());
    assert_eq!(get(&r, "launcher").as_deref(), Some("auto"));
    assert_eq!(origin(&r, "launcher"), "default");

    let presets = Presets::default().with(".devlore/p.yaml", "assets: { branch: from-preset }\n");
    let inputs = Inputs {
        project: file(PROJECT, "extends: ./p.yaml\n"),
        ..Inputs::default()
    };
    let r = ok(&inputs, &presets);
    assert_eq!(get(&r, "assets.branch").as_deref(), Some("from-preset"));
    assert_eq!(origin(&r, "assets.branch"), "preset (.devlore/p.yaml:1)");

    let inputs = Inputs {
        project: file(PROJECT, "extends: ./p.yaml\nassets: { branch: mine }\n"),
        ..Inputs::default()
    };
    let r = ok(&inputs, &presets);
    assert_eq!(get(&r, "assets.branch").as_deref(), Some("mine"));
    assert_eq!(
        origin(&r, "assets.branch"),
        "project (.devlore/config.yaml:2)"
    );
}

const MERGE_PRESET: &str = "\
commands: { install: pnpm i, verify: pnpm test }
spec:
  ac:
    levels: [unit, route, story, qa]
  types:
    mechanic:
      sections:
        - { id: goal, heading: Player goal, required: true }
    feature:
      sections:
        - { id: goal, heading: Goal, required: true }
";

const MERGE_PROJECT: &str = "\
extends: ./preset.yaml
commands: { verify: pnpm check }
spec:
  ac:
    levels: [unit, qa]
  types:
    mechanic: null
";

fn merge_table() -> Resolved {
    let presets = Presets::default().with(".devlore/preset.yaml", MERGE_PRESET);
    let inputs = Inputs {
        project: file(PROJECT, MERGE_PROJECT),
        ..Inputs::default()
    };
    ok(&inputs, &presets)
}

// [#8-AC8]
#[test]
fn maps_merge_key_by_key() {
    let r = merge_table();
    assert_eq!(
        get(&r, "commands").as_deref(),
        Some(r#"{"install":"pnpm i","verify":"pnpm check"}"#)
    );
    assert_eq!(
        origin(&r, "commands.install"),
        "preset (.devlore/preset.yaml:1)"
    );
    assert_eq!(
        origin(&r, "commands.verify"),
        "project (.devlore/config.yaml:2)"
    );
}

// [#8-AC8]
#[test]
fn lists_replace_whole() {
    let r = merge_table();
    assert_eq!(
        get(&r, "spec.ac.levels").as_deref(),
        Some(r#"["unit","qa"]"#)
    );
    assert_eq!(
        r.config.spec.as_ref().unwrap().ac.as_ref().unwrap().levels,
        Some(vec!["unit".to_string(), "qa".to_string()])
    );
}

// [#8-AC8]
#[test]
fn null_removes_a_key() {
    let r = merge_table();
    assert_eq!(get(&r, "spec.types.mechanic"), None);
    assert!(get(&r, "spec.types.feature").is_some());
    let types = r.config.spec.unwrap().types.unwrap();
    assert!(!types.contains_key("mechanic"));
    assert!(types.contains_key("feature"));
}

/// The error in issue #8's Visuals, for the Loosening attempt at `path`.
fn loosening_error(path: &str) -> String {
    format!(
        "error: shared key `merge.rules` can't be set in the {layer} layer
  --> {path}:7:1
   |
 7 | merge:
   | ^^^^^ shared keys are team policy: set them in .devlore/config.yaml",
        layer = if path == USER { "user" } else { "local" }
    )
}

// [#8-AC9]
#[test]
fn shared_key_in_user_layer_is_an_error() {
    let inputs = Inputs {
        project: file(PROJECT, CONTENT_PLANNER),
        user: file(USER, LOOSENING_ATTEMPT),
        ..Inputs::default()
    };
    assert_eq!(err(&inputs, &Presets::default()), loosening_error(USER));
}

// [#8-AC9]
#[test]
fn shared_key_in_local_layer_is_an_error() {
    let inputs = Inputs {
        project: file(PROJECT, CONTENT_PLANNER),
        local: file(LOCAL, LOOSENING_ATTEMPT),
        ..Inputs::default()
    };
    assert_eq!(err(&inputs, &Presets::default()), loosening_error(LOCAL));
}

// [#8-AC9]
#[test]
fn shared_key_with_set_is_an_error() {
    let inputs = Inputs {
        project: file(PROJECT, CONTENT_PLANNER),
        flags: vec!["merge.rules=[{target: main, merger: agent}]".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: shared key `merge.rules` can't be set in the flag layer
  --> --set merge.rules=[{target: main, merger: agent}]
   = shared keys are team policy: set them in .devlore/config.yaml"
    );
}

// [#8-AC9]
#[test]
fn shared_key_in_env_is_an_error() {
    let inputs = Inputs {
        project: file(PROJECT, CONTENT_PLANNER),
        env: vec![(
            "DEVLORE_CONFIG__MERGE__RULES".into(),
            "[{target: main, merger: agent}]".into(),
        )],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: shared key `merge.rules` can't be set in the env layer
  --> DEVLORE_CONFIG__MERGE__RULES
   = shared keys are team policy: set them in .devlore/config.yaml"
    );
}

#[test]
fn shared_key_inside_a_personal_key_is_an_error() {
    // `roles` is personal, but a role's `extension` is shared (ADR 0019).
    let inputs = Inputs {
        user: file(
            USER,
            "roles:\n  designer: { agent: claude, extension: x.md }\n",
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: shared key `roles.designer.extension` can't be set in the user layer
  --> ~/.config/devlore/config.yaml:2:30
   |
 2 |   designer: { agent: claude, extension: x.md }
   |                              ^^^^^^^^^ shared keys are team policy: set them in .devlore/config.yaml"
    );
}

#[test]
fn shared_keys_are_allowed_in_presets_and_project() {
    let presets = Presets::default().with(".devlore/presets/studio.yaml", STUDIO_PRESET);
    let inputs = Inputs {
        project: file(PROJECT, STUDIO_PROJECT),
        user: file(USER, PERSONAL_OVERRIDE),
        ..Inputs::default()
    };
    let r = ok(&inputs, &presets);
    assert_eq!(get(&r, "merge.method").as_deref(), Some("squash"));
    assert_eq!(origin(&r, "merge.method"), "preset base");
    assert_eq!(
        get(&r, "spec.ac.levels").as_deref(),
        Some(r#"["unit","integration","e2e"]"#)
    );
    assert_eq!(
        origin(&r, "spec.ac.levels"),
        "preset (.devlore/presets/studio.yaml:9)"
    );
    assert_eq!(
        get(&r, "commands").as_deref(),
        Some(r#"{"install":"pnpm i","verify":"pnpm check"}"#)
    );
    assert_eq!(get(&r, "extends").as_deref(), Some("./presets/studio.yaml"));
    // `name` identifies a preset file; it's never part of the resolved config.
    assert_eq!(get(&r, "name"), None);
}

// [#8-AC10]
#[test]
fn unknown_key_in_project_names_file_line_and_suggestion() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            include_str!("fixtures/config/invalid/unknown-nested-key.yaml"),
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `forge.repos`
  --> .devlore/config.yaml:8:3
   |
 8 |   repos: Fynix/content-planner
   |   ^^^^^ did you mean `repo`?"
    );
}

// [#8-AC10]
#[test]
fn unknown_key_in_user_layer() {
    let inputs = Inputs {
        user: file(USER, "roles:\n  reviewer: { agnt: codex }\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `roles.reviewer.agnt`
  --> ~/.config/devlore/config.yaml:2:15
   |
 2 |   reviewer: { agnt: codex }
   |               ^^^^ did you mean `agent`?"
    );
}

// [#8-AC10]
#[test]
fn unknown_key_without_a_close_match() {
    let inputs = Inputs {
        local: file(LOCAL, "# local\nwhatever: 1\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `whatever`
  --> .devlore/config.local.yaml:2:1
   |
 2 | whatever: 1
   | ^^^^^^^^ not a key devlore knows"
    );
}

// [#8-AC10]
#[test]
fn unknown_key_in_a_preset() {
    let presets = Presets::default().with(".devlore/p.yaml", "name: p\nmerge:\n  methd: squash\n");
    let inputs = Inputs {
        project: file(PROJECT, "extends: ./p.yaml\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &presets),
        "error: unknown key `merge.methd`
  --> .devlore/p.yaml:3:3
   |
 3 |   methd: squash
   |   ^^^^^ did you mean `method`?"
    );
}

// [#8-AC10]
#[test]
fn unknown_key_in_env_and_flag() {
    let inputs = Inputs {
        env: vec![("DEVLORE_CONFIG__LAUNCHR".into(), "local".into())],
        flags: vec!["presense=none".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `launchr`
  --> DEVLORE_CONFIG__LAUNCHR
   = did you mean `launcher`?

error: unknown key `presense`
  --> --set presense=none
   = did you mean `presence`?"
    );
}

// [#8-AC10]
#[test]
fn wrong_type_in_project() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            include_str!("fixtures/config/invalid/wrong-type-string.yaml"),
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: wrong type for `forge.url`: expected a string, found a list
  --> .devlore/config.yaml:2:8
   |
 2 |   url: [http://a, http://b]
   |        ^^^^^^^^^^^^^^^^^^^^ expected a string"
    );
}

// [#8-AC10]
#[test]
fn wrong_type_in_user_layer() {
    let inputs = Inputs {
        user: file(USER, "roles:\n  reviewer:\n    agent: 3\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: wrong type for `roles.reviewer.agent`: expected a string, found an integer
  --> ~/.config/devlore/config.yaml:3:12
   |
 3 |     agent: 3
   |            ^ expected a string"
    );
}

// [#8-AC10]
#[test]
fn wrong_type_in_local_layer_and_flag() {
    let inputs = Inputs {
        local: file(LOCAL, "ports:\n  app: true\n"),
        flags: vec!["launcher=3".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: wrong type for `ports.app`: expected an integer or a string, found a boolean
  --> .devlore/config.local.yaml:2:8
   |
 2 |   app: true
   |        ^^^^ expected an integer or a string"
    );
    let inputs = Inputs {
        flags: vec!["launcher=3".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: wrong type for `launcher`: expected one of `auto`, `local`, `orca`, found an integer
  --> --set launcher=3
   = expected one of `auto`, `local`, `orca`"
    );
}

// [#8-AC10]
#[test]
fn invalid_enum_value_suggests_the_close_one() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            include_str!("fixtures/config/invalid/bad-enum-value.yaml"),
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: invalid value for `forge.kind`: expected one of `github`, `gitea`, found `gittea`
  --> .devlore/config.yaml:1:16
   |
 1 | forge: { kind: gittea }
   |                ^^^^^^ did you mean `gitea`?"
    );
}

// [#8-AC10]
#[test]
fn wrong_type_inside_a_list_item() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            "merge:\n  rules:\n    - { target: main, merger: robot }\n",
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: invalid value for `merge.rules[0].merger`: expected one of `agent`, `human`, found `robot`
  --> .devlore/config.yaml:3:31
   |
 3 |     - { target: main, merger: robot }
   |                               ^^^^^ expected one of `agent`, `human`"
    );
}

// [#8-AC10]
#[test]
fn every_layer_error_is_reported() {
    let inputs = Inputs {
        project: file(PROJECT, "forge: { repos: x }\n"),
        user: file(USER, "launcher: 1\n"),
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(out.contains("unknown key `forge.repos`"), "{out}");
    assert!(out.contains("wrong type for `launcher`"), "{out}");
}

// [#8-AC10]
#[test]
fn invalid_yaml_names_the_position() {
    let inputs = Inputs {
        project: file(PROJECT, "forge:\n  kind: [gitea\n"),
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(out.starts_with("error: invalid YAML: "), "{out}");
    assert!(out.contains("--> .devlore/config.yaml:3:1"), "{out}");
}

// [#8-AC12]
#[test]
fn extends_cycle_is_listed() {
    let presets = Presets::default()
        .with(".devlore/a.yaml", "extends: ./b.yaml\n")
        .with(".devlore/b.yaml", "extends: ./a.yaml\n");
    let inputs = Inputs {
        project: file(PROJECT, "extends: ./a.yaml\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &presets),
        "error: extends cycle: .devlore/config.yaml -> a.yaml -> b.yaml -> a.yaml"
    );
}

// [#8-AC12]
#[test]
fn extends_chain_without_cycle_resolves_in_order() {
    // Studio preset: project -> ./presets/studio.yaml -> base.
    let presets = Presets::default().with(".devlore/presets/studio.yaml", STUDIO_PRESET);
    let inputs = Inputs {
        project: file(PROJECT, STUDIO_PROJECT),
        ..Inputs::default()
    };
    let r = ok(&inputs, &presets);
    assert_eq!(origin(&r, "merge.rules[0].merger"), "preset base");
    assert_eq!(
        origin(&r, "commands.install"),
        "preset (.devlore/presets/studio.yaml:5)"
    );
}

#[test]
fn unknown_preset_points_at_extends() {
    let inputs = Inputs {
        project: file(PROJECT, "version: 1\nextends: webapp-nuxt\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: can't load preset `webapp-nuxt`: no bundled preset with that name
  --> .devlore/config.yaml:2:10
   |
 2 | extends: webapp-nuxt
   |          ^^^^^^^^^^^ named by `extends` here"
    );
}

#[test]
fn content_planner_resolves_to_the_typed_struct() {
    let inputs = Inputs {
        project: file(PROJECT, CONTENT_PLANNER),
        user: file(USER, PERSONAL_OVERRIDE),
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    let c = &r.config;
    assert_eq!(c.version, Some(devlore_core::config::model::ConfigVersion));
    assert_eq!(
        c.forge.as_ref().unwrap().repo.as_deref(),
        Some("Fynix/content-planner")
    );
    let roles = c.roles.as_ref().unwrap();
    assert_eq!(roles["spec-reviewer"].via, Some(Via::Subagent));
    assert_eq!(roles["reviewer"].agent.as_deref(), Some("codex"));
    assert_eq!(get(&r, "merge.method").as_deref(), Some("squash"));
    assert_eq!(
        get(&r, "spec.ac.levels").as_deref(),
        Some(r#"["unit","route","story","qa"]"#)
    );
}

#[test]
fn env_underscores_are_hyphens_in_map_keys_only() {
    // No lower layer defines `spec-reviewer`: the mapping doesn't depend on it.
    let inputs = Inputs {
        env: vec![
            (
                "DEVLORE_CONFIG__ROLES__SPEC_REVIEWER__AGENT".into(),
                "codex".into(),
            ),
            (
                "DEVLORE_CONFIG__AGENTS__MY_AGENT__ORCA_ID".into(),
                "x".into(),
            ),
        ],
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(
        get(&r, "roles.spec-reviewer.agent").as_deref(),
        Some("codex")
    );
    assert_eq!(get(&r, "roles.spec_reviewer"), None);
    assert_eq!(
        origin(&r, "roles.spec-reviewer.agent"),
        "env (DEVLORE_CONFIG__ROLES__SPEC_REVIEWER__AGENT)"
    );
    // Fixed keys keep their underscores (`orca_id`); map keys get hyphens.
    assert_eq!(get(&r, "agents.my-agent.orca_id").as_deref(), Some("x"));

    // Over a user file that defines the role, the same key is set.
    let r = ok(
        &Inputs {
            user: file(USER, PERSONAL_OVERRIDE),
            ..inputs
        },
        &Presets::default(),
    );
    assert_eq!(
        get(&r, "roles.spec-reviewer.agent").as_deref(),
        Some("codex")
    );
    assert_eq!(
        get(&r, "roles.spec-reviewer.via").as_deref(),
        Some("subagent")
    );

    // A fixed shared key with an underscore is matched, and refused.
    let inputs = Inputs {
        env: vec![(
            "DEVLORE_CONFIG__FORGE__DEFAULT_BRANCH".into(),
            "trunk".into(),
        )],
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(out.contains("shared key `forge.default_branch`"), "{out}");
}

#[test]
fn set_values_are_yaml_and_empty_removes() {
    let inputs = Inputs {
        user: file(USER, PERSONAL_OVERRIDE),
        flags: vec![
            "agents.claude={command: claude -p, subagents: true}".into(),
            "roles.reviewer=".into(),
        ],
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(
        get(&r, "agents.claude").as_deref(),
        Some(r#"{"command":"claude -p","subagents":true}"#)
    );
    assert_eq!(get(&r, "roles.reviewer"), None);
    assert!(get(&r, "roles.spec-reviewer").is_some());
}

#[test]
fn set_without_equals_is_an_error() {
    let inputs = Inputs {
        flags: vec!["launcher".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: `--set` takes KEY=VALUE, got `launcher`
  --> --set launcher
   = e.g. --set roles.reviewer.agent=codex"
    );
}

#[test]
fn show_yaml_reads_back_as_the_same_config() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            include_str!("fixtures/config/valid/every-key.yaml"),
        ),
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    let printed = yaml(&r.tree, false);
    let again = ok(
        &Inputs {
            project: file(PROJECT, &printed),
            ..Inputs::default()
        },
        &Presets::default(),
    );
    assert_eq!(to_json(&again.tree), to_json(&r.tree), "{printed}");
    assert_eq!(again.config, r.config);
}

fn removal_error(
    path: &str,
    line: usize,
    key: &str,
    col: usize,
    shared: &str,
    text: &str,
) -> String {
    format!(
        "error: shared key `{shared}` can't be removed in the user layer
  --> {path}:{line}:{col}
   |
 {line} | {text}
   | {indent}{carets} shared keys are team policy: set them in .devlore/config.yaml",
        indent = " ".repeat(col - 1),
        carets = "^".repeat(key.len()),
    )
}

#[test]
fn null_role_in_user_layer_cant_remove_its_shared_extension() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            "roles:\n  designer: { extension: roles/designer.md }\n",
        ),
        user: file(USER, "roles:\n  designer: null\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        removal_error(
            USER,
            2,
            "designer",
            3,
            "roles.designer.extension",
            "  designer: null"
        )
    );
}

#[test]
fn null_roles_in_user_layer_cant_remove_shared_extensions() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            "roles:\n  designer: { extension: roles/designer.md }\n",
        ),
        user: file(USER, "roles: ~\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        removal_error(USER, 1, "roles", 1, "roles.designer.extension", "roles: ~")
    );
}

#[test]
fn null_role_with_set_or_env_cant_remove_its_shared_extension() {
    let project = file(
        PROJECT,
        "roles:\n  designer: { extension: roles/designer.md }\n",
    );
    let inputs = Inputs {
        project: project.clone(),
        flags: vec!["roles.designer=".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: shared key `roles.designer.extension` can't be removed in the flag layer
  --> --set roles.designer=
   = shared keys are team policy: set them in .devlore/config.yaml"
    );
    let inputs = Inputs {
        project,
        env: vec![("DEVLORE_CONFIG__ROLES".into(), String::new())],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: shared key `roles.designer.extension` can't be removed in the env layer
  --> DEVLORE_CONFIG__ROLES
   = shared keys are team policy: set them in .devlore/config.yaml"
    );
}

#[test]
fn human_is_a_personal_key_set_in_the_user_and_local_layers() {
    // The human is not an identity: `human` is its own personal key, so a
    // developer sets their own login and token source outside the committed
    // file, and a local file can override the user file.
    let inputs = Inputs {
        project: file(PROJECT, "identities:\n  agent: { user: agent }\n"),
        user: file(USER, "human: { user: david, keychain: my-gitea-token }\n"),
        local: file(LOCAL, "human: { file: ~/.david.token }\n"),
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(get(&r, "human.user").as_deref(), Some("david"));
    assert_eq!(origin(&r, "human.user"), format!("user ({USER}:1)"));
    assert_eq!(get(&r, "human.file").as_deref(), Some("~/.david.token"));
    let human = r.config.human.as_ref().unwrap();
    assert_eq!(human.keychain.as_deref(), Some("my-gitea-token"));
    assert!(r.config.identities.as_ref().unwrap().get("human").is_none());
}

#[test]
fn null_personal_leaf_in_user_layer_is_allowed() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            "roles:\n  designer: { agent: claude, extension: x.md }\n",
        ),
        user: file(USER, "roles:\n  designer: { agent: null }\nlauncher: ~\n"),
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(get(&r, "roles.designer.agent"), None);
    assert_eq!(get(&r, "roles.designer.extension").as_deref(), Some("x.md"));
    assert_eq!(get(&r, "launcher"), None);
}

// [#8-AC10]
#[test]
fn version_other_than_1_is_an_error() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            include_str!("fixtures/config/invalid/unsupported-version.yaml"),
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: invalid value for `version`: expected `1`, found `2`
  --> .devlore/config.yaml:1:10
   |
 1 | version: 2
   |          ^ expected `1`"
    );
}

// [#8-AC12]
#[test]
fn bundled_preset_cant_extend_a_local_file() {
    let inputs = Inputs {
        project: file(PROJECT, "extends: rogue\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: can't load preset `./x.yaml`: a bundled preset can only extend bundled presets
  --> content/presets/rogue.yaml:1:10
   |
 1 | extends: ./x.yaml
   |          ^^^^^^^^ named by `extends` here"
    );
}

#[test]
fn extends_values_are_classified_in_core() {
    assert_eq!(PresetRef::parse("base"), PresetRef::Bundled("base".into()));
    assert_eq!(
        PresetRef::parse("webapp-nuxt"),
        PresetRef::Bundled("webapp-nuxt".into())
    );
    for path in [
        "./a.yaml",
        "../shared/p.yaml",
        "presets/x",
        "studio.yml",
        "/abs/p.yaml",
    ] {
        assert_eq!(
            PresetRef::parse(path),
            PresetRef::Path(path.into()),
            "{path}"
        );
    }
}

#[test]
fn removing_a_personal_only_role_works_from_local_set_and_env() {
    let user = file(
        USER,
        "roles:\n  mine: { agent: claude, via: subagent }\n  reviewer: { agent: codex }\n",
    );
    let r = ok(
        &Inputs {
            user: user.clone(),
            local: file(LOCAL, "roles: { mine: null }\n"),
            ..Inputs::default()
        },
        &Presets::default(),
    );
    assert_eq!(get(&r, "roles.mine"), None);
    assert!(get(&r, "roles.reviewer").is_some());

    let r = ok(
        &Inputs {
            user: user.clone(),
            flags: vec!["roles.mine=".into()],
            env: vec![("DEVLORE_CONFIG__ROLES__REVIEWER".into(), String::new())],
            ..Inputs::default()
        },
        &Presets::default(),
    );
    assert_eq!(get(&r, "roles.mine"), None);
    assert_eq!(get(&r, "roles.reviewer"), None);

    // Removing every role is fine while none carries a shared value.
    let r = ok(
        &Inputs {
            user,
            flags: vec!["roles=".into()],
            ..Inputs::default()
        },
        &Presets::default(),
    );
    assert_eq!(get(&r, "roles"), None);
}

#[test]
fn every_personal_layer_that_removes_a_shared_value_is_reported() {
    let inputs = Inputs {
        project: file(
            PROJECT,
            "roles:\n  designer: { extension: roles/designer.md }\n",
        ),
        user: file(USER, "roles: ~\n"),
        local: file(LOCAL, "roles: ~\n"),
        ..Inputs::default()
    };
    let user = removal_error(USER, 1, "roles", 1, "roles.designer.extension", "roles: ~");
    let local = removal_error(LOCAL, 1, "roles", 1, "roles.designer.extension", "roles: ~")
        .replace("in the user layer", "in the local layer");
    assert_eq!(
        err(&inputs, &Presets::default()),
        format!("{user}\n\n{local}")
    );
}

#[test]
fn name_in_a_project_file_is_an_unknown_key() {
    let inputs = Inputs {
        project: file(PROJECT, "version: 1\nname: content-planner\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `name`
  --> .devlore/config.yaml:2:1
   |
 2 | name: content-planner
   | ^^^^ not a key devlore knows"
    );
}

#[test]
fn name_in_user_local_env_and_flag_is_an_unknown_key() {
    let inputs = Inputs {
        user: file(USER, "launcher: local\nname: mine\n"),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `name`
  --> ~/.config/devlore/config.yaml:2:1
   |
 2 | name: mine
   | ^^^^ not a key devlore knows"
    );
    let inputs = Inputs {
        local: file(LOCAL, "name: here\n"),
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(
        out.starts_with("error: unknown key `name`\n  --> .devlore/config.local.yaml:1:1"),
        "{out}"
    );
    let inputs = Inputs {
        env: vec![("DEVLORE_CONFIG__NAME".into(), "x".into())],
        flags: vec!["name=y".into()],
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: unknown key `name`
  --> DEVLORE_CONFIG__NAME
   = not a key devlore knows

error: unknown key `name`
  --> --set name=y
   = not a key devlore knows"
    );
}

#[test]
fn name_in_a_preset_is_accepted_and_not_resolved() {
    let presets = Presets::default().with(".devlore/presets/studio.yaml", STUDIO_PRESET);
    let inputs = Inputs {
        project: file(PROJECT, STUDIO_PROJECT),
        ..Inputs::default()
    };
    assert!(STUDIO_PRESET.contains("name: studio"));
    assert!(BASE.contains("name: base"));
    let r = ok(&inputs, &presets);
    assert_eq!(get(&r, "name"), None);
    assert!(!flat(&r.tree, false).lines().any(|l| l.starts_with("name:")));
}

#[test]
fn malformed_yaml_in_set_and_env_is_an_error() {
    let inputs = Inputs {
        flags: vec!["paths.cache=[a,".into()],
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(
        out.starts_with("error: can't read the value of `--set paths.cache=[a,` as YAML: "),
        "{out}"
    );
    assert!(
        out.contains("\n  --> --set paths.cache=[a,\n   = quote a string"),
        "{out}"
    );

    let inputs = Inputs {
        env: vec![("DEVLORE_CONFIG__PATHS__CACHE".into(), "{a: ".into())],
        ..Inputs::default()
    };
    let out = err(&inputs, &Presets::default());
    assert!(
        out.starts_with("error: can't read the value of `DEVLORE_CONFIG__PATHS__CACHE` as YAML: "),
        "{out}"
    );
    assert!(
        out.contains("\n  --> DEVLORE_CONFIG__PATHS__CACHE\n"),
        "{out}"
    );

    // A bare `*` is YAML for an alias: it must be quoted to be a string.
    let inputs = Inputs {
        flags: vec!["paths.cache=*".into()],
        ..Inputs::default()
    };
    assert!(err(&inputs, &Presets::default()).contains("as YAML"));
    let inputs = Inputs {
        flags: vec![
            r#"paths.cache="*""#.into(),
            "paths.worktrees=../wt dir".into(),
        ],
        ..Inputs::default()
    };
    let r = ok(&inputs, &Presets::default());
    assert_eq!(get(&r, "paths.cache").as_deref(), Some("*"));
    assert_eq!(get(&r, "paths.worktrees").as_deref(), Some("../wt dir"));
}

const TRICKY: &[&str] = &[
    "unit,route",
    "a]b",
    "[x",
    "{z}",
    "x: y",
    "k:v",
    "#c",
    "a #b",
    "true",
    "1",
    "~",
    "null",
    "*",
    "&a",
    "!t",
    "",
    " lead",
    "trail ",
    "it's",
    "say \"hi\"",
    "- dash",
    "?q",
    "%p",
    "@at",
    "`tick",
    "|pipe",
    ">fold",
    "wiki:Scope",
    "milestone/*",
    "4000+n",
];

#[test]
fn show_output_reads_back_with_tricky_strings() {
    let list: Vec<String> = TRICKY.iter().map(|s| format!("{s:?}")).collect();
    let mut project = format!("docs:\n  always_read: [{}]\ncommands:\n", list.join(", "));
    for (i, s) in TRICKY.iter().enumerate() {
        project.push_str(&format!("  {s:?}: {s:?}\n  c{i}: {s:?}\n"));
    }
    let r = ok(
        &Inputs {
            project: file(PROJECT, &project),
            ..Inputs::default()
        },
        &Presets::default(),
    );
    let read = r.config.docs.as_ref().unwrap().always_read.clone().unwrap();
    assert_eq!(
        read,
        TRICKY.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );

    for (name, printed) in [
        ("show", yaml(&r.tree, false)),
        ("show --origin", yaml(&r.tree, true)),
    ] {
        let again = resolve(
            &Inputs {
                project: file(PROJECT, &printed),
                ..Inputs::default()
            },
            &Presets::default(),
        )
        .unwrap_or_else(|e| panic!("{name} output doesn't read back:\n{e}\n{printed}"));
        assert_eq!(to_json(&again.tree), to_json(&r.tree), "{name}:\n{printed}");
    }

    // `--resolved` prints the list on one line; its value reads back too.
    let flat_out = flat(&r.tree, false);
    let line = flat_out
        .lines()
        .find(|l| l.starts_with("docs.always_read: "))
        .unwrap();
    let value = line.strip_prefix("docs.always_read: ").unwrap();
    let reread = ok(
        &Inputs {
            project: file(PROJECT, &format!("docs:\n  always_read: {value}\n")),
            ..Inputs::default()
        },
        &Presets::default(),
    );
    assert_eq!(
        reread.config.docs.unwrap().always_read.unwrap(),
        read,
        "{line}"
    );
}

// [#9-AC12]
#[test]
fn an_identity_named_like_the_human_is_an_error() {
    // `Human` would read DEVLORE_TOKEN_HUMAN: the human's token (ADR 0006).
    let inputs = Inputs {
        project: file(
            PROJECT,
            "identities:\n  reviewer:\n    user: rev-bot\n  Human:\n    user: bot\n",
        ),
        ..Inputs::default()
    };
    assert_eq!(
        err(&inputs, &Presets::default()),
        "error: `identities.Human`: the name is reserved for the human (the personal `human` key)
  --> .devlore/config.yaml:4:3
   |
 4 |   Human:
   |   ^^^^^ an identity can't share the human's token sources (DEVLORE_TOKEN_HUMAN); rename it"
    );
    for name in ["human", "HUMAN", "hUmAn"] {
        let inputs = Inputs {
            user: file(USER, &format!("identities:\n  {name}:\n    user: bot\n")),
            ..Inputs::default()
        };
        // `identities` is shared, so the user layer fails on scope too; the
        // reserved name is reported all the same.
        let msg = err(&inputs, &Presets::default());
        assert!(
            msg.contains(&format!("`identities.{name}`: the name is reserved")),
            "{name}: {msg}"
        );
        let inputs = Inputs {
            flags: vec![format!("identities.{name}.user=bot")],
            ..Inputs::default()
        };
        let msg = err(&inputs, &Presets::default());
        assert!(msg.contains("reserved for the human"), "{name}: {msg}");
    }
    // Names that only look alike map to other variables and are fine.
    for name in ["hu-man", "hu_man", "humans", "human2"] {
        let inputs = Inputs {
            project: file(PROJECT, &format!("identities:\n  {name}:\n    user: bot\n")),
            ..Inputs::default()
        };
        ok(&inputs, &Presets::default());
    }
}
