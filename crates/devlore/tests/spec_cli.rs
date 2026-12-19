//! `cli` tests for issue #10: `devlore skill load`, `devlore role show` and
//! `devlore spec hash`, the built binary run as a subprocess in a scratch
//! project. `spec hash` talks to a stub Gitea on a local port.

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Output;

use assert_cmd::Command;
use devlore_core::hash::body_hash;

const SPEC_SKILL: &str = include_str!("../../../content/skills/spec/SKILL.md");
const SPEC_REVIEWER: &str = include_str!("../../../content/roles/spec-reviewer.md");
const EXPORT_CAMPAIGN_BODY: &str =
    include_str!("../../devlore-core/tests/fixtures/spec/export-campaign.body.md");

/// The project's own addition to the spec reviewer role.
const PROJECT_ROLE: &str = "## In this project\n\nRun `pnpm check` before you submit a review.\n";

/// A scratch project with a home directory of its own.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new(config: &str) -> Self {
        let project = Project {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(project.root().join(".devlore/roles")).unwrap();
        fs::create_dir_all(project.home()).unwrap();
        fs::write(project.root().join(".devlore/config.yaml"), config).unwrap();
        project
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn role_file(&self, text: &str) {
        fs::write(self.root().join(".devlore/roles/spec-reviewer.md"), text).unwrap();
    }

    /// `devlore` in the project, with nothing from the real environment's
    /// `DEVLORE_*` variables or proxies.
    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        cmd.env("PATH", no_orca::path());
        for (key, _) in std::env::vars_os() {
            let text = key.to_string_lossy();
            if text.starts_with("DEVLORE_") || text.to_lowercase().ends_with("_proxy") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.root())
            .env("HOME", self.home())
            .env_remove("XDG_CONFIG_HOME")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("NO_COLOR", "1");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.devlore().args(args).output().unwrap()
    }
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn success(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_of(out));
    assert_eq!(stderr_of(out), "");
    stdout_of(out)
}

const PNPM_PROJECT: &str = "version: 1\nextends: base\ncommands:\n  verify: pnpm check\n";

// [#10-AC18]
#[test]
fn skill_load_fills_the_verify_command_and_role_show_appends_the_project_file() {
    let project = Project::new(PNPM_PROJECT);
    project.role_file(PROJECT_ROLE);

    let skill = success(&project.run(&["skill", "load", "spec"]));
    assert!(SPEC_SKILL.contains("{{commands.verify}}"));
    assert_eq!(
        skill,
        SPEC_SKILL
            .replace("{{commands.verify}}", "pnpm check")
            .replace("{{spec.ac.levels}}", "unit, route, story, qa")
    );
    assert!(!skill.contains("{{"), "a placeholder was left unfilled");
    // Every line that names the verify command, as the agent reads it.
    let verify_lines: Vec<&str> = skill
        .lines()
        .filter(|l| l.contains("pnpm check") || l.contains("unit, route, story, qa"))
        .collect();
    insta::assert_snapshot!("skill_load_spec_filled_lines", verify_lines.join("\n"));

    // `skill show` still prints the stored text.
    assert_eq!(
        success(&project.run(&["skill", "show", "spec"])),
        SPEC_SKILL
    );

    let role = success(&project.run(&["role", "show", "spec-reviewer"]));
    assert_eq!(
        role,
        format!("{}\n\n{PROJECT_ROLE}", SPEC_REVIEWER.trim_end())
    );
    let tail = role.strip_prefix(SPEC_REVIEWER.trim_end()).unwrap();
    insta::assert_snapshot!("role_show_append_tail", tail);
}

// [#10-AC18]
#[test]
fn role_show_with_mode_replace_prints_only_the_project_file() {
    let project = Project::new(PNPM_PROJECT);
    project.role_file(&format!("---\nmode: replace\n---\n{PROJECT_ROLE}"));
    let role = success(&project.run(&["role", "show", "spec-reviewer"]));
    assert_eq!(role, PROJECT_ROLE);
    insta::assert_snapshot!("role_show_replace", role);
}

#[test]
fn role_show_without_a_project_file_prints_the_universal_role() {
    let project = Project::new(PNPM_PROJECT);
    let role = success(&project.run(&["role", "show", "spec-reviewer"]));
    assert_eq!(role, SPEC_REVIEWER);

    let out = project.run(&["role", "show", "nobody"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_of(&out), "error: no role named 'nobody'\n");
}

#[test]
fn skill_load_with_an_unknown_key_is_an_error() {
    // No `extends`: the content directory below has no presets.
    let project = Project::new("version: 1\ncommands:\n  verify: pnpm check\n");
    let content = tempfile::tempdir().unwrap();
    fs::create_dir_all(content.path().join("skills/odd")).unwrap();
    fs::write(
        content.path().join("skills/odd/SKILL.md"),
        "Run {{comands.verify}}.\n",
    )
    .unwrap();
    let out = project
        .devlore()
        .env("DEVLORE_CONTENT_DIR", content.path())
        .args(["skill", "load", "odd"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_of(&out), "");
    assert_eq!(
        stderr_of(&out),
        "error: skill 'odd': `{{comands.verify}}`: `comands.verify` is not a config \
         key devlore knows\n"
    );
}

#[test]
fn skill_load_on_a_base_project_notes_the_unset_verify_command() {
    // `base` sets no `commands`.
    let project = Project::new("version: 1\nextends: base\n");
    let skill = success(&project.run(&["skill", "load", "spec"]));
    assert_eq!(
        skill,
        SPEC_SKILL
            .replace(
                "{{commands.verify}}",
                "<commands.verify is not set: add it to .devlore/config.yaml>"
            )
            .replace("{{spec.ac.levels}}", "unit, route, story, qa")
    );
    assert!(!skill.contains("{{"));
}

/// A stub Gitea answering `GET` for the paths in `routes` (200 with the
/// JSON), and 404 for anything else.
fn stub(routes: Vec<(String, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let mut parts = request_line.split_whitespace();
            let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let path = path.split('?').next().unwrap_or("");
            let found = routes
                .iter()
                .find(|(p, _)| method == "GET" && p == path)
                .map(|(_, body)| body.as_str());
            let (status, body) = match found {
                Some(body) => ("200 OK", body),
                None => ("404 Not Found", r#"{"message":"not found"}"#),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// The stub's `GET /api/v1/user` route: the token signs in as `login`.
fn signed_in_as(login: &str) -> (String, String) {
    (
        "/api/v1/user".into(),
        serde_json::json!({ "id": 1, "login": login }).to_string(),
    )
}

fn gitea_project(url: &str) -> Project {
    Project::new(&format!(
        "version: 1\nextends: base\n\
         forge:\n  kind: gitea\n  url: {url}\n  repo: Fynix/content-planner\n\
         identities:\n  agent: {{ user: agent }}\n  reviewer: {{ user: reviewer }}\n"
    ))
}

// [#10-AC19]
#[test]
fn spec_hash_prints_stage_ones_hash_of_the_current_body() {
    let issue = serde_json::json!({
        "number": 42,
        "title": "Export campaign",
        "body": EXPORT_CAMPAIGN_BODY,
        "state": "open",
        "labels": [],
        "user": { "login": "agent" },
    });
    let url = stub(vec![
        signed_in_as("agent"),
        (
            "/api/v1/repos/Fynix/content-planner/issues/42".into(),
            issue.to_string(),
        ),
    ]);
    let project = gitea_project(&url);
    let out = project
        .devlore()
        .env("DEVLORE_TOKEN_AGENT", "Zq8Xw3Vk7Jp2Rt5Y")
        .args(["spec", "hash", "42"])
        .output()
        .unwrap();
    let stdout = success(&out);
    assert_eq!(stdout, format!("{}\n", body_hash(EXPORT_CAMPAIGN_BODY)));
    insta::assert_snapshot!("spec_hash_42", stdout);
}

#[test]
fn spec_hash_of_a_missing_issue_exits_1() {
    let url = stub(vec![signed_in_as("agent")]);
    let project = gitea_project(&url);
    let out = project
        .devlore()
        .env("DEVLORE_TOKEN_AGENT", "Zq8Xw3Vk7Jp2Rt5Y")
        .args(["spec", "hash", "7"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_of(&out), "");
    assert!(
        stderr_of(&out).starts_with("error: "),
        "{}",
        stderr_of(&out)
    );
}

/// A command that acts as the agent checks the token's account first, as
/// `auth check` does.
#[test]
fn a_spec_command_refuses_a_token_for_another_account() {
    let url = stub(vec![signed_in_as("someone-else")]);
    let project = gitea_project(&url);
    let out = project
        .devlore()
        .env("DEVLORE_TOKEN_AGENT", "Zq8Xw3Vk7Jp2Rt5Y")
        .args(["spec", "hash", "42"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_of(&out), "");
    assert_eq!(
        stderr_of(&out),
        "error: identity `agent`'s token: signed in as `someone-else`, but \
         identities.agent.user is `agent`\n"
    );
}
