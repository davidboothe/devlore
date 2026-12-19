//! `cli` tests for issue #15: `devlore ac coverage` (AC9) and `devlore
//! config diff --since` (AC11), the built binary run as a subprocess in a
//! scratch project, with the fake forge in a state file
//! (`DEVLORE_TEST_FAKE_FORGE`, debug builds only) and no user config.

#![cfg(all(unix, debug_assertions))]

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use devlore_core::config::{FileInput, Inputs};
use devlore_core::spec::Spec;
use devlore_core::spec::model::spec_type;
use devlore_core::spec::render::render;
use devlore_forge::fake::FakeHub;
use devlore_forge::{Forge, NewIssue};
use serde_json::json;

const CONTENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../content");
const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);
const DEFAULTS: &str = include_str!("../../devlore-core/src/config/defaults.yaml");

const PROJECT: &str = "\
version: 1
extends: webapp
forge: { kind: github, repo: acme/app }
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
";

struct Scene {
    dir: tempfile::TempDir,
}

impl Scene {
    fn new(project: &str) -> Self {
        let s = Scene {
            dir: tempfile::tempdir().unwrap(),
        };
        for d in [s.root(), s.home(), s.xdg(), s.keychain()] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(s.root().join(".devlore")).unwrap();
        fs::write(s.root().join(".devlore/config.yaml"), project).unwrap();
        s
    }
    fn root(&self) -> PathBuf {
        self.dir.path().join("app")
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }
    fn keychain(&self) -> PathBuf {
        self.dir.path().join("keychain")
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("forge.json")
    }

    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        cmd.env("PATH", no_orca::path());
        for (key, _) in std::env::vars_os() {
            let text = key.to_string_lossy();
            if text.starts_with("DEVLORE_")
                || text.starts_with("GIT_")
                || text.to_lowercase().ends_with("_proxy")
            {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.root())
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.xdg())
            .env("XDG_CACHE_HOME", self.dir.path().join("cache"))
            .env("NO_COLOR", "1")
            .env("DEVLORE_TEST_KEYCHAIN_DIR", self.keychain())
            .env("DEVLORE_TEST_FAKE_FORGE", self.state());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.devlore().args(args).output().unwrap()
    }

    fn git(&self, args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C").arg(self.root()).args(args);
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(k);
            }
        }
        let out = cmd
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// `n` lines, with `tag` on line `at` (1-based).
fn lines_with(n: usize, at: usize, tag: &str) -> String {
    (1..=n)
        .map(|i| {
            if i == at {
                format!("  // {tag}\n")
            } else {
                format!("  line {i}\n")
            }
        })
        .collect()
}

// [#15-AC9]
#[test]
fn ac_coverage_prints_each_ac_with_its_tests_and_warns_about_the_missing_one() {
    let scene = Scene::new(PROJECT);
    // The Coverage repo: tests tagged [#42-AC1] to [#42-AC3], one
    // [#142-AC1], none for AC4; AC5 is QA's.
    scene.git(&["init", "--quiet", "-b", "main"]);
    let mut export = lines_with(40, 12, "[#42-AC1]");
    export = export
        .lines()
        .enumerate()
        .map(|(i, l)| {
            if i + 1 == 31 {
                "  // [#42-AC2]\n".to_string()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    scene.write("app/export.test.ts", &export);
    scene.write("server/api/export.test.ts", &lines_with(10, 8, "[#42-AC3]"));
    scene.write(
        "app/import.test.ts",
        &lines_with(5, 2, "[#142-AC1] [#42-AC10]"),
    );
    scene.git(&["add", "."]);
    // Not tracked by git: not searched.
    scene.write("scratch/notes.ts", "// [#42-AC4]\n");

    // Issue 42's spec, AC1 to AC5.
    let config = devlore::config_cmd::resolve_inputs(
        &Inputs {
            project: Some(FileInput {
                path: ".devlore/config.yaml".into(),
                id: "p".into(),
                text: PROJECT.into(),
            }),
            ..Inputs::default()
        },
        Path::new(FIXTURES),
        devlore::content::Source::Bundled,
    )
    .unwrap_or_else(|_| panic!("config"))
    .config;
    let mut spec: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(Path::new(FIXTURES).join("export-campaign.json")).unwrap(),
    )
    .unwrap();
    let ac = |id: u64, level: &str| {
        json!({ "id": id, "level": level, "given": "a campaign", "when": "it is exported",
                "then": format!("outcome {id}") })
    };
    spec["acs"] = json!([
        ac(1, "unit"),
        ac(2, "unit"),
        ac(3, "route"),
        ac(4, "story"),
        ac(5, "qa")
    ]);
    let spec: Spec = serde_json::from_value(spec).unwrap();
    let body = render(
        &spec,
        spec_type(&config, "feature").unwrap(),
        Some("Export."),
    );
    let hub = FakeHub::new();
    let agent = hub.login("agent");
    for i in 1..=42 {
        agent
            .issue_create(&NewIssue {
                title: format!("Issue {i}"),
                body: if i == 42 { body.clone() } else { String::new() },
                ..NewIssue::default()
            })
            .unwrap();
    }
    hub.with_state_file(scene.state()).unwrap();

    let out = scene.run(&["ac", "coverage", "42"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let table = stdout(&out);
    assert_eq!(
        table,
        "\
AC    LEVEL  TESTS
AC1   unit   app/export.test.ts:12  [#42-AC1]
AC2   unit   app/export.test.ts:31  [#42-AC2]
AC3   route  server/api/export.test.ts:8  [#42-AC3]
AC4   story  -
AC5   qa     (qa level: checked by the QA role, not by tests)
4 of 5 covered · 1 missing: AC4
"
    );
    insta::assert_snapshot!("ac_coverage_42", table);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("warning: no test carries AC4"),
        "{out:?}"
    );
}

/// A copy of `content/` where the `webapp` preset gained a `risks` section
/// since release 0.5.0, whose snapshot is the real `base` and `webapp`
/// and defaults with `fix_check_limit: 1`.
fn content_with_a_0_5_0_snapshot(dir: &Path) -> PathBuf {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &to.join(e.file_name()));
            } else {
                fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
    }
    let content = dir.join("content");
    copy(Path::new(CONTENT), &content);
    let presets = Path::new(CONTENT).join("presets");
    let snap = content.join("releases/0.5.0");
    fs::create_dir_all(snap.join("presets")).unwrap();
    for p in ["base", "webapp"] {
        fs::copy(
            presets.join(format!("{p}.yaml")),
            snap.join(format!("presets/{p}.yaml")),
        )
        .unwrap();
    }
    fs::write(
        snap.join("defaults.yaml"),
        DEFAULTS.replace("fix_check_limit: 2", "fix_check_limit: 1"),
    )
    .unwrap();
    // This binary's webapp: base's feature sections, and Risks.
    let base = fs::read_to_string(presets.join("base.yaml")).unwrap();
    let feature: String = base
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("feature:"))
        .skip(1)
        .take_while(|l| l.trim_start().starts_with("- {") || l.trim_start() == "sections:")
        .map(|l| format!("{l}\n"))
        .collect();
    let webapp = fs::read_to_string(presets.join("webapp.yaml")).unwrap();
    fs::write(
        content.join("presets/webapp.yaml"),
        format!(
            "{webapp}\nspec:\n  types:\n    feature:\n{feature}        - {{ id: risks, heading: Risks, required: false }}\n"
        ),
    )
    .unwrap();
    content
}

// [#15-AC11]
#[test]
fn config_diff_since_lists_what_the_bundled_presets_and_defaults_changed() {
    let scene = Scene::new(PROJECT);
    let content = content_with_a_0_5_0_snapshot(scene.dir.path());
    let out = scene
        .devlore()
        .args(["config", "diff", "--since", "0.5.0"])
        .env("DEVLORE_CONTENT_DIR", &content)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    assert_eq!(
        text,
        "\
spec.types.feature.sections      + { id: risks, heading: Risks, required: false }   (preset webapp)
workflow.review.fix_check_limit  1 → 2                                              (built-in default)
No changes from your project, user or local files.
"
    );
    insta::assert_snapshot!("config_diff_since_0_5_0", text);

    // A project that sets a changed key is told its own value wins.
    fs::write(
        scene.root().join(".devlore/config.yaml"),
        format!("{PROJECT}workflow:\n  review:\n    fix_check_limit: 4\n"),
    )
    .unwrap();
    let out = scene
        .devlore()
        .args(["config", "diff", "--since", "v0.5.0"])
        .env("DEVLORE_CONTENT_DIR", &content)
        .output()
        .unwrap();
    let text = stdout(&out);
    assert!(
        text.ends_with(
            "workflow.review.fix_check_limit is set by project (.devlore/config.yaml:9): that \
             value wins, so the change above doesn't reach you.\n"
        ),
        "{text}"
    );

    // A release it has no snapshot of.
    let out = scene
        .devlore()
        .args(["config", "diff", "--since", "0.4.0"])
        .env("DEVLORE_CONTENT_DIR", &content)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("it knows 0.5.0"),
        "{out:?}"
    );
}

#[test]
fn config_migrate_with_nothing_older_changes_nothing() {
    let scene = Scene::new(PROJECT);
    let out = scene.run(&["config", "migrate"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(stdout(&out).starts_with("Nothing to migrate"), "{out:?}");
    assert_eq!(
        fs::read_to_string(scene.root().join(".devlore/config.yaml")).unwrap(),
        PROJECT
    );
    // An older version this binary has no migration for is an error, and
    // the file stays as it was.
    let old = PROJECT.replace("version: 1", "version: 0");
    fs::write(scene.root().join(".devlore/config.yaml"), &old).unwrap();
    let out = scene.run(&["config", "migrate"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no migration from schema version 0"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(scene.root().join(".devlore/config.yaml")).unwrap(),
        old
    );
}
