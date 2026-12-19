//! `cli` tests for issue #8's config commands: the built binary run as a
//! subprocess against fixture projects in a temporary directory.

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/config"
);

fn fixture(rel: &str) -> String {
    fs::read_to_string(Path::new(FIXTURES).join(rel)).unwrap()
}

/// A project checkout and a home directory, both empty to start with.
struct Scene {
    dir: tempfile::TempDir,
}

impl Scene {
    fn new() -> Self {
        let scene = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(scene.project().join(".devlore")).unwrap();
        fs::create_dir_all(scene.home()).unwrap();
        scene
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn write(&self, path: PathBuf, text: &str) -> &Self {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        self
    }

    /// Writes `rel` under the project root.
    fn project_file(&self, rel: &str, text: &str) -> &Self {
        self.write(self.project().join(rel), text)
    }

    /// Writes the user config file under `$HOME`.
    fn user_file(&self, text: &str) -> &Self {
        self.write(self.home().join(".config/devlore/config.yaml"), text)
    }

    /// The content-planner data scenario plus the Personal override scenario.
    fn content_planner(self) -> Self {
        self.project_file(
            ".devlore/config.yaml",
            &fixture("valid/content-planner.yaml"),
        )
        .user_file(&fixture("valid/personal-override.yaml"));
        self
    }

    /// `devlore` run in the project, with `$HOME` in the scene and no config
    /// from the real environment.
    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        cmd.env("PATH", no_orca::path());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("DEVLORE_") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.project())
            .env("HOME", self.home())
            .env_remove("XDG_CONFIG_HOME")
            .env("NO_COLOR", "1");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.devlore().args(args).output().unwrap()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

/// The line of `text` that starts with `prefix`.
fn line<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting {prefix:?} in:\n{text}"))
}

/// `key: value   # origin`, with the padding collapsed.
fn squeeze(line: &str) -> String {
    match line.split_once("  ") {
        Some((left, right)) => format!("{left}  {}", right.trim_start()),
        None => line.to_string(),
    }
}

// [#8-AC11]
#[test]
fn show_resolved_origin_names_every_values_layer() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&[
        "config",
        "show",
        "--resolved",
        "--origin",
        "--set",
        "launcher=local",
    ]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);

    // The lines from the Visuals, with `extends: base` in place of
    // `webapp-nuxt` (stage 3 bundles that preset).
    for want in [
        "version: 1  # project (.devlore/config.yaml:1)",
        "extends: base  # project (.devlore/config.yaml:2)",
        "forge.kind: gitea  # project (.devlore/config.yaml:6)",
        "forge.url: http://fynix-dev:3000  # project (.devlore/config.yaml:7)",
        "forge.repo: Fynix/content-planner  # project (.devlore/config.yaml:8)",
        "merge.method: squash  # preset base",
        "merge.rules[0].target: milestone/*  # preset base",
        "merge.rules[0].merger: agent  # preset base",
        "roles.reviewer.agent: codex  # user (~/.config/devlore/config.yaml:3)",
        "roles.reviewer.via: launcher  # user (~/.config/devlore/config.yaml:3)",
        "launcher: local  # flag (--set)",
    ] {
        let key = want.split(':').next().unwrap();
        assert_eq!(squeeze(line(&text, &format!("{key}:"))), want);
    }
    // Every line is a leaf with an origin.
    for l in text.lines() {
        assert!(l.contains(": ") && l.contains("  # "), "{l:?}");
    }
    insta::assert_snapshot!("show_resolved_origin", text);
}

// [#8-AC11]
#[test]
fn show_prints_yaml_with_origins() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&["config", "show", "--origin"]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    insta::assert_snapshot!("show_origin_yaml", stdout(&out));

    let plain = stdout(&scene.run(&["config", "show"]));
    assert!(!plain.contains("  # "), "{plain}");
    assert!(plain.starts_with("version: 1\nextends: base\n"), "{plain}");
}

// [#8-AC13]
#[test]
fn get_prints_a_scalar_raw() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&["config", "get", "merge.method"]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "squash\n");
}

// [#8-AC13]
#[test]
fn get_prints_a_list_as_json() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&["config", "get", "spec.ac.levels"]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "[\"unit\",\"route\",\"story\",\"qa\"]\n");
}

// [#8-AC13]
#[test]
fn get_missing_key_exits_1() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&["config", "get", "nope.nothing"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert_eq!(
        stderr(&out),
        "error: no key `nope.nothing` in the resolved config\n"
    );
}

// [#8-AC13]
#[test]
fn get_outputs_match_the_visuals() {
    let scene = Scene::new().content_planner();
    let mut session = String::new();
    for key in ["merge.method", "spec.ac.levels", "nope.nothing"] {
        let out = scene.run(&["config", "get", key]);
        session.push_str(&format!(
            "$ devlore config get {key}\n{}{}$ echo $?\n{}\n",
            stdout(&out),
            stderr(&out),
            out.status.code().unwrap()
        ));
    }
    insta::assert_snapshot!("get_session", session);
}

const ENV_VAR: &str = "DEVLORE_CONFIG__ROLES__REVIEWER__AGENT";

// [#8-AC15]
#[test]
fn env_var_sets_a_key() {
    let scene = Scene::new();
    scene.project_file(
        ".devlore/config.yaml",
        &fixture("valid/content-planner.yaml"),
    );
    let out = scene
        .devlore()
        .env(ENV_VAR, "codex")
        .args(["config", "get", "roles.reviewer.agent"])
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "codex\n");
    insta::assert_snapshot!("env_get_roles_reviewer_agent", stdout(&out));
}

// [#8-AC15]
#[test]
fn show_origin_names_the_env_var() {
    // Over the Personal override, which sets the same key in the user file.
    let scene = Scene::new().content_planner();
    let run = |args: &[&str]| {
        scene
            .devlore()
            .env(ENV_VAR, "gemini")
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["config", "show", "--origin"]);
    assert_eq!(stderr(&out), "");
    let text = stdout(&out);
    insta::assert_snapshot!("env_show_origin", text);
    let roles = text.split("\nroles:\n").nth(1).unwrap();
    let reviewer = roles.split("\n  reviewer:\n").nth(1).unwrap();
    assert_eq!(
        squeeze(reviewer.lines().next().unwrap().trim_start()),
        format!("agent: gemini  # env ({ENV_VAR})")
    );

    let out = run(&["config", "show", "--resolved", "--origin"]);
    assert_eq!(
        squeeze(line(&stdout(&out), "roles.reviewer.agent:")),
        format!("roles.reviewer.agent: gemini  # env ({ENV_VAR})")
    );
}

#[test]
fn loosening_attempt_fails_as_in_the_visuals() {
    let scene = Scene::new();
    scene
        .project_file(
            ".devlore/config.yaml",
            &fixture("valid/content-planner.yaml"),
        )
        .user_file(&fixture("scenarios/loosening-attempt.yaml"));
    let out = scene.run(&["config", "show"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert_eq!(
        stderr(&out),
        "error: shared key `merge.rules` can't be set in the user layer
  --> ~/.config/devlore/config.yaml:7:1
   |
 7 | merge:
   | ^^^^^ shared keys are team policy: set them in .devlore/config.yaml
"
    );
}

#[test]
fn validate_reports_a_typo_as_in_the_visuals() {
    let scene = Scene::new();
    scene.project_file(
        ".devlore/config.yaml",
        &fixture("invalid/unknown-nested-key.yaml"),
    );
    let out = scene.run(&["config", "validate"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert_eq!(
        stderr(&out),
        "error: unknown key `forge.repos`
  --> .devlore/config.yaml:8:3
   |
 8 |   repos: Fynix/content-planner
   |   ^^^^^ did you mean `repo`?
"
    );
}

#[test]
fn validate_accepts_a_valid_config() {
    let scene = Scene::new().content_planner();
    let out = scene.run(&["config", "validate"]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "config is valid\n");
}

#[test]
fn extends_cycle_between_local_presets() {
    let scene = Scene::new();
    scene
        .project_file(".devlore/config.yaml", "extends: ./a.yaml\n")
        .project_file(".devlore/a.yaml", "extends: ./b.yaml\n")
        .project_file(".devlore/b.yaml", "extends: ./a.yaml\n");
    let out = scene.run(&["config", "validate"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: extends cycle: .devlore/config.yaml -> a.yaml -> b.yaml -> a.yaml\n"
    );
}

#[test]
fn studio_preset_is_read_relative_to_the_project_file() {
    let scene = Scene::new();
    scene
        .project_file(
            ".devlore/config.yaml",
            &fixture("valid/studio-project.yaml"),
        )
        .project_file(
            ".devlore/presets/studio.yaml",
            &fixture("valid/studio-preset.yaml"),
        );
    // From a subdirectory: the project root is found above it.
    fs::create_dir_all(scene.project().join("src/deep")).unwrap();
    let out = scene
        .devlore()
        .current_dir(scene.project().join("src/deep"))
        .args(["config", "show", "--resolved", "--origin"])
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    let text = stdout(&out);
    assert_eq!(
        squeeze(line(&text, "commands.install:")),
        "commands.install: pnpm i  # preset (.devlore/presets/studio.yaml:5)"
    );
    assert_eq!(
        squeeze(line(&text, "commands.verify:")),
        "commands.verify: pnpm check  # project (.devlore/config.yaml:5)"
    );
    assert_eq!(
        squeeze(line(&text, "merge.method:")),
        "merge.method: squash  # preset base"
    );
}

#[test]
fn xdg_config_home_locates_the_user_file() {
    let scene = Scene::new();
    let xdg = scene.dir.path().join("xdg");
    scene.write(xdg.join("devlore/config.yaml"), "launcher: orca\n");
    let out = scene
        .devlore()
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["config", "show", "--resolved", "--origin"])
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    let want = format!(
        "launcher: orca  # user ({}:1)",
        xdg.join("devlore/config.yaml").display()
    );
    assert_eq!(squeeze(line(&stdout(&out), "launcher:")), want);
}

#[test]
fn unknown_bundled_preset_is_an_error() {
    let scene = Scene::new();
    scene.project_file(".devlore/config.yaml", "extends: no-such-preset\n");
    let out = scene.run(&["config", "validate"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).starts_with(
            "error: can't load preset `no-such-preset`: no bundled preset with that name\n"
        ),
        "{}",
        stderr(&out)
    );
}

#[test]
fn schema_prints_the_generated_json_schema() {
    let scene = Scene::new();
    let out = scene.run(&["config", "schema"]);
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(0));
    let printed: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(printed, devlore_core::config::json_schema::json_schema());
}
