//! `contract` tests for issue #12's orchestration (AC10, AC11): one issue
//! goes from an approved spec to a merged PR with nothing but separate
//! `devlore` processes, as an orchestrating agent following the
//! `devlore-build` skill would run them.
//!
//! - The forge is the file-backed fake (`DEVLORE_TEST_FAKE_FORGE`), shared
//!   by the test, every `devlore` process and the fake agents.
//! - The fake agents are the shell scripts in `tests/fixtures/agents/`, one
//!   per role, configured as `agents.<x>.command` with every role
//!   `via: launcher`. They submit the Typical review history's results
//!   (three findings; R1.1 fixed and verified; R1.2 fixed, failing its
//!   first fix check, then verified; R1.3 a nit, declined) through the
//!   real `devlore` commands, and the developer commits in its worktree and
//!   pushes with `devlore fake-forge push` (the test-only `git push` to the
//!   fake). Each journals where it ran, and whether another fake agent was
//!   running, to `$FAKE_AGENT_JOURNAL`.
//! - [`build_loop`] is the skill's loop, read mechanically: `next --json`,
//!   then `run start` and `run status` polling, `pr merge`, a sleep on
//!   `wait`, and a stop on `ask-human`, `blocked` or `done`. The sleeps are
//!   scaled down; during a `wait` the test plays CI, which is the
//!   environment, not the agent.
//!
//! Every wait polls with a deadline, and [`Setup`]'s drop stops any run
//! still live, so a failing test leaves no process behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_core::run::{Outcome, RunRecord};
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{CheckState, Forge, NewComment, NewIssue, Permission, PrState};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

const DEVLORE: &str = env!("CARGO_BIN_EXE_devlore");
const AGENTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents");
const CONFIG: &str = ".devlore/config.yaml";

/// The shared config, committed on `main` in the repository and on the
/// fake forge: QA and the drift check on, CI's `test` check required, and
/// `main`'s merger.
fn shared_yaml(main_merger: &str) -> String {
    format!(
        "\
version: 1
extends: base
forge: {{ kind: github, repo: acme/app }}
identities:
  agent: {{ user: agent }}
  reviewer: {{ user: reviewer }}
workflow: {{ qa: true, drift_check: true }}
merge:
  method: squash
  rules:
    - {{ target: main, merger: {main_merger} }}
    - {{ target: \"*\", merger: human }}
  required_checks: [test]
"
    )
}

/// The personal config: every role through the launcher, each played by
/// its fake agent, and where worktrees and logs go.
fn personal_yaml() -> String {
    let mut roles = String::new();
    let mut agents = String::new();
    for role in ROLES {
        roles.push_str(&format!(
            "  {role}: {{ agent: fake-{role}, via: launcher }}\n"
        ));
        agents.push_str(&format!(
            "  fake-{role}: {{ command: \"sh '{AGENTS}/{role}.sh'\" }}\n"
        ));
    }
    format!(
        "\
roles:
{roles}agents:
{agents}paths: {{ worktrees: ~/wt, cache: ~/cache }}
"
    )
}

const ROLES: [&str; 5] = ["developer", "reviewer", "tie-breaker", "qa", "drift-check"];

/// The runs the Typical review takes, in order: (role, mode).
const TYPICAL_RUNS: [(&str, &str); 8] = [
    ("drift-check", "-"),
    ("developer", "build"),
    ("reviewer", "full"),
    ("developer", "respond"),
    ("reviewer", "fix-check"),
    ("developer", "fix"),
    ("reviewer", "fix-check"),
    ("qa", "-"),
];

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn text(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn success(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "{}", text(out));
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// A scratch repository, home directory and file-backed fake forge.
struct Setup {
    dir: TempDir,
    issue: u64,
}

impl Setup {
    /// The repository with the shared config committed on `main`, the
    /// fake forge with the same file on `main`, and an issue whose spec
    /// david approved.
    fn new(main_merger: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_yaml(main_merger);
        let repo = dir.path().join("app");
        fs::create_dir_all(repo.join(".devlore")).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        git(&repo, &["config", "user.email", "dev@example.com"]);
        git(&repo, &["config", "user.name", "dev"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "app\n").unwrap();
        fs::write(repo.join(CONFIG), &shared).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let user = dir.path().join("home/.config/devlore");
        fs::create_dir_all(&user).unwrap();
        fs::write(user.join("config.yaml"), personal_yaml()).unwrap();

        let hub = FakeHub::new();
        hub.put_file("main", "README.md", "app\n").unwrap();
        hub.put_file("main", CONFIG, &shared).unwrap();
        hub.set_permission("david", Permission::Write);
        let issue = approved_issue(&hub.login("agent"), &hub.login("david"));
        hub.with_state_file(dir.path().join("forge.json")).unwrap();
        Setup { dir, issue }
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("app")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn journal(&self) -> PathBuf {
        self.dir.path().join("journal.tsv")
    }

    fn worktree(&self) -> PathBuf {
        self.home().join(format!("wt/app/{}", self.issue))
    }

    fn hub(&self) -> FakeHub {
        FakeHub::open(self.dir.path().join("forge.json")).unwrap()
    }

    fn forge(&self) -> FakeForge {
        self.hub().login("david")
    }

    /// `devlore <args>` in the main checkout, on the fake forge, with the
    /// built binary first on `PATH` (the fake agents run `devlore`) and
    /// nothing from the developer's own environment.
    fn devlore(&self, args: &[&str]) -> Output {
        let bin = Path::new(DEVLORE).parent().unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        let mut cmd = Command::new(DEVLORE);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("DEVLORE_")
                || name.starts_with("GIT_")
                || name.starts_with("XDG_")
                || name.to_lowercase().ends_with("_proxy")
            {
                cmd.env_remove(&key);
            }
        }
        cmd.args(args)
            .current_dir(self.repo())
            .env("HOME", self.home())
            .env("PATH", path)
            .env("NO_COLOR", "1")
            .env(
                "DEVLORE_TEST_FAKE_FORGE",
                self.dir.path().join("forge.json"),
            )
            .env("FAKE_AGENT_JOURNAL", self.journal())
            .output()
            .expect("devlore runs")
    }

    fn next(&self) -> Value {
        let out = self.devlore(&["next", &self.issue.to_string(), "--json"]);
        serde_json::from_str(&success(&out)).unwrap()
    }

    /// The STATE cell of `run status <issue>`.
    fn run_state(&self) -> String {
        let out = self.devlore(&["run", "status", &self.issue.to_string()]);
        let stdout = success(&out);
        let row = stdout.lines().nth(1).unwrap_or_default();
        ["live", "stopped", "no run"]
            .into_iter()
            .find(|s| row.split("  ").any(|cell| cell.trim() == *s))
            .unwrap_or_else(|| panic!("no state in `run status`:\n{stdout}"))
            .to_string()
    }

    /// The test as CI and the forge, while the loop sleeps on `wait`:
    /// CI passes on the PR head, and the forge finishes working out
    /// whether the PR can merge.
    fn world_moves_on(&self, wait: &Value) {
        let hub = self.hub();
        let pr = wait["pr"].as_u64().expect("a wait names its PR");
        match wait["on"].as_str() {
            Some("ci") => {
                let head = self.forge().pr_get(pr).unwrap().head_sha;
                for check in wait["checks"].as_array().unwrap() {
                    hub.set_status(&head, check.as_str().unwrap(), CheckState::Success);
                }
            }
            Some("mergeable") => hub.set_mergeable(pr, Some(true)).unwrap(),
            other => panic!("waiting on {other:?}"),
        }
    }

    /// The journal's lines, split on tabs.
    fn journal_lines(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.journal())
            .unwrap_or_default()
            .lines()
            .map(|l| l.split('\t').map(String::from).collect())
            .collect()
    }

    /// The run logs of the issue, oldest first.
    fn logs(&self) -> Vec<PathBuf> {
        let dir = self.home().join(format!("cache/runs/app/{}", self.issue));
        let mut logs: Vec<PathBuf> = fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        logs.sort();
        logs
    }

    fn record(&self) -> RunRecord {
        let gitdir = git(&self.worktree(), &["rev-parse", "--absolute-git-dir"]);
        let text = fs::read_to_string(Path::new(&gitdir).join("devlore/run.json")).unwrap();
        RunRecord::from_json(&text).unwrap()
    }
}

impl Drop for Setup {
    /// Stops a run a failing test left live.
    fn drop(&mut self) {
        if self.worktree().exists() {
            let _ = self.devlore(&["run", "stop", &self.issue.to_string()]);
        }
    }
}

/// An event comment, as `forge`'s account.
fn post_event(forge: &FakeForge, n: u64, kind: EventKind, fields: Value) {
    let Value::Object(mut fields) = fields else {
        panic!("fields")
    };
    let fields: &mut Map<String, Value> = &mut fields;
    fields.insert("actor".into(), json!(forge.login()));
    let event = Event {
        id: new_event_id(),
        kind,
        fields: fields.clone(),
        body: String::new(),
    };
    let comment = NewComment {
        marker: Some(event),
        header: None,
        body: String::new(),
    };
    forge.comment_create(n, &comment).unwrap();
}

/// "Export campaign", its spec handed off by the agent and approved by
/// david at its current body.
fn approved_issue(agent: &FakeForge, david: &FakeForge) -> u64 {
    let body = "## Goal\n\nEditors export a campaign as a zip, one entry per post.";
    let issue = agent
        .issue_create(&NewIssue {
            title: "Export campaign".into(),
            body: body.into(),
            ..NewIssue::default()
        })
        .unwrap();
    let hash = body_hash(body);
    post_event(
        agent,
        issue.number,
        EventKind::ReviewRequest,
        json!({"hash": hash, "round": 1}),
    );
    post_event(
        david,
        issue.number,
        EventKind::SpecApproval,
        json!({"hash": hash, "by": "david"}),
    );
    issue.number
}

/// One run the loop started: the `next` action it acted on, and what
/// `run start` printed.
#[derive(Debug)]
struct Started {
    action: Value,
    stdout: String,
}

/// What a loop did, and the action it stopped at.
#[derive(Debug)]
struct LoopResult {
    runs: Vec<Started>,
    merges: usize,
    waits: usize,
    stop: Value,
}

/// How long a run may take, and how often `run status` is polled (the
/// skill says about every 30 seconds; the fake agents take well under one).
const RUN_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
/// The skill's "sleep about a minute" on `wait`, scaled down.
const WAIT_SLEEP: Duration = Duration::from_millis(50);

/// The `devlore-build` skill's loop for the setup's issue, read
/// mechanically, until `ask-human`, `blocked` or `done`.
fn build_loop(s: &Setup) -> LoopResult {
    let issue = s.issue.to_string();
    let mut result = LoopResult {
        runs: Vec::new(),
        merges: 0,
        waits: 0,
        stop: Value::Null,
    };
    // The run the previous step started, and whether it was retried.
    let mut last_run: Option<(Value, bool)> = None;
    for _ in 0..50 {
        // 1. Ask devlore for the one next action.
        let action = s.next();
        // 2. Do what its "action" says.
        match action["action"].as_str().unwrap() {
            "run-role" => {
                match action["via"].as_str() {
                    Some("launcher") => {}
                    Some("subagent") => panic!("every role is configured via launcher: {action}"),
                    _ => panic!("the action has no via: stop and report: {action}"),
                }
                // The same run again right after it stopped: it ended
                // without submitting. Read the log; start it once more.
                let retried = match &last_run {
                    Some((prev, retried)) if *prev == action => {
                        let log = s.devlore(&["run", "log", &issue]);
                        assert!(
                            !*retried,
                            "the run failed twice: {action}\nlog:\n{}",
                            text(&log)
                        );
                        true
                    }
                    _ => false,
                };
                let out = s.devlore(&["run", "start", &issue]);
                let stdout = success(&out);
                last_run = Some((action.clone(), retried));
                // Poll until the run is no longer live.
                let deadline = Instant::now() + RUN_DEADLINE;
                while s.run_state() == "live" {
                    assert!(
                        Instant::now() < deadline,
                        "the run is still live after {RUN_DEADLINE:?}: {action}"
                    );
                    std::thread::sleep(POLL);
                }
                result.runs.push(Started { action, stdout });
            }
            "merge" => {
                last_run = None;
                let pr = action["pr"].as_u64().unwrap().to_string();
                let head = action["head"].as_str().unwrap();
                // A refusal is fine: ask `next` again.
                let out = s.devlore(&["pr", "merge", &pr, "--head", head]);
                if out.status.success() {
                    result.merges += 1;
                }
            }
            "wait" => {
                last_run = None;
                result.waits += 1;
                s.world_moves_on(&action);
                std::thread::sleep(WAIT_SLEEP);
            }
            "ask-human" | "blocked" | "done" => {
                result.stop = action;
                return result;
            }
            other => panic!("an action the skill doesn't know: {other}: {action}"),
        }
        // 3. Go back to step 1.
    }
    panic!("the loop did not stop: {result:#?}");
}

/// Asserts every fake agent's run went through the launcher, in the
/// issue's worktree (never the main checkout), one at a time, in the
/// Typical review's order.
fn assert_runs(s: &Setup, result: &LoopResult) {
    let worktree = fs::canonicalize(s.worktree()).unwrap();
    let main = fs::canonicalize(s.repo()).unwrap();
    let journal = s.journal_lines();
    assert!(
        journal.iter().all(|l| l[0] != "overlap"),
        "two fake agents ran at once: {journal:?}"
    );
    assert!(
        !s.dir.path().join("journal.tsv.running").exists(),
        "a fake agent is still running"
    );
    // Strictly start, end, start, end...: no run began before the one
    // before it ended.
    assert_eq!(journal.len(), 2 * TYPICAL_RUNS.len(), "{journal:#?}");
    let mut runs = Vec::new();
    for pair in journal.chunks(2) {
        let (start, end) = (&pair[0], &pair[1]);
        assert_eq!(start[0], "start", "{journal:#?}");
        assert_eq!(end[0], "end", "{journal:#?}");
        assert_eq!(start[1..3], end[1..3], "{journal:#?}");
        assert_eq!(end[3], "0", "the fake agent failed: {journal:#?}");
        // In the worktree, never the main checkout.
        let (pwd, top, gitdir) = (&start[3], &start[4], &start[5]);
        assert_eq!(Path::new(pwd), worktree, "{start:?}");
        assert_eq!(Path::new(top), worktree, "{start:?}");
        assert_ne!(Path::new(top), main, "{start:?}");
        assert!(
            Path::new(gitdir).starts_with(main.join(".git/worktrees")),
            "not a linked worktree's git dir: {start:?}"
        );
        runs.push((start[1].clone(), start[2].clone()));
    }
    let expected: Vec<(String, String)> = TYPICAL_RUNS
        .iter()
        .map(|(r, m)| (r.to_string(), m.to_string()))
        .collect();
    assert_eq!(runs, expected);

    // Each one started by the loop's `run start`, as `next` asked, ...
    let started: Vec<(String, String)> = result
        .runs
        .iter()
        .map(|r| {
            (
                r.action["role"].as_str().unwrap().to_string(),
                r.action["mode"].as_str().unwrap_or("-").to_string(),
            )
        })
        .collect();
    assert_eq!(started, expected);
    for r in &result.runs {
        let role = r.action["role"].as_str().unwrap();
        assert!(
            r.stdout.contains(&format!("Run       {role} · ")),
            "{}",
            r.stdout
        );
    }
    // ... with a log of its own holding the agent's output ...
    let logs = s.logs();
    assert_eq!(logs.len(), TYPICAL_RUNS.len(), "{logs:?}");
    for (role, mode) in TYPICAL_RUNS {
        let line = format!("fake {role} ({mode}) on #{}", s.issue);
        assert!(
            logs.iter().any(|log| {
                log_role(log) == role && fs::read_to_string(log).unwrap().contains(&line)
            }),
            "no log with `{line}` in {logs:?}"
        );
    }
    // ... and the last run's record shows it ended by itself, exit 0.
    let record = s.record();
    assert_eq!(record.role, "qa");
    assert_eq!(
        record.end.map(|e| e.outcome),
        Some(Outcome::Exited { code: 0 })
    );
    assert_eq!(s.run_state(), "stopped");
}

/// The role a log is named for: `<stamp>-<role>.log`, or
/// `<stamp>-<role>-<n>.log` for a later run of the role in the same second.
fn log_role(log: &Path) -> String {
    let name = log.file_name().unwrap().to_string_lossy();
    let rest = name
        .strip_suffix(".log")
        .unwrap()
        .split_once('-')
        .unwrap()
        .1;
    match rest.rsplit_once('-') {
        Some((role, n)) if n.chars().all(|c| c.is_ascii_digit()) => role.to_string(),
        _ => rest.to_string(),
    }
}

/// The PR the developer opened, as the last run's action names it, and
/// its head now: (number, head).
fn the_pr(s: &Setup, result: &LoopResult) -> (u64, String) {
    let last = &result.runs.last().expect("a run").action;
    let pr = last["pr"].as_u64().expect("the last run names the PR");
    (pr, s.forge().pr_get(pr).unwrap().head_sha)
}

// [#12-AC10]
#[test]
fn the_build_loop_takes_an_approved_spec_to_a_merged_pr_through_the_launcher() {
    let s = Setup::new("agent");
    let result = build_loop(&s);

    assert_eq!(result.stop["action"], "done", "{result:#?}");
    let (pr, head) = the_pr(&s, &result);
    let merged = s.forge().pr_get(pr).unwrap();
    assert_eq!(merged.state, PrState::Merged);
    assert_eq!(merged.head_ref, format!("task/{}-export-campaign", s.issue));
    assert_eq!(merged.base, "main");
    // Merged once, by the agent identity, at the head everything passed at.
    let merges = s.hub().merges();
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!((merges[0].pr, merges[0].by.as_str()), (pr, "agent"));
    assert_eq!(merges[0].head, head);
    assert_eq!(result.merges, 1);
    // CI was waited for, once.
    assert_eq!(result.waits, 1, "{result:#?}");
    assert_runs(&s, &result);
}

// [#12-AC11]
#[test]
fn the_build_loop_stops_for_the_humans_merge_approval_then_a_new_loop_merges() {
    let s = Setup::new("human");
    let first = build_loop(&s);

    assert_eq!(first.stop["action"], "ask-human", "{first:#?}");
    assert_eq!(first.stop["reason"], "merge_approval", "{first:#?}");
    assert_eq!(first.merges, 0);
    let (pr, head) = the_pr(&s, &first);
    assert_eq!(s.forge().pr_get(pr).unwrap().state, PrState::Open);
    assert!(s.hub().merges().is_empty());
    assert_runs(&s, &first);

    // The human approves, at the head the question names.
    let question = first.stop["question"].as_str().unwrap();
    assert!(question.contains(&head[..7]), "{question}");
    success(&s.devlore(&[
        "pr",
        "approve",
        &pr.to_string(),
        "--head",
        &head,
        "--by",
        "david",
    ]));

    let second = build_loop(&s);
    assert_eq!(second.stop["action"], "done", "{second:#?}");
    assert!(second.runs.is_empty(), "{second:#?}");
    assert_eq!(second.merges, 1);
    assert_eq!(s.forge().pr_get(pr).unwrap().state, PrState::Merged);
    let merges = s.hub().merges();
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!((merges[0].pr, merges[0].head.as_str()), (pr, head.as_str()));
    // No agent ran after the human's approval.
    assert_eq!(s.journal_lines().len(), 2 * TYPICAL_RUNS.len());
}
