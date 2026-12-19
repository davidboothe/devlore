//! `contract` tests for issue #14's milestones: `devlore milestone start`,
//! `configure`, `status`, `deps submit`, `review submit` and the runner's
//! ticks, run in-process through the library (`milestone_cmd`) against the
//! file-backed fake forge, with real launched runs.
//!
//! - The forge is the file-backed fake ([`FakeHub::open`] on one state
//!   file), shared with the fake agents' `devlore` processes
//!   (`DEVLORE_TEST_FAKE_FORGE`).
//! - Every role is played by `tests/fixtures/agents/milestone.sh`, through
//!   the launcher. It journals its start (role, mode, issue, upstream,
//!   branch) and end. The sequencer submits `$FAKE_DEPS` with `devlore
//!   milestone deps submit`; every other role stays live until the test
//!   creates `$FAKE_RELEASE`, so runs can be seen live side by side.
//! - The milestone branch exists on the fake forge; the test repository
//!   gets a local branch of the same name, as `git fetch` would give it.
//!
//! Every wait polls with a deadline, and [`Setup`]'s drop releases and
//! stops every run, so a failing test leaves no process behind.

#![cfg(debug_assertions)]

#[path = "support/no_orca.rs"]
mod no_orca;
#[path = "support/signal.rs"]
mod signal;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::milestone_cmd::{self, Ctx, RunOptions, RunnerLock};
use devlore::run_cmd::{self, RunEnv};
use devlore::{InputFile, Output, build_cmd};
use devlore_core::config::model::Merger;
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_core::milestone::{BlockRead, IntegrationVerdict, read_block};
use devlore_core::run::RunRecord;
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{
    Forge, IssueState, MilestoneRef, NewComment, NewIssue, Permission, PrQuery, PrState,
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

const DEVLORE: &str = env!("CARGO_BIN_EXE_devlore");
const AGENTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/agents");
const CONFIG: &str = ".devlore/config.yaml";
const M: &str = "v1-editor";
const BRANCH: &str = "milestone/v1-editor";

const ROLES: [&str; 7] = [
    "developer",
    "reviewer",
    "tie-breaker",
    "qa",
    "drift-check",
    "sequencer",
    "integration-reviewer",
];

/// The shared config on `main`: agents merge into `milestone/*`, `main`'s
/// merger as given, QA and the drift check off, no required checks.
fn shared_yaml(max_parallel: usize, main_merger: &str) -> String {
    format!(
        "\
version: 1
extends: base
forge: {{ kind: github, repo: acme/app }}
identities:
  agent: {{ user: agent }}
  reviewer: {{ user: reviewer }}
workflow: {{ qa: false, drift_check: false }}
merge:
  method: squash
  rules:
    - {{ target: \"milestone/*\", merger: agent }}
    - {{ target: main, merger: {main_merger} }}
    - {{ target: \"*\", merger: human }}
  required_checks: []
milestone: {{ max_parallel_issues: {max_parallel}, tick_minutes: 1 }}
"
    )
}

/// Every role through the launcher, played by the fake agent.
fn personal_yaml(agent_env: &str) -> String {
    let mut roles = String::new();
    let mut agents = String::new();
    for role in ROLES {
        roles.push_str(&format!(
            "  {role}: {{ agent: fake-{role}, via: launcher }}\n"
        ));
        agents.push_str(&format!(
            "  fake-{role}: {{ command: \"{agent_env} sh '{AGENTS}/milestone.sh'\" }}\n"
        ));
    }
    format!(
        "\
roles:
{roles}agents:
{agents}paths: {{ worktrees: ~/wt, cache: ~/cache }}
launcher: local
presence: none
"
    )
}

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

fn text(result: &Result<Output, Failure>) -> String {
    match result {
        Ok(out) => format!(
            "success {}\nstdout:\n{}\nstderr:\n{}",
            out.success, out.stdout, out.stderr
        ),
        Err(Failure::Message(m)) => format!("error: {m}"),
        Err(Failure::Rendered(t)) => t.clone(),
        Err(Failure::Silent) => "failed silently".into(),
    }
}

fn success(result: Result<Output, Failure>) -> String {
    match result {
        Ok(out) if out.success => out.stdout,
        other => panic!("the command failed:\n{}", text(&other)),
    }
}

fn failure(result: Result<Output, Failure>) -> String {
    match result {
        Ok(out) if out.success => panic!("the command succeeded:\n{}", out.stdout),
        other => text(&other),
    }
}

/// A scratch repository, home directory and file-backed fake forge with
/// the milestone "v1 editor", and the runner's config.
struct Setup {
    dir: TempDir,
    config: Config,
    personal: String,
    env: RunEnv,
    milestone: u64,
}

impl Setup {
    fn new(max_parallel: usize, main_merger: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_yaml(max_parallel, main_merger);
        let repo = dir.path().join("app");
        let home = dir.path().join("home");
        fs::create_dir_all(repo.join(".devlore")).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        git(&repo, &["config", "user.email", "dev@example.com"]);
        git(&repo, &["config", "user.name", "dev"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "app\n").unwrap();
        fs::write(repo.join(CONFIG), &shared).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);

        let bin = Path::new(DEVLORE).parent().unwrap();
        let path = no_orca::path();
        let path = std::env::join_paths(
            std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        let agent_env = format!(
            "env -i 'HOME={}' 'PATH={}' 'DEVLORE_TEST_FAKE_FORGE={}' \
             'FAKE_AGENT_JOURNAL={}' 'FAKE_RELEASE={}' 'FAKE_DEPS={}' NO_COLOR=1",
            home.display(),
            path.to_string_lossy(),
            dir.path().join("forge.json").display(),
            dir.path().join("journal.tsv").display(),
            dir.path().join("release").display(),
            dir.path().join("deps.json").display(),
        );
        let personal = personal_yaml(&agent_env);
        let user = home.join(".config/devlore");
        fs::create_dir_all(&user).unwrap();
        fs::write(user.join("config.yaml"), &personal).unwrap();

        let inputs = Inputs {
            project: Some(FileInput {
                path: CONFIG.into(),
                id: CONFIG.into(),
                text: shared.clone(),
            }),
            user: Some(FileInput {
                path: "~/.config/devlore/config.yaml".into(),
                id: "user".into(),
                text: personal.clone(),
            }),
            ..Inputs::default()
        };
        let config = match config_cmd::resolve_inputs(&inputs, &repo, Source::Bundled) {
            Ok(r) => r.config,
            Err(e) => panic!("config: {}", text(&Err(e))),
        };
        let env = RunEnv {
            cwd: repo.clone(),
            home: Some(home),
            supervisor: PathBuf::from(DEVLORE),
            content: Source::Bundled,
            default_cache: None,
            stop_grace: Duration::from_secs(5),
            orca: None,
            tokens: None,
        };

        let hub = FakeHub::new();
        hub.put_file("main", "README.md", "app\n").unwrap();
        hub.put_file("main", CONFIG, &shared).unwrap();
        hub.set_permission("david", Permission::Write);
        let milestone = hub.create_milestone("v1 editor", "The editor's first release.");
        hub.with_state_file(dir.path().join("forge.json")).unwrap();
        Setup {
            dir,
            config,
            personal,
            env,
            milestone,
        }
    }

    fn policy(
        &self,
        forge: &dyn Forge,
        branch: &str,
        text: Option<&str>,
    ) -> Result<Config, Failure> {
        let inputs = Inputs {
            user: Some(FileInput {
                path: "~/.config/devlore/config.yaml".into(),
                id: "user".into(),
                text: self.personal.clone(),
            }),
            ..Inputs::default()
        };
        Ok(config_cmd::resolve_for_branch_with(
            inputs,
            &self.repo(),
            Source::Bundled,
            forge,
            branch,
            text,
        )?
        .config)
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("app")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn hub(&self) -> FakeHub {
        FakeHub::open(self.dir.path().join("forge.json")).unwrap()
    }

    fn agent(&self) -> FakeForge {
        self.hub().login("agent")
    }

    fn reviewer(&self) -> FakeForge {
        self.hub().login("reviewer")
    }

    fn david(&self) -> FakeForge {
        self.hub().login("david")
    }

    /// Runs `f` with the runner's context.
    fn with_ctx<R>(&self, f: impl FnOnce(&Ctx<'_>) -> R) -> R {
        let agent = self.agent();
        let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| self.policy(forge, b, t);
        let ctx = Ctx {
            agent: &agent,
            config: &self.config,
            policy: &policy,
            env: &self.env,
            milestone: M,
        };
        f(&ctx)
    }

    /// `devlore milestone start v1-editor`, then the local branch a fetch
    /// would bring.
    fn start(&self) -> String {
        let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| self.policy(forge, b, t);
        let out = success(milestone_cmd::start(&self.agent(), &policy, M));
        git(&self.repo(), &["branch", BRANCH, "main"]);
        out
    }

    /// One tick of the runner.
    fn tick(&self) -> milestone_cmd::TickReport {
        self.with_ctx(|ctx| match milestone_cmd::tick(ctx) {
            Ok(r) => r,
            Err(e) => panic!("the tick failed: {}", text(&Err(e))),
        })
    }

    /// `devlore milestone status v1-editor`.
    fn status(&self) -> String {
        self.with_ctx(|ctx| success(milestone_cmd::status(ctx)))
    }

    /// An issue in the milestone, its spec handed off and approved by
    /// david at its current body.
    fn issue(&self, title: &str) -> u64 {
        let agent = self.agent();
        let body = format!("## Goal\n\n{title}, as the editor needs it.");
        let issue = agent
            .issue_create(&NewIssue {
                title: title.into(),
                body: body.clone(),
                milestone: Some(self.milestone),
                ..NewIssue::default()
            })
            .unwrap();
        let hash = body_hash(&body);
        post_event(
            &agent,
            issue.number,
            EventKind::ReviewRequest,
            json!({"hash": hash, "round": 1}),
        );
        post_event(
            &self.david(),
            issue.number,
            EventKind::SpecApproval,
            json!({"hash": hash, "by": "david"}),
        );
        issue.number
    }

    /// `devlore milestone deps submit v1-editor` with `edges`.
    fn deps(&self, edges: Value) -> Result<Output, Failure> {
        let file = InputFile::new("deps.json", json!({ "edges": edges }).to_string());
        milestone_cmd::deps_submit(&self.agent(), &self.config, M, &file)
    }

    /// The issue's PR from `task/<n>`, one commit ahead of the milestone
    /// branch changing `path`, opened with `devlore pr open`.
    fn pr(&self, n: u64, path: &str) -> u64 {
        let branch = format!("task/{n}");
        self.hub()
            .branch_with_commit(&branch, BRANCH, path, 10)
            .unwrap();
        let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| self.policy(forge, b, t);
        success(build_cmd::pr_open(
            &self.agent(),
            &self.config,
            &policy,
            n,
            &branch,
            None,
            None,
        ));
        let prs = self
            .agent()
            .pr_list(&PrQuery {
                head: Some(branch),
                base: Some(BRANCH.into()),
                open_only: true,
            })
            .unwrap();
        assert_eq!(prs.len(), 1, "{prs:?}");
        prs[0].number
    }

    /// The reviewer's full review of `pr` with no findings: approved.
    fn approve_review(&self, pr: u64) {
        let head = self.agent().pr_get(pr).unwrap().head_sha;
        let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| self.policy(forge, b, t);
        success(build_cmd::review_submit(
            &self.agent(),
            &self.reviewer(),
            &self.config,
            &policy,
            pr,
            &head,
            &InputFile::new("f.json", "{\"findings\": []}"),
        ));
    }

    /// A real commit on the local milestone branch, made the milestone
    /// branch's head on the fake forge too, so a worktree can check the
    /// forge's head out (the fake's own SHAs are no git commits).
    fn real_head(&self, message: &str) -> String {
        let repo = self.repo();
        let tree = git(&repo, &["rev-parse", &format!("{BRANCH}^{{tree}}")]);
        let sha = git(&repo, &["commit-tree", &tree, "-p", BRANCH, "-m", message]);
        git(
            &repo,
            &["update-ref", &format!("refs/heads/{BRANCH}"), &sha],
        );
        self.hub().set_head(BRANCH, &sha).unwrap();
        sha
    }

    fn release(&self) {
        fs::write(self.dir.path().join("release"), "").unwrap();
    }

    fn live(&self, n: u64) -> bool {
        run_cmd::live_run(&self.config, &self.env, n)
            .unwrap()
            .is_some()
    }

    fn record(&self, n: u64) -> RunRecord {
        let path = run_cmd::record_path(&self.config, &self.env, n).unwrap();
        RunRecord::from_json(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn worktree(&self, n: u64) -> PathBuf {
        self.home().join(format!("wt/app/{n}"))
    }

    /// Waits until no run is live in these worktrees.
    fn wait_stopped(&self, issues: &[u64]) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while issues.iter().any(|n| self.live(*n)) {
            assert!(Instant::now() < deadline, "runs still live: {issues:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The journal's lines, split on tabs.
    fn journal(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.dir.path().join("journal.tsv"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split('\t').map(String::from).collect())
            .collect()
    }

    /// The journal's starts: (role, mode, issue, upstream, branch).
    fn starts(&self) -> Vec<(String, String, u64, String, String)> {
        self.journal()
            .into_iter()
            .filter(|l| l[0] == "start")
            .map(|l| {
                (
                    l[1].clone(),
                    l[2].clone(),
                    l[3].parse().unwrap(),
                    l[4].clone(),
                    l[5].clone(),
                )
            })
            .collect()
    }

    fn milestone_prs(&self) -> Vec<devlore_forge::Pr> {
        self.agent()
            .pr_list(&PrQuery {
                head: Some(BRANCH.into()),
                base: Some("main".into()),
                open_only: false,
            })
            .unwrap()
    }
}

impl Drop for Setup {
    /// Releases the fake agents and stops whatever is still live.
    fn drop(&mut self) {
        let _ = fs::write(self.dir.path().join("release"), "");
        if let Ok(entries) = fs::read_dir(self.home().join("wt/app")) {
            for e in entries.flatten() {
                if let Some(n) = e.file_name().to_str().and_then(|s| s.parse::<u64>().ok()) {
                    let _ = run_cmd::stop(&self.config, &self.env, n);
                }
            }
        }
    }
}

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
    forge
        .comment_create(
            n,
            &NewComment {
                marker: Some(event),
                header: None,
                body: String::new(),
            },
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// Setup

// [#14-AC1]
#[test]
fn milestone_start_makes_the_branch_at_mains_head_and_records_it() {
    let s = Setup::new(2, "human");
    let main = s.agent().branch_get("main").unwrap().unwrap().sha;
    let out = s.start();
    assert!(out.contains("branch milestone/v1-editor"), "{out}");
    let branch = s.agent().branch_get(BRANCH).unwrap().unwrap();
    assert_eq!(branch.sha, main);
    let ms = s
        .agent()
        .milestone_get(&MilestoneRef::Number(s.milestone))
        .unwrap();
    assert!(
        ms.description
            .contains("<!-- devlore:milestone v1 {\"branch\":\"milestone/v1-editor\"} -->"),
        "{}",
        ms.description
    );
    assert!(ms.description.starts_with("The editor's first release."));
    // Again: nothing changes.
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    let again = success(milestone_cmd::start(&s.agent(), &policy, M));
    assert!(again.contains("already existed"), "{again}");
    assert_eq!(s.agent().branch_get(BRANCH).unwrap().unwrap().sha, main);
}

#[test]
fn configure_records_the_merge_setting_and_says_it_only_tightens() {
    let s = Setup::new(2, "human");
    s.start();
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    let out = success(milestone_cmd::configure(
        &s.agent(),
        &policy,
        M,
        Merger::Human,
    ));
    assert!(out.contains("merge: human"), "{out}");
    assert!(out.contains("milestone sets human"), "{out}");
    let ms = s
        .agent()
        .milestone_get(&MilestoneRef::Number(s.milestone))
        .unwrap();
    match read_block(&ms.description) {
        BlockRead::Valid(b) => {
            assert_eq!(b.merge, Some(Merger::Human));
            assert_eq!(b.branch.as_deref(), Some(BRANCH));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn issue_prs_in_a_started_milestone_target_its_branch_and_nothing_else() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    s.hub()
        .branch_with_commit("task/x", BRANCH, "app/export.ts", 3)
        .unwrap();
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    // `--base main` is refused: the milestone's branch is the target.
    let refused = failure(build_cmd::pr_open(
        &s.agent(),
        &s.config,
        &policy,
        n,
        "task/x",
        Some("main"),
        None,
    ));
    assert!(
        refused.contains("whose PRs target its branch `milestone/v1-editor`"),
        "{refused}"
    );
    // An agent editing the milestone's description can't point the PRs at
    // main, or at another branch.
    let ms = s
        .agent()
        .milestone_get(&MilestoneRef::Number(s.milestone))
        .unwrap();
    for (forged, why) in [
        (
            "<!-- devlore:milestone v1 {\"merge\":\"agent\",\"branch\":\"main\"} -->",
            "default branch",
        ),
        (
            "<!-- devlore:milestone v1 {\"branch\":\"milestone/other\"} -->",
            "isn't `milestone/v1-editor`",
        ),
        (
            "<!-- devlore:milestone v1 {\"branch\":\"release/v1-editor\"} -->",
            "doesn't start with",
        ),
        ("<!-- devlore:milestone v1 {\"branch\": -->", "can't read"),
    ] {
        s.agent()
            .milestone_edit(&MilestoneRef::Number(s.milestone), forged)
            .unwrap();
        let r = failure(build_cmd::pr_open(
            &s.agent(),
            &s.config,
            &policy,
            n,
            "task/x",
            None,
            None,
        ));
        assert!(r.contains(why), "{forged}: {r}");
    }
    assert!(s.agent().pr_list(&PrQuery::default()).unwrap().is_empty());
    s.agent()
        .milestone_edit(&MilestoneRef::Number(s.milestone), &ms.description)
        .unwrap();
    let out = success(build_cmd::pr_open(
        &s.agent(),
        &s.config,
        &policy,
        n,
        "task/x",
        None,
        None,
    ));
    assert!(out.contains("into milestone/v1-editor"), "{out}");
}

// ---------------------------------------------------------------------------
// Ticks

// [#14-AC3]
#[test]
fn a_tick_starts_both_ready_issues_with_a_cap_of_two() {
    let s = Setup::new(2, "human");
    let a = s.issue("Campaign list");
    let b = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let report = s.tick();
    assert!(s.live(a) && s.live(b), "{:#?}", report.lines);
    for n in [a, b] {
        let r = s.record(n);
        assert_eq!(
            (r.role.as_str(), r.mode.as_deref()),
            ("developer", Some("build"))
        );
        // Each on its task branch, made from the milestone branch.
        assert_eq!(
            git(&s.worktree(n), &["rev-parse", "--abbrev-ref", "HEAD"]),
            format!(
                "task/{n}-{}",
                devlore_core::run::slug(if n == a {
                    "Campaign list"
                } else {
                    "Export campaign"
                })
            )
        );
        assert_eq!(
            git(&s.worktree(n), &["rev-parse", "HEAD"]),
            git(&s.repo(), &["rev-parse", BRANCH])
        );
    }
    let lines = report.lines.join("\n");
    assert!(
        lines.contains(&format!(
            "#{a} next: developer build → started (fake-developer, pid "
        )),
        "{lines}"
    );
    s.release();
    s.wait_stopped(&[a, b]);
}

// [#14-AC4]
#[test]
fn a_third_ready_issue_is_queued_and_status_says_so() {
    let s = Setup::new(2, "human");
    let a = s.issue("Campaign list");
    let b = s.issue("Export campaign");
    let c = s.issue("Import campaign");
    s.start();
    success(s.deps(json!([])));
    let report = s.tick();
    assert!(s.live(a) && s.live(b), "{:#?}", report.lines);
    assert!(!s.live(c));
    assert!(
        report.lines.iter().any(|l| l.contains(&format!(
            "#{c} next: developer build → queued (milestone.max_parallel_issues: 2)"
        ))),
        "{:#?}",
        report.lines
    );
    let status = s.status();
    let row = status
        .lines()
        .find(|l| l.starts_with(&format!("{c} ")))
        .unwrap_or_else(|| panic!("no row for #{c}:\n{status}"));
    assert!(row.contains("(queued: developer build)"), "{status}");
    assert!(status.contains("2 in progress · 1 queued"), "{status}");
    // A second tick still starts nothing: the cap holds.
    s.tick();
    assert!(!s.live(c));
    s.release();
    s.wait_stopped(&[a, b]);
}

// [#14-AC5]
#[test]
fn a_tick_merges_an_agent_mergeable_pr_into_the_milestone_branch_and_closes_the_issue() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let pr = s.pr(n, "app/export.ts");
    s.approve_review(pr);
    let head = s.agent().pr_get(pr).unwrap().head_sha;
    let report = s.tick();
    let lines = report.lines.join("\n");
    assert!(
        lines.contains(&format!(
            "#{n} next: merge → merged PR #{pr} into milestone/v1-editor, closed #{n}"
        )),
        "{lines}"
    );
    let merges = s.hub().merges();
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!(
        (merges[0].pr, merges[0].head.as_str(), merges[0].by.as_str()),
        (pr, head.as_str(), "agent")
    );
    assert_eq!(s.agent().pr_get(pr).unwrap().state, PrState::Merged);
    assert_eq!(s.agent().issue_get(n).unwrap().state, IssueState::Closed);
    // The event on the issue links the PR.
    let comments = s.agent().comments(n).unwrap();
    let closed = comments
        .iter()
        .find(|c| c.body.contains("\"kind\":\"issue_closed\""))
        .expect("an issue_closed event");
    assert!(
        closed.body.contains(&format!("\"pr\":{pr}")),
        "{}",
        closed.body
    );
    assert!(
        closed.body.contains(&format!("PR #{pr}")),
        "{}",
        closed.body
    );
    assert_eq!(closed.author, "agent");
    // The file landed on the milestone branch, not on main.
    assert!(
        s.agent()
            .file_get(BRANCH, "app/export.ts")
            .unwrap()
            .is_some()
    );
    assert!(
        s.agent()
            .file_get("main", "app/export.ts")
            .unwrap()
            .is_none()
    );
}

// [#14-AC6]
#[test]
fn a_resolved_escalation_starts_a_fresh_run_of_the_role_next_names_on_the_same_branch() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export settings");
    s.start();
    success(s.deps(json!([])));
    let pr = s.pr(n, "app/settings.ts");
    post_event(
        &s.agent(),
        n,
        EventKind::Escalation,
        json!({"action": "open", "question": "Export as zip or tar?"}),
    );
    let report = s.tick();
    assert!(!s.live(n), "{:#?}", report.lines);
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains(&format!("#{n} waiting on human: escalation on PR #{pr}"))),
        "{:#?}",
        report.lines
    );
    let status = s.status();
    assert!(status.contains("awaiting-human"), "{status}");
    assert!(
        status.contains(&format!("(escalation on PR #{pr})")),
        "{status}"
    );

    // The human answers.
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    success(build_cmd::escalation_resolve(
        &s.agent(),
        &s.config,
        &policy,
        n,
        "david",
        &InputFile::new("notes.md", "A zip."),
    ));
    let report = s.tick();
    assert!(s.live(n), "{:#?}", report.lines);
    let record = s.record(n);
    assert_eq!(
        (record.role.as_str(), record.mode.as_deref()),
        ("reviewer", Some("full"))
    );
    assert_eq!(
        git(&s.worktree(n), &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("task/{n}"),
        "the PR's own branch"
    );
    s.release();
    s.wait_stopped(&[n]);
}

// ---------------------------------------------------------------------------
// Keeping up with main

// [#14-AC7]
#[test]
fn main_moving_on_other_files_is_merged_into_the_milestone_branch_and_open_prs_are_untouched() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let pr = s.pr(n, "app/export.ts");
    let before = s.agent().pr_get(pr).unwrap();
    // Main moves: one commit touching only README.md.
    let main = s.hub().put_file("main", "README.md", "app, v2\n").unwrap();
    let report = s.tick();
    let lines = report.lines.join("\n");
    assert!(
        lines.contains("tick: merged main into milestone/v1-editor"),
        "{lines}"
    );
    let merges = s.hub().branch_merges();
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!(
        (
            merges[0].base.as_str(),
            merges[0].head.as_str(),
            merges[0].head_sha.as_str()
        ),
        (BRANCH, "main", main.as_str())
    );
    assert_eq!(
        s.agent().file_get(BRANCH, "README.md").unwrap().as_deref(),
        Some("app, v2\n")
    );
    let after = s.agent().pr_get(pr).unwrap();
    assert_eq!(
        (after.state, &after.head_sha),
        (PrState::Open, &before.head_sha)
    );
    assert!(s.agent().compare(BRANCH, "main").unwrap().ahead_by == 0);
    // No developer was sent to update.
    assert!(
        !s.starts().iter().any(|st| st.1 == "update"),
        "{:?}",
        s.starts()
    );
    s.release();
    s.wait_stopped(&[n]);
}

// [#14-AC8]
#[test]
fn main_editing_the_lines_an_open_pr_edits_holds_the_sync_and_starts_its_developer_in_update() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let pr = s.pr(n, "app/export.ts");
    s.approve_review(pr);
    let milestone_head = s.agent().branch_get(BRANCH).unwrap().unwrap().sha;
    // Conflict on sync: main edits app/export.ts too.
    s.hub()
        .put_file("main", "app/export.ts", "export const fromMain = 1;\n")
        .unwrap();
    let report = s.tick();
    let lines = report.lines.join("\n");
    assert!(lines.contains("held"), "{lines}");
    // The milestone branch is unchanged, and the PR wasn't merged.
    assert_eq!(
        s.agent().branch_get(BRANCH).unwrap().unwrap().sha,
        milestone_head
    );
    assert!(s.hub().branch_merges().is_empty());
    assert!(s.hub().merges().is_empty());
    // The developer of the conflicting PR runs in update mode, to merge main.
    assert!(s.live(n), "{lines}");
    let record = s.record(n);
    assert_eq!(
        (record.role.as_str(), record.mode.as_deref()),
        ("developer", Some("update"))
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.starts().is_empty() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        s.starts(),
        [(
            "developer".to_string(),
            "update".to_string(),
            n,
            "main".to_string(),
            format!("task/{n}")
        )]
    );
    let status = s.status();
    assert!(
        status.contains("Merging main into milestone/v1-editor is held"),
        "{status}"
    );
    s.release();
    s.wait_stopped(&[n]);

    // The developer merges main in and pushes: the sync goes ahead.
    let main = s.agent().branch_get("main").unwrap().unwrap().sha;
    s.hub()
        .push_merge(
            &format!("task/{n}"),
            &main,
            &[(
                "app/export.ts".to_string(),
                "export const fromMain = 1;\nexport const fromPr = 2;\n".to_string(),
            )],
        )
        .unwrap();
    let report = s.tick();
    let lines = report.lines.join("\n");
    assert!(
        lines.contains("tick: merged main into milestone/v1-editor"),
        "{lines}"
    );
}

// ---------------------------------------------------------------------------
// Finishing

/// Two issues merged into the milestone branch by the runner.
fn finished(s: &Setup) -> (u64, u64, u64, u64) {
    let a = s.issue("Campaign list");
    let b = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let pa = s.pr(a, "app/list.ts");
    let pb = s.pr(b, "app/export.ts");
    s.approve_review(pa);
    s.approve_review(pb);
    s.tick();
    for n in [a, b] {
        assert_eq!(s.agent().issue_get(n).unwrap().state, IssueState::Closed);
    }
    s.real_head("the milestone's merged work");
    (a, b, pa, pb)
}

// [#14-AC9]
#[test]
fn every_issue_closed_opens_one_milestone_pr_with_its_table_and_an_integration_review() {
    let s = Setup::new(2, "human");
    let (a, b, pa, pb) = finished(&s);
    let report = s.tick();
    let prs = s.milestone_prs();
    assert_eq!(prs.len(), 1, "{prs:?}");
    let pr = &prs[0];
    let lines = report.lines.join("\n");
    assert!(
        lines.contains(&format!("opened milestone PR #{} into main", pr.number)),
        "{lines}"
    );
    assert_eq!(pr.title, "Milestone v1-editor into main");
    assert!(
        pr.body
            .starts_with("Milestone v1-editor into main\n\n| Issue | Spec hash | PR | QA |\n"),
        "{}",
        pr.body
    );
    for (n, p) in [(a, pa), (b, pb)] {
        assert!(pr.body.contains(&format!("| #{n} | ")), "{}", pr.body);
        assert!(pr.body.contains(&format!(" | #{p} | off |")), "{}", pr.body);
    }
    assert!(
        pr.body.contains(
            "Integration review: integration-reviewer · fake-integration-reviewer · pending"
        ),
        "{}",
        pr.body
    );
    // The integration reviewer runs on it, in its own worktree, checked
    // out (detached) at the PR's head.
    assert!(s.live(pr.number), "{lines}");
    let record = s.record(pr.number);
    assert_eq!(record.role, "integration-reviewer");
    assert_eq!(
        git(&s.worktree(pr.number), &["rev-parse", "HEAD"]),
        pr.head_sha
    );
    // A second tick opens no second PR, and doesn't start another review.
    let report = s.tick();
    assert_eq!(s.milestone_prs().len(), 1);
    assert!(
        !report
            .lines
            .iter()
            .any(|l| l.contains("opened milestone PR")),
        "{:#?}",
        report.lines
    );
    s.release();
    s.wait_stopped(&[pr.number]);
}

// [#14-AC10]
#[test]
fn the_runner_never_merges_a_reviewed_milestone_pr_into_a_human_main() {
    let s = Setup::new(2, "human");
    finished(&s);
    s.tick();
    let pr = s.milestone_prs()[0].clone();
    s.release();
    s.wait_stopped(&[pr.number]);
    // The integration review passes.
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    success(milestone_cmd::review_submit(
        &s.agent(),
        &s.reviewer(),
        &s.config,
        &policy,
        M,
        &pr.head_sha,
        IntegrationVerdict::Passed,
        &InputFile::new("notes.md", "The changes fit together."),
    ));
    let merges = s.hub().merges().len();
    for _ in 0..3 {
        let report = s.tick();
        assert!(
            report
                .lines
                .iter()
                .any(|l| l.contains("waiting on a human to merge it")),
            "{:#?}",
            report.lines
        );
    }
    assert_eq!(s.hub().merges().len(), merges);
    assert_eq!(s.agent().pr_get(pr.number).unwrap().state, PrState::Open);
    let status = s.status();
    assert!(
        status.contains(&format!(
            "Milestone PR #{} into main: integration review passed at {} · waiting on a human \
             to merge it",
            pr.number,
            &pr.head_sha[..7]
        )),
        "{status}"
    );
    let body = s.agent().pr_get(pr.number).unwrap().body;
    assert!(
        body.contains("fake-integration-reviewer · passed at"),
        "{body}"
    );
    // `pr merge` doesn't take it either: it is no issue's PR.
    let refused = failure(build_cmd::pr_merge(
        &s.agent(),
        &s.config,
        &policy,
        pr.number,
        None,
    ));
    assert!(refused.contains("doesn't say which issue"), "{refused}");
    assert_eq!(s.hub().merges().len(), merges);
}

// ---------------------------------------------------------------------------
// Sequencing

// [#14-AC11]
#[test]
fn the_sequencer_records_the_diamond_and_the_last_issue_waits_for_both_middles() {
    let s = Setup::new(4, "human");
    let first = s.issue("Data model");
    let left = s.issue("Export");
    let right = s.issue("Import");
    let last = s.issue("Sync");
    s.start();
    fs::write(
        s.dir.path().join("deps.json"),
        json!({"edges": [
            {"issue": left, "blocked_by": [first]},
            {"issue": right, "blocked_by": [first]},
            {"issue": last, "blocked_by": [left, right]},
        ]})
        .to_string(),
    )
    .unwrap();
    // Nothing has edges: the sequencer runs first, alone.
    let report = s.tick();
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains(&format!("#{first} sequencer → started"))),
        "{:#?}",
        report.lines
    );
    s.wait_stopped(&[first]);
    let agent = s.agent();
    assert_eq!(agent.blockers(left).unwrap(), [first]);
    assert_eq!(agent.blockers(right).unwrap(), [first]);
    assert_eq!(agent.blockers(last).unwrap(), [left, right]);
    assert!(agent.blockers(first).unwrap().is_empty());
    s.release();

    // The developers started so far, in issue order (runs started in one
    // tick start at once).
    let developer_starts = |s: &Setup| -> Vec<u64> {
        let mut v: Vec<u64> = s
            .starts()
            .into_iter()
            .filter(|st| st.0 == "developer")
            .map(|st| st.2)
            .collect();
        v.sort_unstable();
        v
    };
    s.tick();
    s.wait_stopped(&[first, left, right, last]);
    assert_eq!(developer_starts(&s), [first]);
    // The first merges: both middles start, the last waits.
    agent.issue_set_state(first, IssueState::Closed).unwrap();
    s.tick();
    s.wait_stopped(&[first, left, right, last]);
    assert_eq!(developer_starts(&s), [first, left, right]);
    // One middle merged: the last still waits.
    agent.issue_set_state(left, IssueState::Closed).unwrap();
    let report = s.tick();
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains(&format!("#{last} blocked by #{right}"))),
        "{:#?}",
        report.lines
    );
    s.wait_stopped(&[first, left, right, last]);
    let mut expected = vec![first, left, right, right];
    expected.sort_unstable();
    assert_eq!(developer_starts(&s), expected);
    // Both merged: the last starts.
    agent.issue_set_state(right, IssueState::Closed).unwrap();
    s.tick();
    s.wait_stopped(&[first, left, right, last]);
    assert_eq!(developer_starts(&s).last(), Some(&last));
    assert_eq!(
        developer_starts(&s).iter().filter(|n| **n == last).count(),
        1,
        "the last started once, at the end"
    );
    // The sequencer ran once.
    assert_eq!(
        s.starts().iter().filter(|st| st.0 == "sequencer").count(),
        1
    );
}

#[test]
fn deps_submit_refuses_a_cycle_and_edges_outside_the_milestone_adding_nothing() {
    let s = Setup::new(2, "human");
    let a = s.issue("A");
    let b = s.issue("B");
    let outside = s
        .agent()
        .issue_create(&NewIssue {
            title: "elsewhere".into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    success(s.deps(json!([{"issue": b, "blocked_by": [a]}])));
    let refused = failure(s.deps(json!([{"issue": a, "blocked_by": [b]}])));
    assert!(
        refused.contains(&format!("the edges make a cycle: {a} → {b} → {a}")),
        "{refused}"
    );
    let refused = failure(s.deps(json!([{"issue": a, "blocked_by": [outside]}])));
    assert!(refused.contains("not in the milestone"), "{refused}");
    assert!(s.agent().blockers(a).unwrap().is_empty());
    assert_eq!(s.agent().blockers(b).unwrap(), [a]);
}

// ---------------------------------------------------------------------------
// Resilience and the runner

// [#14-AC13]
#[test]
fn a_runner_killed_after_one_start_is_picked_up_by_a_new_runner_that_starts_only_the_other() {
    let s = Setup::new(2, "human");
    let a = s.issue("Campaign list");
    let b = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    // A runner process dies right after its first start, mid-tick.
    let out = Command::new(DEVLORE)
        .env("PATH", no_orca::path())
        .args(["milestone", "run", M, "--once"])
        .current_dir(s.repo())
        .env("HOME", s.home())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("DEVLORE_RUN")
        .env("DEVLORE_TEST_FAKE_FORGE", s.dir.path().join("forge.json"))
        .env("DEVLORE_TEST_RUNNER_ABORT_AFTER_START", "1")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(!out.status.success(), "the runner was meant to die");
    assert!(s.live(a), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!s.live(b));
    let first = s.record(a);

    // A new runner: it leaves the live run alone and starts only #b.
    let report = s.tick();
    assert!(s.live(b), "{:#?}", report.lines);
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains(&format!("tick: #{a} run still live"))),
        "{:#?}",
        report.lines
    );
    assert_eq!(s.record(a), first, "the first run is untouched");
    assert!(s.live(a));
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.starts().len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", s.starts());
        std::thread::sleep(Duration::from_millis(50));
    }
    let started: Vec<u64> = s.starts().iter().map(|st| st.2).collect();
    assert_eq!(started, [a, b]);
    s.release();
    s.wait_stopped(&[a, b]);
}

#[test]
fn one_runner_per_milestone_and_overlapping_ticks_keep_the_cap() {
    let s = Setup::new(2, "human");
    let issues = [s.issue("A"), s.issue("B"), s.issue("C")];
    s.start();
    success(s.deps(json!([])));
    // A runner holds the milestone: a second one is refused.
    s.with_ctx(|ctx| {
        let _held = RunnerLock::acquire(ctx, M).unwrap();
        let stop = AtomicBool::new(false);
        let refused = failure(milestone_cmd::run(
            ctx,
            &RunOptions {
                once: true,
                interval: None,
                stop: &stop,
            },
            &mut |_| {},
        ));
        assert!(
            refused.contains("another runner is running milestone v1-editor"),
            "{refused}"
        );
        assert!(milestone_cmd::tick(ctx).is_err());
    });
    // Ticks from two threads at once: at most two runs ever start.
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| s.with_ctx(|ctx| milestone_cmd::tick(ctx).is_ok())))
            .collect();
        let ran: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(ran.iter().any(|r| *r), "{ran:?}");
    });
    let live: Vec<u64> = issues.iter().copied().filter(|n| s.live(*n)).collect();
    assert_eq!(live.len(), 2, "{live:?}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.starts().len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", s.starts());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(s.starts().len(), 2, "{:?}", s.starts());
    s.release();
    s.wait_stopped(&issues);
}

#[test]
fn run_stops_after_the_current_tick_when_asked() {
    let s = Setup::new(2, "human");
    let a = s.issue("A");
    s.start();
    success(s.deps(json!([])));
    let stop = AtomicBool::new(true);
    let mut lines = Vec::new();
    let out = s.with_ctx(|ctx| {
        success(milestone_cmd::run(
            ctx,
            &RunOptions {
                once: false,
                interval: Some(Duration::from_secs(3600)),
                stop: &stop,
            },
            &mut |l| lines.push(l.to_string()),
        ))
    });
    assert!(out.contains("after 1 tick"), "{out}");
    assert!(lines.iter().any(|l| l.contains("→ started")), "{lines:?}");
    s.release();
    s.wait_stopped(&[a]);
}

#[test]
fn ctrl_c_ends_the_runner_process_after_its_tick() {
    let s = Setup::new(2, "human");
    let a = s.issue("A");
    s.start();
    success(s.deps(json!([])));
    let mut child = Command::new(DEVLORE)
        .env("PATH", no_orca::path())
        .args(["milestone", "run", M])
        .current_dir(s.repo())
        .env("HOME", s.home())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("DEVLORE_RUN")
        .env("DEVLORE_TEST_FAKE_FORGE", s.dir.path().join("forge.json"))
        .env("NO_COLOR", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for its first tick to start #a, then Ctrl-C it while it sleeps.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.live(a) {
        assert!(Instant::now() < deadline, "the runner never started #{a}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let lock = s.home().join("wt/app/.milestone-v1-editor.lock");
    while !fs::read_to_string(&lock)
        .unwrap_or_default()
        .contains("next_tick\":\"")
    {
        assert!(
            Instant::now() < deadline,
            "the runner never finished its tick"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = s.status();
    assert!(status.contains("Next tick in "), "{status}");
    assert!(signal::kill_pid("INT", child.id()));
    let deadline = Instant::now() + Duration::from_secs(10);
    let code = loop {
        if let Some(code) = child.try_wait().unwrap() {
            break code;
        }
        assert!(Instant::now() < deadline, "the runner didn't stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        code.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("Stopped the runner of milestone v1-editor after 1 tick."),
        "{stdout}"
    );
    // The run it started is untouched by its exit.
    assert!(s.live(a));
    s.release();
    s.wait_stopped(&[a]);
}

/// `milestone start` and `configure` are the human's decisions: refused in
/// a launched agent run before anything is read or written. The
/// sequencer's `deps submit` runs there.
#[test]
fn start_and_configure_are_refused_in_a_launched_run_and_deps_submit_is_not() {
    let s = Setup::new(2, "human");
    let a = s.issue("A");
    let before = s
        .agent()
        .milestone_get(&MilestoneRef::Number(s.milestone))
        .unwrap()
        .description;
    fs::write(s.dir.path().join("deps.json"), "{\"edges\": []}").unwrap();
    let run = |args: &[&str]| {
        Command::new(DEVLORE)
            .env("PATH", no_orca::path())
            .args(args)
            .current_dir(s.repo())
            .env("HOME", s.home())
            .env_remove("XDG_CONFIG_HOME")
            .env("DEVLORE_TEST_FAKE_FORGE", s.dir.path().join("forge.json"))
            .env("DEVLORE_RUN", format!("{a}:developer"))
            .env("NO_COLOR", "1")
            .output()
            .unwrap()
    };
    let refusal = "human decisions can't be recorded from a launched agent run; ask the human";
    for args in [
        &["milestone", "start", M][..],
        &["milestone", "configure", M, "--merge", "agent"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(refusal),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(s.agent().branch_get(BRANCH).unwrap().is_none());
    assert_eq!(
        s.agent()
            .milestone_get(&MilestoneRef::Number(s.milestone))
            .unwrap()
            .description,
        before
    );
    let deps = s.dir.path().join("deps.json");
    let out = run(&[
        "milestone",
        "deps",
        "submit",
        M,
        "--file",
        deps.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("Sequenced: #{a}")));
}

/// A run that outlives its issue (closed while the run is live) still
/// counts against `max_parallel_issues`.
#[test]
fn a_live_run_of_a_closed_issue_still_counts_against_the_cap() {
    let s = Setup::new(2, "human");
    let a = s.issue("A");
    let b = s.issue("B");
    s.start();
    success(s.deps(json!([])));
    s.tick();
    assert!(s.live(a) && s.live(b));
    s.agent().issue_set_state(a, IssueState::Closed).unwrap();
    let c = s.issue("C");
    let d = s.issue("D");
    success(s.deps(json!([])));
    let report = s.tick();
    assert!(!s.live(c) && !s.live(d), "{:#?}", report.lines);
    assert!(
        report
            .lines
            .iter()
            .any(|l| l.contains(&format!("#{c} next: developer build → queued"))),
        "{:#?}",
        report.lines
    );
    s.release();
    s.wait_stopped(&[a, b]);
}

/// `start` adopts an unrecorded `milestone/<slug>` only when it has nothing
/// main lacks: the milestone starts at main's head.
#[test]
fn start_refuses_an_unrecorded_branch_with_commits_main_lacks() {
    let s = Setup::new(2, "human");
    s.hub()
        .branch_with_commit(BRANCH, "main", "planted.ts", 3)
        .unwrap();
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    let refused = failure(milestone_cmd::start(&s.agent(), &policy, M));
    assert!(
        refused.contains("already exists with 1 commit main lacks"),
        "{refused}"
    );
    let ms = s
        .agent()
        .milestone_get(&MilestoneRef::Number(s.milestone))
        .unwrap();
    assert_eq!(read_block(&ms.description), BlockRead::Absent);
}

/// An issue PR can't come from the default branch or a milestone branch,
/// where it would pose as the sync PR or the milestone PR.
#[test]
fn pr_open_refuses_a_head_on_main_or_a_milestone_branch() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    s.hub()
        .branch_with_commit("milestone/other", BRANCH, "x.ts", 3)
        .unwrap();
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    for head in ["main", "milestone/other", BRANCH] {
        let r = failure(build_cmd::pr_open(
            &s.agent(),
            &s.config,
            &policy,
            n,
            head,
            None,
            None,
        ));
        assert!(
            r.contains("never the default branch or a milestone branch"),
            "{head}: {r}"
        );
    }
    assert!(s.agent().pr_list(&PrQuery::default()).unwrap().is_empty());
}

/// `configure` doesn't trust a recorded branch that fails the checks, and
/// says so.
#[test]
fn configure_says_when_it_ignores_a_bad_recorded_branch() {
    let s = Setup::new(2, "human");
    s.agent()
        .milestone_edit(
            &MilestoneRef::Number(s.milestone),
            "<!-- devlore:milestone v1 {\"branch\":\"main\"} -->",
        )
        .unwrap();
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    let out = success(milestone_cmd::configure(
        &s.agent(),
        &policy,
        M,
        Merger::Human,
    ));
    assert!(out.contains("Issue PRs into milestone/v1-editor"), "{out}");
    assert!(
        out.contains("Note: the milestone's recorded branch is the default branch"),
        "{out}"
    );
}

/// A sync that doesn't go through (here a conflict with work already on
/// the milestone branch) holds this tick's issue merges.
#[test]
fn a_failed_sync_holds_the_ticks_merges() {
    let s = Setup::new(2, "human");
    let n = s.issue("Export campaign");
    s.start();
    success(s.deps(json!([])));
    let pr = s.pr(n, "app/export.ts");
    s.approve_review(pr);
    // Main and the milestone branch both changed app/shared.ts: no open
    // PR touches it, so the sync runs, and the forge reports a conflict.
    s.hub()
        .put_file(BRANCH, "app/shared.ts", "milestone\n")
        .unwrap();
    s.hub().put_file("main", "app/shared.ts", "main\n").unwrap();
    let report = s.tick();
    let lines = report.lines.join("\n");
    assert!(
        lines.contains("conflicts with work already merged"),
        "{lines}"
    );
    assert!(
        lines.contains(&format!("#{n} next: merge → held")),
        "{lines}"
    );
    assert!(s.hub().merges().is_empty());
    assert_eq!(s.agent().pr_get(pr).unwrap().state, PrState::Open);
    assert_eq!(s.agent().issue_get(n).unwrap().state, IssueState::Open);
}

/// Two milestones never share a branch.
#[test]
fn start_refuses_a_branch_another_milestone_records() {
    let s = Setup::new(2, "human");
    let other = s.hub().create_milestone(
        "V1 Editor",
        "<!-- devlore:milestone v1 {\"branch\":\"milestone/v1-editor\"} -->",
    );
    let policy = |forge: &dyn Forge, b: &str, t: Option<&str>| s.policy(forge, b, t);
    let refused = failure(milestone_cmd::start(
        &s.agent(),
        &policy,
        &s.milestone.to_string(),
    ));
    assert!(
        refused.contains(&format!("is already milestone `V1 Editor` (#{other})'s")),
        "{refused}"
    );
    assert!(s.agent().branch_get(BRANCH).unwrap().is_none());
}

/// The milestone PR flags a change to `.devlore/config.yaml` on the
/// milestone branch, above everything else.
#[test]
fn the_milestone_pr_flags_a_policy_change_on_the_milestone_branch() {
    let s = Setup::new(2, "human");
    finished(&s);
    let shared = s.agent().file_get(BRANCH, CONFIG).unwrap().unwrap();
    s.hub()
        .put_file(BRANCH, CONFIG, &format!("{shared}# loosened\n"))
        .unwrap();
    s.tick();
    let prs = s.milestone_prs();
    assert_eq!(prs.len(), 1, "{prs:?}");
    assert!(
        prs[0].body.starts_with(
            "Milestone v1-editor into main\n\n**Policy change:** this milestone changes \
             `.devlore/config.yaml`."
        ),
        "{}",
        prs[0].body
    );
    s.release();
    s.wait_stopped(&[prs[0].number]);
}

/// The integration reviewer's worktree is checked out at the milestone
/// PR's head before every review, also when it is left at an older commit;
/// a head that can't be checked out starts nothing, and says why.
#[test]
fn the_integration_review_runs_at_the_milestone_prs_head() {
    let s = Setup::new(2, "human");
    finished(&s);
    s.tick();
    let pr = s.milestone_prs()[0].clone();
    let wt = s.worktree(pr.number);
    assert!(s.live(pr.number));
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), pr.head_sha);
    s.release();
    s.wait_stopped(&[pr.number]);
    fs::remove_file(s.dir.path().join("release")).unwrap();

    // The PR moves on; the worktree is still at the old head.
    let newer = s.real_head("a fix on the milestone branch");
    assert_eq!(s.agent().pr_get(pr.number).unwrap().head_sha, newer);
    assert_ne!(git(&wt, &["rev-parse", "HEAD"]), newer);
    let report = s.tick();
    assert!(s.live(pr.number), "{:#?}", report.lines);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), newer);
    s.release();
    s.wait_stopped(&[pr.number]);

    // A head the checkout doesn't have: nothing starts, and it says why.
    let fake = s.hub().push_commit(BRANCH).unwrap();
    let report = s.tick();
    assert!(!s.live(pr.number));
    let lines = report.lines.join("\n");
    assert!(
        lines.contains(&format!(
            "milestone PR #{}: integration-reviewer → not started: refused: can't check",
            pr.number
        )),
        "{lines}"
    );
    assert!(lines.contains(&fake), "{lines}");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), newer);
}
