//! `unit` tests for issue #15's pure parts: AC id matching for
//! `ac coverage` (AC10), the config migration framework (AC12) and the
//! bundled `game-godot` preset (AC14).

use std::collections::BTreeMap;

use devlore_core::config::migrate::{Migrated, Migration, migrate};
use devlore_core::config::{
    FileInput, Inputs, PresetFile, PresetLoader, PresetOrigin, PresetRef, render, resolve,
};
use devlore_core::coverage::{AcRow, Hit, IdMatcher, table};

/// Bundled presets, read from the repository's `content/presets/`.
struct Bundled;

impl PresetLoader for Bundled {
    fn load(&self, _from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let PresetRef::Bundled(name) = reference else {
            return Err("no local presets here".into());
        };
        let path = format!(
            "{}/../../content/presets/{name}.yaml",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        Ok(PresetFile {
            id: format!("bundled:{name}"),
            origin: PresetOrigin::Bundled {
                name: name.clone(),
                path: format!("content/presets/{name}.yaml"),
            },
            text,
        })
    }
}

fn project(text: &str) -> Inputs {
    Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: "project".into(),
            text: text.into(),
        }),
        ..Inputs::default()
    }
}

// [#15-AC10]
#[test]
fn ac_ids_match_whole_issue_and_ac_numbers_only() {
    let m = IdMatcher::new("\\[#{issue}-AC{n}\\]", 42).unwrap();
    assert!(m.matches("// [#42-AC1]", 1));
    assert!(!m.matches("// [#142-AC1]", 1));
    assert!(!m.matches("// [#42-AC10]", 1));
    assert!(m.matches("// [#42-AC10]", 10));
    assert!(!m.matches("// [#4-AC1]", 1));
    assert_eq!(
        m.find("[#42-AC2] [#142-AC1] [#42-AC3]"),
        vec![(2, "[#42-AC2]".to_string()), (3, "[#42-AC3]".to_string())]
    );
}

#[test]
fn the_coverage_table_lines_up_and_counts_qa_as_covered() {
    let acs: Vec<AcRow> = [(1, "unit"), (2, "story"), (3, "qa")]
        .iter()
        .map(|(id, level)| AcRow {
            id: *id,
            level: level.to_string(),
        })
        .collect();
    let hit = |path: &str, line, text: &str| Hit {
        path: path.into(),
        line,
        text: text.into(),
    };
    let hits = vec![
        (1, hit("a.rs", 3, "[#9-AC1]")),
        (1, hit("b.rs", 7, "[#9-AC1]")),
    ];
    let c = table(&acs, &hits);
    assert_eq!(
        c.table,
        "AC    LEVEL  TESTS\n\
         AC1   unit   a.rs:3  [#9-AC1]\n\
         \x20            b.rs:7  [#9-AC1]\n\
         AC2   story  -\n\
         AC3   qa     (qa level: checked by the QA role, not by tests)\n\
         2 of 3 covered · 1 missing: AC2\n"
    );
    assert_eq!(c.missing, [2]);
}

/// A test-only schema version 0, where an agent's headless command was
/// `agents.<id>.cmd`.
const ZERO_TO_ONE: Migration = Migration {
    from: 0,
    to: 1,
    renames: &[("agents.*.cmd", "command")],
    note: "agents.<id>.cmd is now agents.<id>.command",
    transform: None,
};

// [#15-AC12]
#[test]
fn migrate_rewrites_version_0_keeping_comments_and_order_and_validates() {
    let v0 = "\
# Our project's devlore config.
version: 0   # bumped by config migrate
extends: base
project: { name: Content Campaign Studio }

agents:
  # the one we use most
  claude:
    cmd: claude -p        # headless
    subagents: true
  codex: { cmd: codex exec }
merge:
  rules:
    - { target: main, merger: human }   # never agents
";
    let Migrated::Rewritten {
        from,
        to,
        text,
        notes,
    } = migrate(v0, ".devlore/config.yaml", &[ZERO_TO_ONE], 1).unwrap()
    else {
        panic!("a version 0 file is rewritten");
    };
    assert_eq!((from, to), (0, 1));
    assert_eq!(notes, ["0 → 1: agents.<id>.cmd is now agents.<id>.command"]);
    assert_eq!(
        text,
        "\
# Our project's devlore config.
version: 1   # bumped by config migrate
extends: base
project: { name: Content Campaign Studio }

agents:
  # the one we use most
  claude:
    command: claude -p        # headless
    subagents: true
  codex: { command: codex exec }
merge:
  rules:
    - { target: main, merger: human }   # never agents
"
    );
    // `config validate` passes on the result: every layer resolves.
    let resolved = resolve(&project(&text), &Bundled).unwrap();
    let agents = resolved.config.agents.unwrap();
    assert_eq!(agents["codex"].command.as_deref(), Some("codex exec"));
    // And the version 0 file doesn't.
    assert!(resolve(&project(v0), &Bundled).is_err());
    // Running it again changes nothing.
    assert_eq!(
        migrate(&text, "c", &[ZERO_TO_ONE], 1).unwrap(),
        Migrated::Current
    );
}

// [#15-AC14]
#[test]
fn game_godot_has_the_game_levels_and_the_mechanic_type() {
    let resolved = resolve(&project("version: 1\nextends: game-godot\n"), &Bundled).unwrap();
    let spec = resolved.config.spec.as_ref().unwrap();
    assert_eq!(
        spec.ac.as_ref().unwrap().levels.as_deref().unwrap(),
        ["unit", "integration", "playtest", "perf"]
    );
    let types = spec.types.as_ref().unwrap();
    let mechanic = render::lookup(&resolved.tree, "spec.types.mechanic.sections").unwrap();
    let sections: Vec<BTreeMap<String, serde_json::Value>> =
        serde_json::from_value(render::to_json(mechanic)).unwrap();
    let rows: Vec<String> = sections
        .iter()
        .map(|s| {
            let mut row = format!("{} | {} | {}", s["id"], s["heading"], s["required"]);
            if let Some(m) = s.get("must_contain") {
                row.push_str(&format!(" | must_contain {m}"));
            }
            if let Some(k) = s.get("kind") {
                row.push_str(&format!(" | kind {k}"));
            }
            row.replace('"', "")
        })
        .collect();
    // spec.md, "Spec types in config": the game preset's mechanic type.
    assert_eq!(
        rows,
        [
            "goal | Player goal | true",
            "feel | Intended feel | true",
            "rules | Rules | true",
            "tuning | Tuning values | true | must_contain table",
            "states | States | true | must_contain mermaid",
            "visuals | Visuals | when_ui",
            "acs | Acceptance criteria | true | kind acceptance_criteria",
            "out_of_scope | Out of scope | true",
        ]
    );
    // `feature` and `bug` still come from `base`.
    assert!(types.contains_key("feature") && types.contains_key("bug"));
    // Godot's commands.
    assert!(
        resolved.config.commands.unwrap()["verify"].starts_with("godot --headless"),
        "game-godot sets its own verify command"
    );
}
