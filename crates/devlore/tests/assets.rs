//! `contract` tests for issue #15's `asset put` and `asset get` (AC6, AC7):
//! in-process against the fake forge, as the agent, for a GitHub and a
//! Gitea project; and the git push of a file over the contents API's
//! limit, against a local bare repository.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use devlore::Output;
use devlore::asset_cmd::{self, PushTarget};
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore_core::assets::CONTENTS_LIMIT;
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{BranchStart, Forge};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);

/// A PNG's first bytes: not UTF-8, so the fake must keep bytes.
const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0x00, 0xfe,
];

const GITHUB: &str = "forge: { kind: github, repo: acme/app }\n";
const GITEA: &str =
    "forge: { kind: gitea, url: \"http://fynix-dev:3000\", repo: Fynix/content-planner }\n";

fn config(forge: &str, extra: &str) -> Config {
    let text = format!(
        "version: 1\nextends: base\n{forge}identities:\n  agent: {{ user: agent }}\n  reviewer: {{ user: reviewer }}\n{extra}"
    );
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: "p".into(),
            text,
        }),
        ..Inputs::default()
    };
    match config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled) {
        Ok(r) => r.config,
        Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
        Err(Failure::Silent) => panic!("config failed"),
    }
}

/// The fake forge with `main` and the orphan assets branch.
fn hub() -> (FakeHub, FakeForge) {
    let hub = FakeHub::new();
    let agent = hub.login("agent");
    agent
        .branch_create(
            "devlore-assets",
            &BranchStart::Orphan {
                files: vec![("README.md".into(), b"Assets.\n".to_vec())],
                message: "assets".into(),
            },
        )
        .unwrap();
    (hub, agent)
}

fn no_push(_: &str, _: &str, _: &str, _: &Path) -> Result<String, String> {
    panic!("a small file never goes by git push")
}

fn ok(r: Result<Output, Failure>) -> Output {
    match r {
        Ok(o) => o,
        Err(Failure::Message(m) | Failure::Rendered(m)) => panic!("failed: {m}"),
        Err(Failure::Silent) => panic!("failed"),
    }
}

fn err(r: Result<Output, Failure>) -> String {
    match r {
        Ok(o) => panic!("should have failed: {o:?}"),
        Err(Failure::Message(m) | Failure::Rendered(m)) => m,
        Err(Failure::Silent) => String::new(),
    }
}

fn shot(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

// [#15-AC6]
#[test]
fn asset_put_writes_to_the_assets_branch_and_prints_each_forges_link() {
    let dir = tempfile::tempdir().unwrap();
    let file = shot(dir.path(), "shot.png", PNG);
    for (forge, link) in [
        (
            GITHUB,
            "https://github.com/acme/app/blob/devlore-assets/issues/42/designer/shot.png?raw=true",
        ),
        (
            GITEA,
            "http://fynix-dev:3000/Fynix/content-planner/raw/branch/devlore-assets/issues/42/designer/shot.png",
        ),
    ] {
        let (hub, agent) = hub();
        let main_before = agent.branch_get("main").unwrap().unwrap().sha;
        let out = ok(asset_cmd::put(
            &agent,
            &config(forge, ""),
            42,
            &file,
            "designer",
            CONTENTS_LIMIT,
            &no_push,
        ));
        assert_eq!(
            out.stdout,
            format!("Uploaded issues/42/designer/shot.png to devlore-assets\n![shot]({link})\n")
        );
        // The bytes, as they were, on the assets branch only.
        assert_eq!(
            hub.file_bytes("devlore-assets", "issues/42/designer/shot.png")
                .as_deref(),
            Some(PNG)
        );
        assert_eq!(hub.file_bytes("main", "issues/42/designer/shot.png"), None);
        assert_eq!(agent.branch_get("main").unwrap().unwrap().sha, main_before);

        // And `asset get` reads it back through the API, for this link only.
        let out_dir = tempfile::tempdir().unwrap();
        ok(asset_cmd::get(
            &agent,
            &config(forge, ""),
            link,
            None,
            out_dir.path(),
        ));
        assert_eq!(fs::read(out_dir.path().join("shot.png")).unwrap(), PNG);
    }
}

// [#15-AC7]
#[test]
fn a_taken_name_gets_a_numbered_suffix_and_the_first_file_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, agent) = hub();
    let cfg = config(GITHUB, "");
    let first = shot(dir.path(), "shot.png", PNG);
    ok(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &first,
        "designer",
        CONTENTS_LIMIT,
        &no_push,
    ));
    let second_dir = tempfile::tempdir().unwrap();
    let second = shot(second_dir.path(), "shot.png", b"second version");
    let out = ok(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &second,
        "designer",
        CONTENTS_LIMIT,
        &no_push,
    ));
    assert_eq!(
        out.stdout,
        "Uploaded issues/42/designer/shot-2.png to devlore-assets\n\
         ![shot-2](https://github.com/acme/app/blob/devlore-assets/issues/42/designer/shot-2.png?raw=true)\n"
    );
    assert_eq!(
        hub.file_bytes("devlore-assets", "issues/42/designer/shot.png")
            .as_deref(),
        Some(PNG)
    );
    assert_eq!(
        hub.file_bytes("devlore-assets", "issues/42/designer/shot-2.png")
            .as_deref(),
        Some(&b"second version"[..])
    );
    let third = ok(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &second,
        "designer",
        CONTENTS_LIMIT,
        &no_push,
    ));
    assert!(third.stdout.contains("shot-3.png"), "{}", third.stdout);
}

#[test]
fn asset_put_refuses_a_bad_role_or_name_and_any_branch_but_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, agent) = hub();
    let file = shot(dir.path(), "shot.png", PNG);
    let cfg = config(GITHUB, "");
    for role in ["../x", "Designer", "-x", "a/b"] {
        let e = err(asset_cmd::put(
            &agent,
            &cfg,
            42,
            &file,
            role,
            CONTENTS_LIMIT,
            &no_push,
        ));
        assert!(e.contains("--role"), "{e}");
    }
    let dashed = shot(dir.path(), "-rf.png", PNG);
    let e = err(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &dashed,
        "qa",
        CONTENTS_LIMIT,
        &no_push,
    ));
    assert!(e.contains("starts with `-`"), "{e}");
    // An assets branch that is a work or policy branch: nothing written.
    let main_before = agent.branch_get("main").unwrap().unwrap().sha;
    for branch in ["main", "milestone/v1", "task/1-x", "spec/9"] {
        let cfg = config(GITHUB, &format!("assets: {{ branch: \"{branch}\" }}\n"));
        let e = err(asset_cmd::put(
            &agent,
            &cfg,
            42,
            &file,
            "qa",
            CONTENTS_LIMIT,
            &no_push,
        ));
        assert!(e.contains("refused"), "{branch}: {e}");
    }
    assert_eq!(agent.branch_get("main").unwrap().unwrap().sha, main_before);
    assert_eq!(hub.file_bytes("main", "issues/42/qa/shot.png"), None);
}

#[test]
fn asset_get_refuses_links_outside_the_assets_branch_before_any_request() {
    let (_hub, agent) = hub();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(GITHUB, "");
    for url in [
        "https://evil.test/acme/app/blob/devlore-assets/issues/1/qa/x.png?raw=true",
        "https://github.com/acme/app/blob/main/.devlore/config.yaml?raw=true",
        "https://github.com/acme/app/blob/devlore-assets/issues/1/../../x?raw=true",
    ] {
        let e = err(asset_cmd::get(&agent, &cfg, url, None, dir.path()));
        assert!(e.contains("refused"), "{url}: {e}");
    }
}

// ---------------------------------------------------------------------------
// Large files: git push

/// git with no `GIT_*` from the caller, no user or system config, no
/// signing.
fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A bare "forge" repository with `main` and the orphan assets branch.
fn bare_remote(dir: &Path) -> (PathBuf, String, String) {
    let remote = dir.join("remote.git");
    git(
        dir,
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "main",
            &remote.to_string_lossy(),
        ],
    );
    let work = dir.join("work");
    git(
        dir,
        &["init", "--quiet", "-b", "main", &work.to_string_lossy()],
    );
    fs::write(work.join("README.md"), "app\n").unwrap();
    git(&work, &["add", "."]);
    git(
        &work,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "init",
        ],
    );
    git(&work, &["switch", "--quiet", "--orphan", "devlore-assets"]);
    fs::write(work.join("README.md"), "Assets.\n").unwrap();
    git(&work, &["add", "."]);
    git(
        &work,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "assets",
        ],
    );
    let url = remote.to_string_lossy().into_owned();
    git(&work, &["push", "--quiet", &url, "main", "devlore-assets"]);
    let main = git(&remote, &["rev-parse", "main"]);
    let assets = git(&remote, &["rev-parse", "devlore-assets"]);
    (remote, main, assets)
}

#[test]
fn a_large_file_is_pushed_as_one_fast_forward_commit_on_the_assets_branch_only() {
    let dir = tempfile::tempdir().unwrap();
    let (remote, main, tip) = bare_remote(dir.path());
    let target = PushTarget {
        url: remote.to_string_lossy().into_owned(),
        auth: None,
    };
    let video = shot(dir.path(), "demo.mp4", &[7u8; 4096]);
    let (hub, agent) = hub();
    let push = |branch: &str, d: &str, name: &str, file: &Path| {
        asset_cmd::git_push_large(&target, branch, d, name, file)
    };
    // A limit of 1 KB sends this 4 KB file by git push.
    let out = ok(asset_cmd::put(
        &agent,
        &config(GITHUB, ""),
        42,
        &video,
        "qa",
        1024,
        &push,
    ));
    assert_eq!(
        out.stdout.lines().next().unwrap(),
        "Uploaded issues/42/qa/demo.mp4 to devlore-assets (git push)"
    );
    // Nothing went through the contents API.
    assert_eq!(
        hub.file_bytes("devlore-assets", "issues/42/qa/demo.mp4"),
        None
    );
    let new_tip = git(&remote, &["rev-parse", "devlore-assets"]);
    assert_eq!(git(&remote, &["rev-parse", &format!("{new_tip}^")]), tip);
    assert_eq!(
        git(
            &remote,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", &new_tip]
        ),
        "issues/42/qa/demo.mp4"
    );
    assert_eq!(
        git(
            &remote,
            &[
                "cat-file",
                "-s",
                &format!("{new_tip}:issues/42/qa/demo.mp4")
            ]
        ),
        "4096"
    );
    assert_eq!(git(&remote, &["rev-parse", "main"]), main, "main untouched");
    // The same name again gets a suffix; the first stays.
    let again = asset_cmd::git_push_large(
        &target,
        "devlore-assets",
        "issues/42/qa",
        "demo.mp4",
        &video,
    )
    .unwrap();
    assert_eq!(again, "issues/42/qa/demo-2.mp4");
    let after = git(&remote, &["rev-parse", "devlore-assets"]);
    assert_eq!(git(&remote, &["rev-parse", &format!("{after}^")]), new_tip);
}

#[test]
fn the_push_target_is_the_configured_repository_with_the_token_in_a_header_only() {
    let cfg = config(GITEA, "");
    let target = asset_cmd::push_target(&cfg, "agent", "s3cret-Tok").unwrap();
    assert_eq!(
        target.url,
        "http://fynix-dev:3000/Fynix/content-planner.git"
    );
    assert!(!target.url.contains("s3cret"));
    assert!(
        target
            .auth
            .as_deref()
            .unwrap()
            .starts_with("Authorization: Basic ")
    );
    assert!(!format!("{target:?}").contains("s3cret"));
    let gh = asset_cmd::push_target(&config(GITHUB, ""), "bot", "t").unwrap();
    assert_eq!(gh.url, "https://github.com/acme/app.git");
}

#[test]
fn a_large_file_named_by_a_relative_path_is_pushed() {
    let dir = tempfile::tempdir().unwrap();
    let (remote, _, tip) = bare_remote(dir.path());
    let target = PushTarget {
        url: remote.to_string_lossy().into_owned(),
        auth: None,
    };
    // A file named relative to this process's working directory, as
    // `devlore asset put 42 walkthrough.mp4` names it.
    let cwd = std::env::current_dir().unwrap();
    let here = tempfile::tempdir_in(&cwd).unwrap();
    fs::write(here.path().join("walkthrough.mp4"), [9u8; 2048]).unwrap();
    let relative = here
        .path()
        .strip_prefix(&cwd)
        .unwrap()
        .join("walkthrough.mp4");
    assert!(relative.is_relative());
    let path = asset_cmd::git_push_large(
        &target,
        "devlore-assets",
        "issues/42/qa",
        "walkthrough.mp4",
        &relative,
    )
    .unwrap();
    assert_eq!(path, "issues/42/qa/walkthrough.mp4");
    let new_tip = git(&remote, &["rev-parse", "devlore-assets"]);
    assert_eq!(git(&remote, &["rev-parse", &format!("{new_tip}^")]), tip);
    assert_eq!(
        git(&remote, &["cat-file", "-s", &format!("{new_tip}:{path}")]),
        "2048"
    );
}

#[test]
fn asset_put_refuses_a_symbolic_link_and_anything_but_a_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, agent) = hub();
    let cfg = config(GITHUB, "");
    let real = shot(dir.path(), "real.png", PNG);
    let link = dir.path().join("link.png");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let e = err(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &link,
        "qa",
        CONTENTS_LIMIT,
        &no_push,
    ));
    assert!(e.contains("symbolic link"), "{e}");
    let sub = dir.path().join("dir.png");
    fs::create_dir(&sub).unwrap();
    let e = err(asset_cmd::put(
        &agent,
        &cfg,
        42,
        &sub,
        "qa",
        CONTENTS_LIMIT,
        &no_push,
    ));
    assert!(e.contains("not a regular file"), "{e}");
    assert_eq!(
        hub.file_bytes("devlore-assets", "issues/42/qa/link.png"),
        None
    );
}
