//! `cli` tests for issue #13's `devlore doctor` (AC11, AC13): the built
//! binary on the file-backed fake forge (`DEVLORE_TEST_FAKE_FORGE`), with
//! tokens in a test keychain directory (`DEVLORE_TEST_KEYCHAIN_DIR`), so no
//! real forge, keychain or user config is touched. `PATH` is a scratch
//! directory holding only the programs a test puts there.
//!
//! Both hooks exist only in debug builds.

#![cfg(all(unix, debug_assertions))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use devlore_core::event::{Event, EventKind};
use devlore_forge::fake::FakeHub;
use devlore_forge::{ActorHeader, BranchProtection, Forge, NewComment, NewIssue, Permission};
use serde_json::{Map, Value};

const CONTENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../content");

const SHARED: &str = "\
version: 1
devlore: \">=0.0\"
extends: base
forge: { kind: gitea, url: http://fynix-dev:3000, repo: Fynix/content-planner }
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
";

const PERSONAL: &str = "\
human: { user: david }
roles:
  developer: { agent: claude, via: launcher }
  reviewer: { agent: codex, via: launcher }
  spec-reviewer: { agent: claude, via: subagent }
agents:
  claude: { command: claude -p }
  codex: { command: codex exec }
";

struct Scene {
    dir: tempfile::TempDir,
}

impl Scene {
    fn new() -> Self {
        let scene = Scene {
            dir: tempfile::tempdir().unwrap(),
        };
        for d in [
            scene.root(),
            scene.home(),
            scene.xdg(),
            scene.bin(),
            scene.keychain(),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(scene.root().join(".devlore")).unwrap();
        fs::write(scene.root().join(".devlore/config.yaml"), SHARED).unwrap();
        fs::write(scene.root().join(".devlore/config.local.yaml"), PERSONAL).unwrap();
        // Tokens in the (test) keychain: doctor names the source only.
        for who in ["agent", "reviewer", "human"] {
            fs::write(
                scene.keychain().join(format!("devlore-fynix-{who}@{who}")),
                format!("Tok3n-of-{who}-Zx9Qw"),
            )
            .unwrap();
        }
        scene.program("claude");
        let hub = FakeHub::new();
        hub.put_file("main", ".devlore/config.yaml", SHARED)
            .unwrap();
        hub.set_permission("agent", Permission::Write);
        hub.set_permission("reviewer", Permission::Write);
        hub.set_permission("david", Permission::Admin);
        hub.with_state_file(scene.state()).unwrap();
        scene
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("content-planner")
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }
    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }
    fn keychain(&self) -> PathBuf {
        self.dir.path().join("keychain")
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("forge.json")
    }
    fn hub(&self) -> FakeHub {
        FakeHub::open(self.state()).unwrap()
    }

    /// An executable `name` on the scene's `PATH`.
    fn program(&self, name: &str) {
        let path = self.bin().join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Skill stubs of stub set `version`, as `init` writes them.
    ///
    /// The current set is [`current_stub_set`].
    fn stubs(&self, version: u32) {
        for skill in ["spec", "build", "milestone"] {
            let dir = self.root().join(format!(".agents/skills/devlore-{skill}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                format!(
                    "---\nname: devlore-{skill}\ndescription: \"x\"\n---\n\
                     <!-- devlore:stub v{version} -->\nRun `devlore skill load {skill}`.\n"
                ),
            )
            .unwrap();
        }
    }

    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        for (key, _) in std::env::vars_os() {
            let text = key.to_string_lossy();
            if text.starts_with("DEVLORE_") || text.to_lowercase().ends_with("_proxy") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.root())
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.xdg())
            .env("PATH", self.bin())
            .env("NO_COLOR", "1")
            .env("DEVLORE_TEST_KEYCHAIN_DIR", self.keychain())
            .env("DEVLORE_TEST_FAKE_FORGE", self.state());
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

/// A copy of `content/` with stub set `version`.
fn content_v(dir: &Path, version: u32) -> PathBuf {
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
    let to = dir.join(format!("content-v{version}"));
    copy(Path::new(CONTENT), &to);
    let text = fs::read_to_string(to.join("stubs.txt"))
        .unwrap()
        .replace("version: 1\n", &format!("version: {version}\n"));
    fs::write(to.join("stubs.txt"), text).unwrap();
    to
}

/// A devlore marker of an identity-only kind (`spec_start`), posted by
/// the human's own account.
fn wrong_author_marker() -> NewComment {
    let mut fields = Map::new();
    fields.insert("request_hash".into(), Value::from("1".repeat(64)));
    NewComment::event(
        Event {
            id: "ev_01JAAAAAAAAAAAAAAAAAAAAAAA".into(),
            kind: EventKind::SpecStart,
            fields,
            body: "Typed by hand.".into(),
        },
        ActorHeader::new("spec-author", None, "Spec started"),
    )
}

// [#13-AC11]
#[test]
fn doctor_on_the_broken_setup_prints_every_check_and_exits_1() {
    let scene = Scene::new();
    scene.stubs(1);
    // A set-up forge first: labels, assets branch, protection.
    let setup = scene.run(&["forge", "setup", "--protect"]);
    assert_eq!(
        setup.status.code(),
        Some(0),
        "{}{}",
        stdout(&setup),
        stderr(&setup)
    );
    // Then broken: dependencies off, protection loosened on main, and a
    // marker from the wrong author on an open issue.
    let hub = scene.hub();
    hub.set_issue_dependencies(false);
    let mut loose = hub.login("david").protection_get("main").unwrap().unwrap();
    loose.required_approvals = 0;
    hub.set_protection(loose);
    let agent = hub.login("agent");
    let n = agent
        .issue_create(&NewIssue {
            title: "Export campaign".into(),
            body: "A spec.".into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    let marker = hub
        .login("david")
        .comment_create(n, &wrong_author_marker())
        .unwrap();
    assert_eq!(n, 1);
    // An outdated stub set: the binary's content has v2.
    let v2 = content_v(scene.dir.path(), 2);

    let out = scene
        .devlore()
        .arg("doctor")
        .env("DEVLORE_CONTENT_DIR", &v2)
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out).replace(env!("CARGO_PKG_VERSION"), "<version>");
    insta::assert_snapshot!(
        "doctor_broken_setup",
        format!("$ devlore doctor\n{text}$ echo $?\n1\n")
    );
    for line in [
        "Stubs       ! stub set v2 available, project has v1: run `devlore init --refresh`",
        "Tokens      ✓ agent (keychain)   ✓ reviewer (keychain)   ✓ human (keychain)",
        "✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies",
        "! main: forge lets agents merge without a human's approval, config says human; 0 \
         required approvals, config needs 1. Run `devlore forge protect`",
        "✗ codex: `codex` not on PATH (roles.reviewer.agent)",
        "Launcher    local  (orca CLI not on PATH)",
        "Presence    none   (orca CLI not on PATH)",
    ] {
        assert!(text.contains(line), "missing `{line}` in:\n{text}");
    }
    let events = format!(
        "Events      ! #1: comment {} (spec_start) from david: agent event from `david`, which is \
         not a devlore identity; ignored",
        marker.id
    );
    assert!(text.contains(&events), "missing `{events}` in:\n{text}");
    // No token, not even a piece of one.
    assert!(!text.contains("Tok3n") && !text.contains("Zx9Qw"), "{text}");
}

// [#13-AC13]
#[test]
fn doctor_with_launcher_auto_and_no_orca_picks_local_and_none() {
    let scene = Scene::new();
    scene.stubs(current_stub_set());
    let out = scene.run(&["doctor"]);
    let text = stdout(&out);
    assert!(
        text.contains("Launcher    local  (orca CLI not on PATH)\n"),
        "{text}"
    );
    assert!(
        text.contains("Presence    none   (orca CLI not on PATH)\n"),
        "{text}"
    );

    // An `orca` that exits 0 but doesn't answer `{"ok": true}`: not
    // running (issue #15).
    scene.program("orca");
    let text = stdout(&scene.run(&["doctor"]));
    assert!(
        text.contains("Launcher    local  (orca app not running)\n"),
        "{text}"
    );
    // One whose app answers: `auto` picks Orca.
    let orca = scene.bin().join("orca");
    fs::write(&orca, "#!/bin/sh\necho '{\"ok\":true}'\n").unwrap();
    fs::set_permissions(&orca, fs::Permissions::from_mode(0o755)).unwrap();
    let text = stdout(&scene.run(&["doctor"]));
    assert!(
        text.contains("Launcher    orca   (orca app answered)\n"),
        "{text}"
    );
    assert!(
        text.contains("Presence    orca   (orca app answered)\n"),
        "{text}"
    );
}

#[test]
fn doctor_with_everything_set_up_exits_0() {
    let scene = Scene::new();
    scene.stubs(current_stub_set());
    scene.program("codex");
    let setup = scene.run(&["forge", "setup", "--protect"]);
    assert_eq!(setup.status.code(), Some(0), "{}", stdout(&setup));
    let out = scene.run(&["doctor"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stdout(&out).ends_with("All checks passed.\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn doctor_says_which_token_is_missing_without_printing_any() {
    let scene = Scene::new();
    scene.stubs(current_stub_set());
    fs::remove_file(scene.keychain().join("devlore-fynix-reviewer@reviewer")).unwrap();
    let out = scene.run(&["doctor"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("✗ reviewer: no token: run devlore auth set reviewer"),
        "{}",
        stdout(&out)
    );
    let _ = BranchProtection::none("x");
    let _ = scene.hub().login("x").whoami();
}

/// The bundled stub set's version (`content/stubs.txt`).
fn current_stub_set() -> u32 {
    include_str!("../../../content/stubs.txt")
        .lines()
        .find_map(|l| l.strip_prefix("version: "))
        .and_then(|v| v.trim().parse().ok())
        .expect("content/stubs.txt has a version")
}
