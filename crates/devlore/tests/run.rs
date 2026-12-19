//! `contract` tests for issue #12's `devlore run` commands and the `local`
//! launcher: each command runs in-process against the fake forge, in a
//! temporary git repository, with the real `devlore` binary as the run's
//! supervisor and shell scripts as fake agents. Every test stops what it
//! started (see [`Cleanup`]), and waits by polling with a deadline.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use devlore::Output;
use devlore::build_cmd::PolicyFn;
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::run_cmd::{self, RunEnv};
use devlore_core::config::model::Agent;
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_core::run::{Outcome, RunRecord};
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{Forge, NewComment, NewIssue, Permission};
use devlore_launch::process_alive;
use fs4::FileExt;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);
const SUPERVISOR: &str = env!("CARGO_BIN_EXE_devlore");
const CONFIG: &str = ".devlore/config.yaml";
const MAIN_YAML: &str = "\
version: 1
extends: base
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
workflow: { qa: false, drift_check: false }
";

fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch_with(
        Inputs::default(),
        Path::new(FIXTURES),
        Source::Bundled,
        forge,
        branch,
        text,
    )?
    .config)
}
const POLICY: PolicyFn<'static> = &policy;

/// A command's result as the terminal shows it.
#[derive(Debug)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(result: Result<Output, Failure>) -> Run {
    match result {
        Ok(out) => Run {
            code: if out.success { 0 } else { 1 },
            stdout: out.stdout,
            stderr: out.stderr,
        },
        Err(Failure::Message(m)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("error: {m}\n"),
        },
        Err(Failure::Rendered(t)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("{t}\n"),
        },
        Err(Failure::Silent) => Run {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

fn ok(result: Result<Output, Failure>) -> Run {
    let r = run(result);
    assert_eq!(r.code, 0, "command failed: {r:?}");
    r
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Polls `check` every 25 ms until it holds or `secs` pass.
fn wait_until(secs: u64, what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(check(), "timed out after {secs}s waiting for {what}");
}

/// A fake agent: a shell script with `body` after the shebang.
fn agent_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Sleeps `$1`… after reading its prompt: a long-running agent.
const SLEEPER: &str = "cat > /dev/null\necho \"agent up in $PWD\"\nsleep 60";

struct World {
    tmp: TempDir,
    repo: PathBuf,
    hub: FakeHub,
    agent: FakeForge,
    david: FakeForge,
    config: Config,
    env: RunEnv,
}

impl World {
    /// A repository with one commit on `main`, the fake forge with `main`'s
    /// shared config, and a worktree config whose `fake` agent runs
    /// `script` (a fake agent body). `extra` YAML is appended.
    fn new(script: &str, extra: &str) -> World {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        fs::write(repo.join("README.md"), "app\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let agents = tmp.path().join("agents");
        fs::create_dir(&agents).unwrap();
        let script = agent_script(&agents, "fake-agent", script);
        let yaml = format!(
            "\
version: 1
extends: base
forge: {{ kind: github, repo: acme/app }}
identities:
  agent: {{ user: agent }}
  reviewer: {{ user: reviewer }}
workflow: {{ qa: false, drift_check: false }}
roles:
  developer: {{ agent: fake, via: launcher }}
  reviewer: {{ agent: fake, via: launcher }}
  tie-breaker: {{ agent: fake, via: subagent }}
agents:
  fake: {{ command: \"'{}' --headless\" }}
paths: {{ worktrees: ~/wt, cache: ~/cache }}
{extra}",
            script.display()
        );
        let inputs = Inputs {
            project: Some(FileInput {
                path: CONFIG.into(),
                id: CONFIG.into(),
                text: yaml,
            }),
            ..Inputs::default()
        };
        let config = match config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled)
        {
            Ok(r) => r.config,
            Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
            Err(Failure::Silent) => panic!("config failed"),
        };
        let hub = FakeHub::new();
        hub.put_file("main", CONFIG, MAIN_YAML).unwrap();
        hub.set_permission("david", Permission::Write);
        let env = RunEnv {
            cwd: repo.clone(),
            home: Some(tmp.path().to_path_buf()),
            supervisor: PathBuf::from(SUPERVISOR),
            content: Source::Bundled,
            default_cache: None,
            stop_grace: Duration::from_secs(5),
            orca: None,
        };
        World {
            agent: hub.login("agent"),
            david: hub.login("david"),
            hub,
            tmp,
            repo,
            config,
            env,
        }
    }

    fn post_event(&self, forge: &FakeForge, n: u64, kind: EventKind, fields: Value) {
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

    /// "Export campaign", its spec approved by david: `next` asks for the
    /// developer in `build` mode.
    fn approved_issue(&self) -> u64 {
        let body = "The spec of Export campaign.";
        let issue = self
            .agent
            .issue_create(&NewIssue {
                title: "Export campaign".into(),
                body: body.into(),
                ..NewIssue::default()
            })
            .unwrap();
        let hash = body_hash(body);
        self.post_event(
            &self.agent,
            issue.number,
            EventKind::ReviewRequest,
            json!({"hash": hash, "round": 1}),
        );
        self.post_event(
            &self.david,
            issue.number,
            EventKind::SpecApproval,
            json!({"hash": hash, "by": "david"}),
        );
        issue.number
    }

    fn start(&self, n: u64) -> Run {
        run(self.start_with(n, None, None))
    }

    fn start_with(
        &self,
        n: u64,
        role: Option<&str>,
        mode: Option<&str>,
    ) -> Result<Output, Failure> {
        run_cmd::start(&self.agent, &self.config, POLICY, &self.env, n, role, mode)
    }

    fn status(&self, n: u64) -> String {
        ok(run_cmd::status(&self.config, &self.env, Some(n))).stdout
    }

    /// The STATE cell of issue `n`'s row.
    fn state(&self, n: u64) -> String {
        let text = self.status(n);
        let row = text.lines().nth(1).unwrap_or_default().to_string();
        ["live", "stopped", "no run"]
            .into_iter()
            .find(|s| row.contains(&format!("  {s}  ")) || row.ends_with(s))
            .unwrap_or("?")
            .to_string()
    }

    fn wait_stopped(&self, n: u64) {
        wait_until(15, "the run to stop", || self.state(n) == "stopped");
    }

    fn worktree(&self, n: u64) -> PathBuf {
        self.tmp.path().join(format!("wt/app/{n}"))
    }

    fn record_path(&self, n: u64) -> PathBuf {
        run_cmd::record_path(&self.config, &self.env, n).unwrap()
    }

    fn record(&self, n: u64) -> RunRecord {
        RunRecord::from_json(&fs::read_to_string(self.record_path(n)).unwrap()).unwrap()
    }

    fn logs(&self, n: u64) -> Vec<PathBuf> {
        let dir = self.tmp.path().join(format!("cache/runs/app/{n}"));
        let mut logs: Vec<PathBuf> = fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        logs.sort();
        logs
    }

    /// Stops issue `n`'s run when dropped, so a failing test leaves no
    /// agent behind.
    fn cleanup(&self, n: u64) -> Cleanup<'_> {
        Cleanup { world: self, n }
    }
}

struct Cleanup<'a> {
    world: &'a World,
    n: u64,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = run_cmd::stop(&self.world.config, &self.world.env, self.n);
    }
}

/// `path` as the commands show it, the home directory as `~`.
fn tilde(w: &World, path: &Path) -> String {
    match path.strip_prefix(w.tmp.path()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Whether another process holds the lock on `path`.
fn lock_held(path: &Path) -> bool {
    let file = fs::File::open(path).unwrap();
    matches!(FileExt::try_lock(&file), Err(fs4::TryLockError::WouldBlock))
}

// ---------------------------------------------------------------------------
// Worktrees

// [#12-AC2]
#[test]
fn start_creates_the_worktree_on_the_task_branch_from_the_default_branch() {
    let w = World::new("cat > prompt.txt\necho done", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    let wt = w.worktree(n);
    let branch = format!("task/{n}-export-campaign");
    assert_eq!(
        out.stdout.lines().next().unwrap(),
        format!("Worktree  ~/wt/app/{n}  ({branch}, from main)")
    );
    assert_eq!(git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(&w.repo, &["rev-parse", "main"])
    );
    // A linked worktree, not the main checkout.
    assert_ne!(
        git(&wt, &["rev-parse", "--git-dir"]),
        git(&wt, &["rev-parse", "--git-common-dir"])
    );
    w.wait_stopped(n);
    // The agent read the role, then the `next` action as JSON.
    let prompt = fs::read_to_string(wt.join("prompt.txt")).unwrap();
    assert!(prompt.starts_with("# Developer"), "{prompt}");
    let last: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    assert_eq!(last["action"], "run-role");
    assert_eq!(last["role"], "developer");
    assert_eq!(last["mode"], "build");
    assert_eq!(last["agent"], "fake");
}

// [#12-AC2]
#[test]
fn start_creates_the_task_branch_from_the_prs_target_branch() {
    let mut w = World::new("cat > /dev/null", "");
    let n = w.approved_issue();
    // The PR targets `main`; the default branch has since become
    // `develop`, which is ahead of it.
    let branch = format!("task/{n}-export-campaign");
    w.hub
        .branch_with_commit(&branch, "main", "app/export.ts", 10)
        .unwrap();
    ok(devlore::build_cmd::pr_open(
        &w.agent, &w.config, POLICY, n, &branch, None, None,
    ));
    w.hub
        .branch_with_commit("develop", "main", "d.txt", 1)
        .unwrap();
    git(&w.repo, &["checkout", "--quiet", "-b", "develop"]);
    fs::write(w.repo.join("d.txt"), "d\n").unwrap();
    git(&w.repo, &["add", "."]);
    git(&w.repo, &["commit", "--quiet", "-m", "develop"]);
    git(&w.repo, &["checkout", "--quiet", "main"]);
    w.config.forge.as_mut().unwrap().default_branch = Some("develop".into());

    let _c = w.cleanup(n);
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains(&format!("({branch}, from main)")),
        "{}",
        out.stdout
    );
    // `next` asked for the reviewer's full review.
    assert!(
        out.stdout.contains("Run       reviewer · full · fake"),
        "{}",
        out.stdout
    );
    let wt = w.worktree(n);
    assert_eq!(git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(&w.repo, &["rev-parse", "main"])
    );
}

#[test]
fn start_refuses_a_worktree_inside_the_main_checkout() {
    let w = World::new("cat > /dev/null", "");
    let mut w = w;
    w.config.paths.as_mut().unwrap().worktrees = Some(w.repo.join("wt").display().to_string());
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("is in the main checkout"),
        "{}",
        out.stderr
    );
    assert!(!w.repo.join("wt").join("app").exists());
}

// ---------------------------------------------------------------------------
// Runs and liveness

// [#12-AC3]
#[test]
fn start_returns_with_the_record_written_and_its_lock_held() {
    let w = World::new("cat > /dev/null\nsleep 5", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");

    let record = w.record(n);
    assert_eq!(record.launcher, "local");
    assert_eq!(record.issue, n);
    assert_eq!(record.role, "developer");
    assert_eq!(record.mode.as_deref(), Some("build"));
    assert_eq!(record.agent, "fake");
    assert!(record.end.is_none());
    let pid = record.pid.unwrap();
    assert!(process_alive(pid));
    assert!(lock_held(&w.record_path(n)));
    assert_eq!(w.state(n), "live");

    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[1],
        format!("Run       developer · build · fake  (pid {pid})")
    );
    let log = lines[2]
        .strip_prefix("Log       ~/cache/runs/app/")
        .unwrap();
    assert!(log.starts_with(&format!("{n}/")), "{log}");
    assert!(log.ends_with("-developer.log"), "{log}");
}

// [#12-AC4]
#[test]
fn an_agent_that_exits_3_leaves_a_stopped_run_with_its_exit_status_and_log() {
    let w = World::new(
        "cat > /dev/null\necho 'agent output: exporting'\necho 'agent warning' >&2\nexit 3",
        "",
    );
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);

    let status = w.status(n);
    assert!(status.contains(&format!("#{n}: exit status 3")), "{status}");
    assert_eq!(
        w.record(n).end.unwrap().outcome,
        Outcome::Exited { code: 3 }
    );
    let log = ok(run_cmd::log(&w.config, &w.env, n)).stdout;
    assert!(log.contains("agent output: exporting"), "{log}");
    assert!(log.contains("agent warning"), "{log}");
}

#[test]
fn a_crashed_agent_exiting_137_is_stopped_with_that_status() {
    let w = World::new("cat > /dev/null\necho halfway\nexit 137", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    assert!(
        w.status(n).contains(&format!("#{n}: exit status 137")),
        "{}",
        w.status(n)
    );
    assert!(
        ok(run_cmd::log(&w.config, &w.env, n))
            .stdout
            .contains("halfway")
    );
}

// [#12-AC5]
#[test]
fn killing_the_supervisor_frees_the_lock_and_the_run_counts_as_stopped() {
    let w = World::new(SLEEPER, "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    assert_eq!(w.state(n), "live");
    let record = w.record(n);
    let supervisor = record.supervisor.unwrap();
    let status = Command::new("kill")
        .args(["-KILL", &supervisor.to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    w.wait_stopped(n);
    assert!(!lock_held(&w.record_path(n)));
    // The watchdog ended the orphaned agent: nothing keeps working in the
    // worktree.
    let agent = record.pid.unwrap();
    wait_until(10, "the agent to exit", || !process_alive(agent));
    assert!(
        w.status(n)
            .contains("its supervisor ended without recording how the run ended"),
        "{}",
        w.status(n)
    );
}

#[test]
fn a_stale_record_with_no_lock_holder_counts_as_stopped_and_is_reused() {
    let w = World::new("cat > /dev/null\necho second run", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    // As after a reboot: a worktree, and a record no process holds.
    git(
        &w.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            &format!("task/{n}-export-campaign"),
            w.worktree(n).to_str().unwrap(),
        ],
    );
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    let path = w.record_path(n);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        json!({"launcher": "local", "issue": n, "role": "developer", "mode": "build",
               "agent": "fake", "pid": dead, "pgid": dead, "started": "2026-12-20T10:15:00Z",
               "log": "/nowhere.log"})
        .to_string(),
    )
    .unwrap();
    assert_eq!(w.state(n), "stopped");

    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("reused"), "{}", out.stdout);
    w.wait_stopped(n);
    assert!(
        ok(run_cmd::log(&w.config, &w.env, n))
            .stdout
            .contains("second run")
    );
}

// [#12-AC6]
#[test]
fn a_second_start_reuses_the_worktree_and_keeps_uncommitted_files() {
    let w = World::new("cat > /dev/null\necho run >> notes.txt", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let first = w.record(n);
    let wt = w.worktree(n);
    assert_eq!(fs::read_to_string(wt.join("notes.txt")).unwrap(), "run\n");

    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout.lines().next().unwrap(),
        format!("Worktree  ~/wt/app/{n}  (task/{n}-export-campaign, reused)")
    );
    w.wait_stopped(n);
    // The earlier run's file is still there, and the new run added to it.
    assert_eq!(
        fs::read_to_string(wt.join("notes.txt")).unwrap(),
        "run\nrun\n"
    );
    assert_ne!(w.record(n).supervisor, first.supervisor);
}

#[test]
fn each_run_gets_its_own_log_even_within_one_second() {
    // A run started again at once (a crash, retried) has the same stamp
    // and role: it must not write into the earlier run's log.
    let w = World::new("cat > /dev/null\necho \"run in $PWD\"", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let first = w.record(n).log;
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let second = w.record(n).log;
    assert_ne!(first, second);
    let logs = w.logs(n);
    assert_eq!(logs.len(), 2, "{logs:?}");
    for log in [&first, &second] {
        let text = fs::read_to_string(log).unwrap();
        assert_eq!(text.matches("run in ").count(), 1, "{log}: {text}");
    }
    // `run log` shows the latest run's.
    let shown = ok(run_cmd::log(&w.config, &w.env, n)).stdout;
    assert_eq!(shown, fs::read_to_string(&second).unwrap());
}

// [#12-AC7]
#[test]
fn stop_ends_the_agent_and_its_child_and_records_stopped_by_user() {
    let w = World::new(
        "cat > /dev/null\nsleep 300 &\necho $! > child.pid\necho $$ > agent.pid\nwait",
        "",
    );
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    let wt = w.worktree(n);
    wait_until(10, "the agent's child", || {
        fs::read_to_string(wt.join("child.pid")).is_ok_and(|s| s.ends_with('\n'))
    });
    let child: u32 = fs::read_to_string(wt.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let agent = w.record(n).pid.unwrap();
    assert!(process_alive(child) && process_alive(agent));

    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert_eq!(
        out.stdout,
        format!("Stopped developer · build · fake in ~/wt/app/{n}: stopped by user\n")
    );
    wait_until(10, "the agent and its child to exit", || {
        !process_alive(agent) && !process_alive(child)
    });
    assert_eq!(w.record(n).end.unwrap().outcome, Outcome::StoppedByUser);
    assert_eq!(w.state(n), "stopped");
    assert!(w.status(n).contains(&format!("#{n}: stopped by user")));
    // Nothing left to stop.
    assert!(
        ok(run_cmd::stop(&w.config, &w.env, n))
            .stdout
            .starts_with("No live run in")
    );
}

#[test]
fn an_agent_that_exits_by_itself_after_the_stop_marker_is_recorded_as_it_exited() {
    // `run stop` writes its marker just before the SIGTERM: an agent that
    // exits on its own in between is recorded with its own status, not
    // `stopped by user`.
    let w = World::new(
        "cat > /dev/null\nwhile [ ! -e go ]; do sleep 0.05; done\nexit 0",
        "",
    );
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    let marker = w.record_path(n).with_file_name("stop-requested");
    fs::write(&marker, b"").unwrap();
    fs::write(w.worktree(n).join("go"), b"").unwrap();
    w.wait_stopped(n);
    assert_eq!(
        w.record(n).end.unwrap().outcome,
        Outcome::Exited { code: 0 }
    );
    assert!(
        w.status(n).contains(&format!("#{n}: exit status 0")),
        "{}",
        w.status(n)
    );
    // The supervisor cleared the marker: no later run misreads it.
    assert!(!marker.exists());
}

#[test]
fn an_agent_that_handles_sigterm_and_exits_0_is_recorded_with_exit_status_0() {
    let w = World::new(
        "trap 'exit 0' TERM\ncat > /dev/null\nsleep 60 &\necho up > trapped\nwait",
        "",
    );
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    // Its handler is in place before `run stop` signals it.
    let trapped = w.worktree(n).join("trapped");
    wait_until(10, "the agent's handler", || {
        fs::read_to_string(&trapped).is_ok_and(|s| s.ends_with('\n'))
    });
    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert_eq!(
        out.stdout,
        format!("Stopped developer · build · fake in ~/wt/app/{n}: exit status 0\n")
    );
    assert_eq!(
        w.record(n).end.unwrap().outcome,
        Outcome::Exited { code: 0 }
    );
}

// [#12-AC8]
#[test]
fn a_second_start_while_a_run_is_live_is_refused_and_starts_nothing() {
    let w = World::new(SLEEPER, "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    let before = w.record(n);
    let logs = w.logs(n);

    let out = run(w.start_with(n, Some("developer"), Some("fix")));
    assert_eq!(out.code, 1);
    let lines: Vec<&str> = out.stderr.lines().collect();
    assert_eq!(lines[0], format!("refused: a run is live in ~/wt/app/{n}"));
    assert!(
        lines[1].starts_with("  developer · build · fake · started ")
            && lines[1].ends_with(&format!(" sec ago · pid {}", before.pid.unwrap())),
        "{}",
        lines[1]
    );
    assert_eq!(
        lines[2],
        format!("Wait for it, or stop it with: devlore run stop {n}")
    );
    assert_eq!(lines.len(), 3, "{}", out.stderr);
    assert_eq!(w.record(n), before);
    assert_eq!(w.logs(n), logs);
}

// [#12-AC8]
#[test]
fn a_record_whose_lock_cant_be_checked_counts_as_live_and_start_is_refused() {
    let w = World::new("cat > /dev/null", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let logs = w.logs(n);
    // A record that can't even be opened: a symlink to itself.
    let path = w.record_path(n);
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&path, &path).unwrap();

    let out = run(w.start_with(n, None, None));
    assert_eq!(out.code, 1, "{out:?}");
    let lines: Vec<&str> = out.stderr.lines().collect();
    assert_eq!(lines[0], format!("refused: a run is live in ~/wt/app/{n}"));
    assert!(
        lines[1].starts_with("  devlore can't tell whether it is still running")
            && lines[1].contains("could not open"),
        "{}",
        out.stderr
    );
    // `run stop` would refuse too: the refusal says what to do instead.
    assert!(!out.stderr.contains("stop it with"), "{}", out.stderr);
    assert_eq!(
        lines[2],
        "`devlore run stop` only signals a run it can verify, so it can't end this one."
    );
    assert!(
        lines[3].ends_with(&format!(
            "then remove the run record: rm {}",
            tilde(&w, &path)
        )),
        "{}",
        out.stderr
    );
    assert_eq!(w.logs(n), logs);
    assert_eq!(w.state(n), "live");
    assert!(
        w.status(n)
            .contains(&format!("#{n}: counted as live: could not open"))
    );
}

// [#12-AC9]
#[test]
fn a_missing_agent_program_fails_before_anything_is_created() {
    let mut w = World::new("cat > /dev/null", "");
    w.config.agents.as_mut().unwrap().insert(
        "codex".into(),
        Agent {
            command: Some("codex-not-installed exec".into()),
            ..Agent::default()
        },
    );
    w.config
        .roles
        .as_mut()
        .unwrap()
        .get_mut("developer")
        .unwrap()
        .agent = Some("codex".into());
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("`codex-not-installed`"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("agents.codex.command"),
        "{}",
        out.stderr
    );
    assert!(!w.worktree(n).exists());
    assert!(w.logs(n).is_empty());
}

// ---------------------------------------------------------------------------
// Roles, refusals and the agent's environment

#[test]
fn start_refuses_a_role_run_as_a_subagent() {
    let w = World::new("cat > /dev/null", "");
    let n = w.approved_issue();
    let out = run(w.start_with(n, Some("tie-breaker"), None));
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("roles.tie-breaker.via is `subagent`"),
        "{}",
        out.stderr
    );
    assert!(!w.worktree(n).exists());
}

#[test]
fn start_refuses_a_role_whose_via_is_unset() {
    // The build skill stops and reports an action with no `via`; `run
    // start` refuses it the same way. `qa` has no `roles.qa` at all here.
    let w = World::new("cat > /dev/null", "");
    let n = w.approved_issue();
    let out = run(w.start_with(n, Some("qa"), None));
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("roles.qa.via is not set"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("roles.qa.via: launcher"),
        "{}",
        out.stderr
    );
    assert!(!w.worktree(n).exists());
}

#[test]
fn a_task_branch_that_reads_as_an_option_is_refused() {
    // `git worktree add -b <branch>` hands the branch to `git branch`
    // without `--`: `-D…` there would delete the base branch.
    let w = World::new("cat > /dev/null", "branches: { task_prefix: \"-D\" }\n");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr.contains("is not a branch name git allows"),
        "{}",
        out.stderr
    );
    assert!(!w.worktree(n).exists());
    git(&w.repo, &["rev-parse", "--verify", "refs/heads/main"]);
}

#[test]
fn a_runs_log_is_readable_only_by_the_user() {
    let w = World::new("cat > /dev/null\necho secret-ish output", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let logs = w.logs(n);
    assert_eq!(logs.len(), 1, "{logs:?}");
    let mode = fs::metadata(&logs[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
}

#[test]
fn start_refuses_when_next_is_not_a_role_to_run() {
    let w = World::new("cat > /dev/null", "");
    let issue = w
        .agent
        .issue_create(&NewIssue {
            title: "Unapproved".into(),
            body: "Not approved.".into(),
            ..NewIssue::default()
        })
        .unwrap();
    let out = w.start(issue.number);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("next action is `blocked`"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("--role"), "{}", out.stderr);
}

#[test]
fn the_agent_never_inherits_the_humans_token_variable() {
    // `human.env` names the variable the human's token is in; here HOME,
    // which every test process has.
    let w = World::new(
        "cat > /dev/null\necho \"HOME=${HOME:-unset}\"",
        "human: { user: david, env: HOME }\n",
    );
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let log = ok(run_cmd::log(&w.config, &w.env, n)).stdout;
    assert!(log.contains("HOME=unset"), "{log}");
}

#[test]
fn status_lists_every_issue_worktree() {
    let w = World::new("cat > /dev/null\nexit 0", "");
    let a = w.approved_issue();
    let b = w.approved_issue();
    let _ca = w.cleanup(a);
    ok(w.start_with(a, None, None));
    w.wait_stopped(a);
    fs::create_dir_all(w.worktree(b)).unwrap();

    let out = ok(run_cmd::status(&w.config, &w.env, None)).stdout;
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("ISSUE  ROLE       MODE   AGENT  STATE    STARTED"),
        "{out}"
    );
    assert!(lines[1].starts_with(&format!("{a}  ")), "{out}");
    assert!(
        lines[1].contains("developer  build  fake   stopped"),
        "{out}"
    );
    assert!(
        lines[1].ends_with(&format!("~/cache/runs/…/{a}/…-developer.log")),
        "{out}"
    );
    assert!(lines[2].starts_with(&format!("{b}  ")), "{out}");
    assert!(lines[2].contains("no run"), "{out}");
    assert!(out.contains(&format!("#{a}: exit status 0")), "{out}");
}

// ---------------------------------------------------------------------------
// Stopping only what is the run's

/// An unrelated process in a process group of its own (as `setsid sleep
/// 100` would be), killed when dropped.
struct Unrelated(std::process::Child);

impl Unrelated {
    fn spawn() -> Unrelated {
        use std::os::unix::process::CommandExt;
        Unrelated(
            Command::new("sleep")
                .arg("100")
                .process_group(0)
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// Whether it is still running (not exited, not signalled).
    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Unrelated {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Rewrites issue `n`'s record with `change` applied.
fn rewrite_record(w: &World, n: u64, change: impl FnOnce(&mut RunRecord)) {
    let mut record = w.record(n);
    change(&mut record);
    fs::write(w.record_path(n), record.to_json()).unwrap();
}

/// A change to a run record.
type Change = Box<dyn Fn(&mut RunRecord)>;

/// A run that ended, so its worktree and record exist.
fn ended_run(w: &World) -> u64 {
    let n = w.approved_issue();
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    n
}

#[test]
fn stop_never_signals_an_unrelated_group_named_by_a_locked_record() {
    let w = World::new("cat > /dev/null", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let mut unrelated = Unrelated::spawn();
    let mut fake_supervisor = Unrelated::spawn();
    let marker = w.record_path(n).with_file_name("stop-requested");
    let (pgid, fake) = (unrelated.pid(), fake_supervisor.pid());

    // The reviewer's case: a record whose run ended, naming another
    // process's group, while something else (a liveness check) holds the
    // lock. Then a record with no end whose supervisor isn't the group
    // leader's parent, and one whose leader started at another time.
    let cases: [(&str, Change); 3] = [
        (
            "ended",
            Box::new(move |r: &mut RunRecord| r.pgid = Some(pgid)),
        ),
        (
            "not the supervisor's child",
            Box::new(move |r: &mut RunRecord| {
                r.end = None;
                r.pgid = Some(pgid);
                r.supervisor = Some(fake);
                r.leader_start = None;
            }),
        ),
        (
            "a later leader",
            Box::new(move |r: &mut RunRecord| {
                r.end = None;
                r.pgid = Some(pgid);
                // The test process is the leader's parent here.
                r.supervisor = Some(std::process::id());
                r.leader_start = Some("1".into());
            }),
        ),
    ];
    for (what, change) in cases {
        rewrite_record(&w, n, change);
        let holder = fs::File::open(w.record_path(n)).unwrap();
        FileExt::try_lock(&holder).unwrap();
        let out = run(run_cmd::stop(&w.config, &w.env, n));
        drop(holder);
        assert_eq!(out.code, 1, "{what}: {out:?}");
        assert!(
            out.stderr.contains("nothing was signalled"),
            "{what}: {}",
            out.stderr
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            unrelated.running(),
            "{what}: the unrelated group was signalled"
        );
        assert!(fake_supervisor.running(), "{what}");
        // No signal, so no stop marker left for a later run to misread.
        assert!(!marker.exists(), "{what}: the stop marker was left");
    }
}

#[test]
fn a_stale_record_naming_a_later_group_counts_as_stopped() {
    // As after a reboot that gave the run's ids to other processes: no end,
    // the supervisor gone, and the group id now another group's.
    let w = World::new("cat > /dev/null\necho next run", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let unrelated = Unrelated::spawn();
    let leader = devlore_launch::process::process_info(unrelated.pid()).unwrap();
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();

    // The leader started at another time than the run's.
    rewrite_record(&w, n, |r| {
        r.end = None;
        r.pgid = Some(unrelated.pid());
        r.supervisor = Some(dead);
        r.leader_start = Some("1".into());
    });
    assert_eq!(w.state(n), "stopped", "{}", w.status(n));
    // Another boot's record, whatever the leader's start time.
    rewrite_record(&w, n, |r| {
        r.boot_id = Some("another-boot".into());
        r.leader_start = Some(leader.start.clone());
    });
    assert_eq!(w.state(n), "stopped", "{}", w.status(n));
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    w.wait_stopped(n);
    assert!(
        ok(run_cmd::log(&w.config, &w.env, n))
            .stdout
            .contains("next run")
    );
}

#[test]
fn a_record_with_no_way_to_tell_its_group_apart_counts_as_live_and_says_what_to_do() {
    // An older record (no boot id, no leader start time) whose supervisor
    // is gone and whose group is running: devlore can't tell, so the run
    // counts as live, and neither `run start` nor `run stop` points at a
    // command that would refuse.
    let w = World::new("cat > /dev/null", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let mut unrelated = Unrelated::spawn();
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    rewrite_record(&w, n, |r| {
        r.end = None;
        r.pgid = Some(unrelated.pid());
        r.supervisor = Some(dead);
        r.boot_id = None;
        r.leader_start = None;
    });
    assert_eq!(w.state(n), "live");
    let path = tilde(&w, &w.record_path(n));

    let out = run(w.start_with(n, None, None));
    assert_eq!(out.code, 1, "{out:?}");
    assert!(!out.stderr.contains("stop it with"), "{}", out.stderr);
    assert!(
        out.stderr.contains(&format!(
            "(process group {}), then remove the run record: rm {path}",
            unrelated.pid()
        )),
        "{}",
        out.stderr
    );

    let out = run(run_cmd::stop(&w.config, &w.env, n));
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("wasn't signalled"), "{}", out.stderr);
    assert!(out.stderr.contains(&format!("rm {path}")), "{}", out.stderr);
    assert!(unrelated.running());

    // Doing what it says frees the worktree.
    fs::remove_file(w.record_path(n)).unwrap();
    assert_eq!(w.state(n), "no run");
    assert_eq!(w.start(n).code, 0);
    w.wait_stopped(n);
}

#[test]
fn a_run_started_in_process_leaves_no_zombie_supervisor() {
    let w = World::new("cat > /dev/null", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let supervisor = w.record(n).supervisor.unwrap();
    // Reaped: gone, not a zombie child of this process.
    wait_until(10, "the supervisor to be reaped", || {
        devlore_launch::process::process_info(supervisor)
            .is_none_or(|p| p.ppid != std::process::id())
    });
}

#[test]
fn an_agent_gets_only_its_roles_identity_tokens() {
    // A supervisor that has both identities' tokens, as `devlore run
    // start` would when both are in the environment.
    // The human's (`DEVLORE_TOKEN_HUMAN`, and `GH_TOKEN`, which `gh` reads)
    // too: no role ever gets them. Every agent is told it is a launched run.
    let w = World::new(
        "cat > /dev/null\necho \"REVIEWER=${DEVLORE_TOKEN_REVIEWER:-unset} \
         AGENT=${DEVLORE_TOKEN_AGENT:-unset} HUMAN=${DEVLORE_TOKEN_HUMAN:-unset} \
         GH=${GH_TOKEN:-unset} RUN=${DEVLORE_RUN:-unset}\"",
        "",
    );
    let wrapper = agent_script(
        &w.tmp.path().join("agents"),
        "supervisor-with-tokens",
        &format!(
            "export DEVLORE_TOKEN_REVIEWER=reviewer-token DEVLORE_TOKEN_AGENT=agent-token \
             DEVLORE_TOKEN_HUMAN=human-token GH_TOKEN=gh-token\n\
             exec '{SUPERVISOR}' \"$@\""
        ),
    );
    let mut w = w;
    w.env.supervisor = wrapper;
    let n = w.approved_issue();
    let _c = w.cleanup(n);

    // The developer acts as `agent` only.
    ok(w.start_with(n, None, None));
    w.wait_stopped(n);
    let log = ok(run_cmd::log(&w.config, &w.env, n)).stdout;
    assert!(
        log.contains(&format!(
            "REVIEWER=unset AGENT=agent-token HUMAN=unset GH=unset RUN={n}:developer"
        )),
        "{log}"
    );

    // The reviewer submits as `reviewer` too.
    ok(w.start_with(n, Some("reviewer"), None));
    w.wait_stopped(n);
    let log = ok(run_cmd::log(&w.config, &w.env, n)).stdout;
    assert!(
        log.contains(&format!(
            "REVIEWER=reviewer-token AGENT=agent-token HUMAN=unset GH=unset RUN={n}:reviewer"
        )),
        "{log}"
    );
}

#[test]
fn a_locked_record_caught_half_written_is_read_again() {
    // The supervisor rewrites its record in place: a reader can catch it
    // truncated. Read again a moment later, it is the run's.
    let w = World::new("cat > /dev/null", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let path = w.record_path(n);
    let full = w.record(n).to_json();
    let holder = fs::File::open(&path).unwrap();
    FileExt::try_lock(&holder).unwrap();
    fs::write(&path, &full[..full.len() / 2]).unwrap();
    let writer = {
        let path = path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            fs::write(&path, full).unwrap();
        })
    };
    let status = w.status(n);
    writer.join().unwrap();
    drop(holder);
    assert!(!status.contains("counted as live"), "{status}");
    assert!(status.contains("developer"), "{status}");
}

#[test]
fn a_locked_record_that_cant_be_read_is_never_advised_removed() {
    // A record another process holds the lock on but that stays
    // unreadable: the run counts as live, and neither `run start` nor
    // `run stop` says to remove the record while it is locked.
    let w = World::new("cat > /dev/null", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let path = w.record_path(n);
    let holder = fs::File::open(&path).unwrap();
    FileExt::try_lock(&holder).unwrap();
    fs::write(&path, "{\"launcher\": \"lo").unwrap();

    assert_eq!(w.state(n), "live");
    assert!(
        w.status(n)
            .contains("locked by another process but can't be read"),
        "{}",
        w.status(n)
    );
    let shown = tilde(&w, &path);
    for out in [
        run(run_cmd::stop(&w.config, &w.env, n)),
        run(w.start_with(n, None, None)),
    ] {
        assert_eq!(out.code, 1, "{out:?}");
        assert!(!out.stderr.contains("rm "), "{}", out.stderr);
        assert!(
            out.stderr.contains(&format!(
                "Another process holds the lock on its run record {shown}"
            )),
            "{}",
            out.stderr
        );
        assert!(
            out.stderr
                .contains("Don't remove the record while it is locked."),
            "{}",
            out.stderr
        );
    }
    // Once nothing holds the lock, nothing runs it: the run stopped.
    drop(holder);
    assert_eq!(w.state(n), "stopped");
}

#[test]
fn a_supervisor_never_takes_over_a_record_whose_group_still_runs() {
    // Two `run start`s racing past their liveness checks: the second
    // supervisor, under the lock, finds a record with no end whose group
    // (verified: this boot, the leader's start time) still runs, says
    // `busy`, leaves the record alone and starts no agent.
    let w = World::new("cat > /dev/null", "");
    let n = ended_run(&w);
    let _c = w.cleanup(n);
    let unrelated = Unrelated::spawn();
    let leader = devlore_launch::process::process_info(unrelated.pid()).unwrap();
    let mut gone = Command::new("true").spawn().unwrap();
    let dead = gone.id();
    gone.wait().unwrap();
    rewrite_record(&w, n, |r| {
        r.end = None;
        r.pgid = Some(unrelated.pid());
        r.supervisor = Some(dead);
        r.boot_id = devlore_launch::process::boot_id();
        r.leader_start = Some(leader.start.clone());
    });
    let before = fs::read_to_string(w.record_path(n)).unwrap();
    let wt = w.worktree(n);
    let request = devlore_launch::supervise::SuperviseRequest {
        worktree: wt.clone(),
        run_dir: w.record_path(n).parent().unwrap().to_path_buf(),
        record: RunRecord {
            end: None,
            pid: None,
            pgid: None,
            supervisor: None,
            boot_id: None,
            leader_start: None,
            terminal: None,
            ..w.record(n)
        },
        command: vec!["sh".into(), "-c".into(), "touch agent-ran".into()],
        prompt: String::new(),
        env_remove: Vec::new(),
    };
    let mut child = Command::new(SUPERVISOR)
        .args(["run", "supervise"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(serde_json::to_string(&request).unwrap().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "busy\n");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(fs::read_to_string(w.record_path(n)).unwrap(), before);
    assert!(!wt.join("agent-ran").exists());
    assert_eq!(w.state(n), "live");
    // Once that group is gone, the worktree is free again.
    drop(unrelated);
    assert_eq!(w.state(n), "stopped", "{}", w.status(n));
}

/// Kills process group `pgid` when dropped.
struct KillGroup(u32);

impl Drop for KillGroup {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{}", self.0)])
            .status();
    }
}

#[test]
fn stop_records_no_end_while_an_agent_that_ignores_sigterm_outlives_its_supervisor() {
    // An agent that ignores SIGTERM. `run stop` signals it; meanwhile its
    // supervisor and watchdog are killed, so the lock frees with the agent
    // still running. `stop` must not record `stopped by user` then: the
    // record keeps no end and the run counts as live.
    let w = World::new("trap '' TERM\ncat > /dev/null\nsleep 60", "");
    let n = w.approved_issue();
    let _c = w.cleanup(n);
    ok(w.start_with(n, None, None));
    let record = w.record(n);
    let (supervisor, pgid, agent) = (
        record.supervisor.unwrap(),
        record.pgid.unwrap(),
        record.pid.unwrap(),
    );
    let _group = KillGroup(pgid);
    let marker = w.record_path(n).with_file_name("stop-requested");
    let stopping = {
        let (config, env) = (w.config.clone(), w.env.clone());
        std::thread::spawn(move || run(run_cmd::stop(&config, &env, n)))
    };
    wait_until(10, "the stop marker", || marker.exists());
    std::thread::sleep(Duration::from_millis(200));
    for pid in [pgid, supervisor] {
        let status = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }
    let out = stopping.join().unwrap();
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("still running"), "{}", out.stderr);
    assert!(process_alive(agent));
    assert_eq!(w.record(n).end, None);
    assert_eq!(w.state(n), "live", "{}", w.status(n));
}
