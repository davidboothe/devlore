//! `contract` tests for issue #15's `orca` launcher (AC1 to AC3): `run
//! start`, `run status` and `run stop` in-process against the fake forge,
//! in a temporary git repository, with a fake `orca` CLI
//! (`support/fake_orca.rs`) standing in for Orca. With
//! `FakeOrca::run_terminals`, the fake runs the terminal's command (the
//! real `devlore run orca-agent` wrapper) as Orca would, so what the agent
//! inherits and reads is checked too.

#![cfg(unix)]

#[path = "support/fake_orca.rs"]
mod fake_orca;
#[path = "support/no_orca.rs"]
mod no_orca;
#[path = "support/signal.rs"]
mod signal;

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
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_core::run::{Outcome, RunRecord};
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{Forge, NewComment, NewIssue, Permission};
use fake_orca::{AGENT_SECRET, FakeOrca, HUMAN_SECRET, REVIEWER_SECRET};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);
const DEVLORE: &str = env!("CARGO_BIN_EXE_devlore");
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

/// git in `dir`, with no `GIT_*` from the caller and no commit signing.
fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output().expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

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

/// The agent identity's token as devlore holds it: the only value an Orca
/// agent may get. (The fake Orca's terminals carry other values.)
const DEVLORE_AGENT_TOKEN: &str = "devlore-held-value-9";

/// devlore's own token variables, as `RunEnv::tokens`.
fn devlore_tokens() -> std::collections::BTreeMap<String, String> {
    [("DEVLORE_TOKEN_AGENT", DEVLORE_AGENT_TOKEN)]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

struct World {
    tmp: TempDir,
    /// Keeps the fake forge the handles act on.
    _hub: FakeHub,
    agent: FakeForge,
    david: FakeForge,
    config: Config,
    env: RunEnv,
    orca: FakeOrca,
    /// The directory the fake agent writes what it saw into.
    seen: PathBuf,
}

/// A failing test leaves no agent behind: every agent group a wrapper
/// recorded in this world's worktrees is killed, through the checked
/// helper and only while its leader is the recorded process.
impl Drop for World {
    fn drop(&mut self) {
        let worktrees = self.env.cwd.join(".git/worktrees");
        let Ok(entries) = fs::read_dir(worktrees) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(text) = fs::read_to_string(e.path().join("devlore/orca-agent.pid")) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let (Some(pgid), Some(start)) = (
                v["pgid"].as_u64().and_then(|p| u32::try_from(p).ok()),
                v["leader_start"].as_str(),
            ) else {
                continue;
            };
            use devlore_launch::kill::{GroupProof, Signal, signal_group};
            let _ = signal_group(
                pgid,
                Signal::SIGKILL,
                GroupProof::Started {
                    leader_start: start,
                },
            );
        }
    }
}

impl World {
    /// A repository with one commit on `main`, the fake forge, a fake
    /// `orca` that answers, and a `fake` agent that runs `script`.
    /// `worktrees` names the worktrees directory under the temp dir.
    fn new(script: &str, worktrees: &str) -> World {
        World::with_flags(script, worktrees, &[])
    }

    /// As [`World::new`], with `--set` flags on the config.
    fn with_flags(script: &str, worktrees: &str, flags: &[&str]) -> World {
        World::with_options(script, worktrees, flags, false)
    }

    /// As [`World::with_flags`]; with `state_file`, the fake forge also
    /// keeps its world in `<tmp>/forge.json`, so the built binary can use
    /// it (`DEVLORE_TEST_FAKE_FORGE`), and the project config is written to
    /// the repository's `.devlore/config.yaml`.
    fn with_options(script: &str, worktrees: &str, flags: &[&str], state_file: bool) -> World {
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
        let seen = tmp.path().join("seen");
        fs::create_dir(&seen).unwrap();
        let script_path = agents.join("fake-agent");
        fs::write(
            &script_path,
            format!(
                "#!/bin/sh\nSEEN='{}'\nDEVLORE='{DEVLORE}'\n{script}\n",
                seen.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        let worktrees_dir = tmp.path().join(worktrees);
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
agents:
  fake: {{ command: {} }}
paths: {{ worktrees: {}, cache: ~/cache }}
",
            json!(format!("'{}' --headless", script_path.display())),
            json!(worktrees_dir.display().to_string()),
        );
        let inputs = Inputs {
            project: Some(FileInput {
                path: CONFIG.into(),
                id: CONFIG.into(),
                text: yaml,
            }),
            flags: flags.iter().map(|f| f.to_string()).collect(),
            ..Inputs::default()
        };
        let config = match config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled)
        {
            Ok(r) => r.config,
            Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
            Err(Failure::Silent) => panic!("config failed"),
        };
        if state_file {
            fs::create_dir_all(repo.join(".devlore")).unwrap();
            fs::write(repo.join(CONFIG), &inputs.project.as_ref().unwrap().text).unwrap();
        }
        let hub = FakeHub::new();
        let hub = if state_file {
            hub.with_state_file(tmp.path().join("forge.json")).unwrap()
        } else {
            hub
        };
        hub.put_file("main", CONFIG, MAIN_YAML).unwrap();
        hub.set_permission("david", Permission::Write);
        let orca = FakeOrca::new(&tmp.path().join("orca-bin"));
        let env = RunEnv {
            cwd: repo.clone(),
            home: Some(tmp.path().to_path_buf()),
            supervisor: PathBuf::from(DEVLORE),
            content: Source::Bundled,
            default_cache: Some(tmp.path().join("xdg-cache/devlore")),
            stop_grace: Duration::from_secs(5),
            orca: Some(orca.program()),
            tokens: Some(devlore_tokens()),
        };
        World {
            agent: hub.login("agent"),
            david: hub.login("david"),
            _hub: hub,
            tmp,
            config,
            env,
            orca,
            seen,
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

    /// An issue whose approved spec has `next` ask for the developer.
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
        run(run_cmd::start(
            &self.agent,
            &self.config,
            POLICY,
            &self.env,
            n,
            None,
            None,
        ))
    }

    fn status(&self, n: u64) -> String {
        ok(run_cmd::status(&self.config, &self.env, Some(n))).stdout
    }

    fn record(&self, n: u64) -> RunRecord {
        let path = run_cmd::record_path(&self.config, &self.env, n).unwrap();
        RunRecord::from_json(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn worktree(&self, n: u64, worktrees: &str) -> PathBuf {
        self.tmp
            .path()
            .join(worktrees)
            .join("app")
            .join(n.to_string())
    }
}

// [#15-AC1]
#[test]
fn run_start_with_launcher_auto_opens_an_orca_terminal_and_records_its_id() {
    let w = World::new("cat > /dev/null", "wt");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    let wt = w.worktree(n, "wt");

    // `auto` asked whether the app answers, then opened a terminal in the
    // worktree running the agent's command (under devlore's wrapper).
    let calls = w.orca.calls();
    assert_eq!(calls[0], ["status", "--json"]);
    let open = w.orca.calls_to("terminal", "open");
    assert_eq!(open.len(), 1, "{calls:?}");
    let args = &open[0];
    assert_eq!(args[2], "--json");
    assert_eq!(args[3], format!("--cwd={}", wt.display()));
    assert_eq!(args[4], format!("--title=#{n} developer · build · fake"));
    assert_eq!(args[5], "--");
    assert_eq!(args[6], DEVLORE);
    assert_eq!(&args[7..10], ["run", "orca-agent", "--request"]);
    let request = PathBuf::from(&args[10]);
    assert!(request.exists(), "{request:?}");
    assert_eq!(args[11], "--");
    assert!(args[12].ends_with("/agents/fake-agent"), "{args:?}");
    assert_eq!(args[13], "--headless");
    // The prompt went into a private request file, never into argv.
    let mode = fs::metadata(&request).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(!args.iter().any(|a| a.contains("# Developer")), "{args:?}");

    // The run record names the Orca terminal.
    let record = w.record(n);
    assert_eq!(record.launcher, "orca");
    assert_eq!(record.terminal.as_deref(), Some("t-7"));
    assert!(record.end.is_none());
    assert!(
        out.stdout
            .contains("Run       developer · build · fake  (Orca terminal t-7)"),
        "{}",
        out.stdout
    );
    // Orca says the terminal runs: the run is live, and a second start is
    // refused.
    assert!(w.status(n).contains("  live  "), "{}", w.status(n));
    let again = w.start(n);
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("refused: a run is live"), "{again:?}");
    ok(run_cmd::stop(&w.config, &w.env, n));
}

// [#15-AC2]
#[test]
fn an_orca_run_counts_as_live_when_orca_does_not_answer() {
    let w = World::new("cat > /dev/null", "wt");
    let n = w.approved_issue();
    ok(run_cmd::start(
        &w.agent, &w.config, POLICY, &w.env, n, None, None,
    ));
    w.orca.set_mode("silent");
    let started = Instant::now();
    let status = w.status(n);
    // Asked within the 2-second limit, then given up on.
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(status.contains("  live  "), "{status}");
    assert!(
        status.contains(&format!("#{n}: counted as live: orca did not answer")),
        "{status}"
    );
    // Not stoppable while Orca can't be asked.
    let stop = run(run_cmd::stop(&w.config, &w.env, n));
    assert_eq!(stop.code, 1, "{stop:?}");
    assert!(stop.stderr.contains("orca did not answer"), "{stop:?}");
    // And a new start is refused rather than sharing the worktree.
    assert_eq!(w.start(n).code, 1);
    w.orca.set_mode("answering");
    ok(run_cmd::stop(&w.config, &w.env, n));
}

// [#15-AC3]
#[test]
fn run_stop_closes_the_orca_terminal_and_records_stopped_by_user() {
    let w = World::new("cat > /dev/null", "wt");
    let n = w.approved_issue();
    ok(run_cmd::start(
        &w.agent, &w.config, POLICY, &w.env, n, None, None,
    ));
    // The run was on record before Orca was asked for a terminal.
    assert_eq!(w.orca.record_at_open(), Some(true));
    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert!(out.stdout.contains("stopped by user"), "{}", out.stdout);
    let close = w.orca.calls_to("terminal", "close");
    assert_eq!(close, [["terminal", "close", "--json", "--id=t-7"]]);
    assert_eq!(w.record(n).end.unwrap().outcome, Outcome::StoppedByUser);
    // Orca now says the terminal is gone; the record says how it ended.
    w.orca.set_terminal(false, false);
    let status = w.status(n);
    assert!(status.contains("  stopped  "), "{status}");
    assert!(
        status.contains(&format!("#{n}: stopped by user")),
        "{status}"
    );
}

#[test]
fn explicit_orca_without_its_app_is_an_error_and_starts_nothing() {
    let mut w = World::new("cat > /dev/null", "wt");
    w.config.launcher = Some(devlore_core::config::model::Launcher::Orca);
    w.orca.set_mode("failing");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr
            .contains("launcher: orca, but orca app not running"),
        "{out:?}"
    );
    assert!(w.orca.calls_to("terminal", "open").is_empty());
    assert!(!w.worktree(n, "wt").exists());
    // `auto` falls back to the local launcher instead.
    w.config.launcher = None;
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    // Started by the local supervisor (whose record may be mid-rewrite
    // now, so the output says it): a pid, no Orca terminal.
    assert!(out.stdout.contains("  (pid "), "{}", out.stdout);
    assert!(!out.stdout.contains("Orca terminal"), "{}", out.stdout);
    wait_until(15, "the local run to end", || {
        w.status(n).contains("  stopped  ")
    });
}

/// The agent writes its environment, stdin and arguments, then tries to
/// record a human's decision without `DEVLORE_RUN`.
const SNOOP: &str = r#"env > "$SEEN/env"
if [ -r "/proc/$PPID/environ" ]; then tr '\0' '\n' < "/proc/$PPID/environ" > "$SEEN/parent_env"; fi
cat > "$SEEN/stdin"
printf '%s\n' "$@" > "$SEEN/args"
env -u DEVLORE_RUN "$DEVLORE" spec approve 1 --by david > "$SEEN/approve.out" 2>&1
echo $? > "$SEEN/approve.code"
touch "$SEEN/done""#;

#[test]
fn the_orca_agent_gets_its_prompt_on_stdin_no_human_token_and_the_run_marker() {
    // A worktrees directory whose name a shell would run.
    let hostile = "wt $(touch PWNED) \"q\" 'x' ;`id`";
    let w = World::new(SNOOP, hostile);
    w.orca.run_terminals();
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    let wt = w.worktree(n, hostile);
    // Every argument arrived as one argument, exactly as written.
    let open = &w.orca.calls_to("terminal", "open")[0];
    assert_eq!(open[3], format!("--cwd={}", wt.display()));
    wait_until(20, "the agent to finish", || w.seen.join("done").exists());
    assert!(
        !w.tmp.path().join("PWNED").exists() && !wt.join("PWNED").exists(),
        "nothing ran through a shell"
    );

    let env = fs::read_to_string(w.seen.join("env")).unwrap();
    assert!(
        env.lines()
            .any(|l| l == format!("DEVLORE_RUN={n}:developer")),
        "{env}"
    );
    // The developer acts as `agent` only: the human's and the reviewer's
    // tokens are gone, and its own has devlore's value, never the one in
    // Orca's environment.
    assert!(!env.contains(HUMAN_SECRET), "{env}");
    assert!(!env.contains(REVIEWER_SECRET), "{env}");
    assert!(!env.contains(AGENT_SECRET), "{env}");
    assert!(
        env.lines()
            .any(|l| l == format!("DEVLORE_TOKEN_AGENT={DEVLORE_AGENT_TOKEN}")),
        "{env}"
    );
    // Nor does its parent, devlore's wrapper, hold those tokens: it
    // dropped them before it read the request (Linux shows it).
    if cfg!(target_os = "linux") {
        let parent = fs::read_to_string(w.seen.join("parent_env")).unwrap();
        assert!(
            parent.contains("DEVLORE_RUN=") || parent.contains("PATH="),
            "{parent}"
        );
        assert!(!parent.contains(HUMAN_SECRET), "{parent}");
        assert!(!parent.contains(REVIEWER_SECRET), "{parent}");
    }
    // The prompt, whole, on stdin; the request file is gone.
    let stdin = fs::read_to_string(w.seen.join("stdin")).unwrap();
    assert!(stdin.starts_with("# Developer"), "{stdin}");
    let last: Value = serde_json::from_str(stdin.lines().last().unwrap()).unwrap();
    assert_eq!(last["action"], "run-role");
    assert_eq!(
        fs::read_to_string(w.seen.join("args")).unwrap(),
        "--headless\n"
    );
    let gitdir = git(&wt, &["rev-parse", "--absolute-git-dir"]);
    let leftovers: Vec<String> = fs::read_dir(Path::new(&gitdir).join("devlore"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|f| f.starts_with("orca-request-") || f.starts_with("orca-claimed-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // The guard still refused the human's decision, with `DEVLORE_RUN`
    // cleared: the agent's parent is devlore's Orca wrapper.
    assert_eq!(
        fs::read_to_string(w.seen.join("approve.code"))
            .unwrap()
            .trim(),
        "1"
    );
    let approve = fs::read_to_string(w.seen.join("approve.out")).unwrap();
    assert!(
        approve.contains(devlore_core::run::LAUNCHED_RUN_REFUSAL),
        "{approve}"
    );

    // The wrapper recorded its pid and how the run ended: once Orca says
    // the terminal is gone, the run is stopped with the agent's status.
    w.orca.set_terminal(false, false);
    wait_until(10, "the wrapper to record the end", || {
        w.status(n).contains(&format!("#{n}: exit status 0"))
    });
    let record_text = w.status(n);
    assert!(record_text.contains("  stopped  "), "{record_text}");
}

#[test]
fn the_wrapper_refuses_a_request_file_others_could_read_or_a_command_it_doesnt_name() {
    let dir = tempfile::tempdir().unwrap();
    let request = dir.path().join("orca-request-1.json");
    let body = json!({
        "worktree": dir.path(), "run_dir": dir.path(), "issue": 1, "role": "developer",
        "started": "s", "command": ["/bin/echo", "hi"], "prompt": "p",
        "log": dir.path().join("log"), "env_remove": [], "token_keep": {}
    });
    fs::write(&request, body.to_string()).unwrap();
    fs::set_permissions(&request, fs::Permissions::from_mode(0o644)).unwrap();
    let out = Command::new(DEVLORE)
        .args(["run", "orca-agent", "--request"])
        .arg(&request)
        .args(["--", "/bin/echo", "hi"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not a private file"),
        "{out:?}"
    );
    // Private, but the command after `--` isn't the request's.
    fs::set_permissions(&request, fs::Permissions::from_mode(0o600)).unwrap();
    let out = Command::new(DEVLORE)
        .args(["run", "orca-agent", "--request"])
        .arg(&request)
        .args(["--", "/bin/sh", "-c", "touch x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not the run request's"),
        "{out:?}"
    );
    assert!(!dir.path().join("log").exists());
    // A link to a private file is not followed.
    let target = dir.path().join("elsewhere.json");
    fs::write(&target, body.to_string()).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("orca-request-2.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let out = Command::new(DEVLORE)
        .args(["run", "orca-agent", "--request"])
        .arg(&link)
        .args(["--", "/bin/echo", "hi"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("can't open the run request"),
        "{out:?}"
    );
    assert!(target.exists() && !dir.path().join("log").exists());
}

#[test]
fn under_auto_a_terminal_orca_cant_open_falls_back_to_local_with_a_warning() {
    let w = World::new("cat > /dev/null", "wt");
    w.orca.set_mode("no-terminals");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stderr.contains("could not open an Orca terminal")
            && out.stderr.contains("with the local launcher instead"),
        "{out:?}"
    );
    assert!(out.stdout.contains("  (pid "), "{}", out.stdout);
    wait_until(15, "the local run to end", || {
        w.status(n).contains("  stopped  ")
    });
}

#[test]
fn an_orca_that_exits_0_without_answering_ok_is_not_running() {
    let mut w = World::new("cat > /dev/null", "wt");
    w.orca.set_mode("mute");
    w.config.launcher = Some(devlore_core::config::model::Launcher::Orca);
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("orca app not running"), "{out:?}");
    assert!(w.orca.calls_to("terminal", "open").is_empty());
}

#[test]
fn run_stop_ends_an_orca_agent_that_outlives_its_terminal() {
    // The fake's `terminal close` ends nothing: devlore must end the agent
    // itself (it runs in a process group of its own).
    let w = World::new(
        "echo $$ > \"$SEEN/pid.tmp\" && mv \"$SEEN/pid.tmp\" \"$SEEN/pid\"\ncat > /dev/null\nsleep 60 &\necho $! > \"$SEEN/child\"\nwait",
        "wt",
    );
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && w.seen.join("child").exists()
    });
    let pid: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let child: u32 = fs::read_to_string(w.seen.join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(devlore_launch::process_alive(pid));
    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert!(out.stdout.contains("stopped by user"), "{}", out.stdout);
    wait_until(10, "the agent and its child to be gone", || {
        !devlore_launch::process_alive(pid) && !devlore_launch::process_alive(child)
    });
    assert_eq!(w.record(n).end.unwrap().outcome, Outcome::StoppedByUser);
}

/// What the wrapper recorded in `<gitdir>/devlore/orca-agent.pid`, once
/// it names the agent's group: (wrapper pid, agent group).
fn wrapper_pids(wt: &Path) -> Option<(u32, u32)> {
    let gitdir = git(wt, &["rev-parse", "--absolute-git-dir"]);
    let text = fs::read_to_string(Path::new(&gitdir).join("devlore/orca-agent.pid")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some((v["wrapper"].as_u64()? as u32, v["pgid"].as_u64()? as u32))
}

fn kill(signal: &str, pid: u32) {
    assert!(signal::kill_pid(signal, pid), "kill -s {signal} {pid}");
}

const SLEEPER_AGENT: &str = "cat > /dev/null\necho $$ > \"$SEEN/pid\"\nexec sleep 60";

#[test]
fn a_terminal_orca_never_confirms_but_whose_agent_started_counts_as_live_and_nothing_starts_locally()
 {
    let w = World::new(SLEEPER_AGENT, "wt");
    w.orca.run_terminals();
    w.orca.set_mode("silent-open");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("counts as live"), "{out:?}");
    // The wrapper claimed the request and started the agent; devlore
    // started no second (local) run.
    wait_until(10, "the agent to start", || w.seen.join("pid").exists());
    let record = w.record(n);
    assert_eq!(record.launcher, "orca");
    assert_eq!(record.terminal, None);
    let status = w.status(n);
    assert!(status.contains("  live  "), "{status}");
    let again = w.start(n);
    assert_eq!(again.code, 1, "{again:?}");
    assert!(again.stderr.contains("a run is live"), "{again:?}");
    // Clean up the agent by hand, as the error says to.
    let wt = w.worktree(n, "wt");
    wait_until(5, "the wrapper's pids", || wrapper_pids(&wt).is_some());
    let (_, pgid) = wrapper_pids(&wt).unwrap();
    signal::kill_group("TERM", pgid);
    signal::kill_group("KILL", pgid);
}

#[test]
fn an_orca_that_cant_be_run_at_all_falls_back_to_local() {
    let w = World::new("cat > /dev/null", "wt");
    // It answers `status`, then can't be run: nothing reached Orca.
    w.orca.set_mode("vanish");
    let n = w.approved_issue();
    let out = w.start(n);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stderr.contains("orca could not be run"), "{out:?}");
    assert!(out.stdout.contains("  (pid "), "{}", out.stdout);
    assert!(w.orca.calls_to("terminal", "open").is_empty());
    wait_until(15, "the local run to end", || {
        w.status(n).contains("  stopped  ")
    });
}

#[test]
fn a_hung_up_wrapper_ends_its_agents_group() {
    let w = World::new(SLEEPER_AGENT, "wt");
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    let wt = w.worktree(n, "wt");
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && wrapper_pids(&wt).is_some()
    });
    let agent: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (wrapper, _) = wrapper_pids(&wt).unwrap();
    // What a terminal closed by hand sends.
    kill("HUP", wrapper);
    wait_until(10, "the agent to be gone", || {
        !devlore_launch::process_alive(agent)
    });
    w.orca.set_terminal(false, false);
    wait_until(10, "the run to read as stopped", || {
        w.status(n).contains("  stopped  ")
    });
}

#[test]
fn an_agent_that_outlives_a_killed_wrapper_counts_as_live_until_run_stop_ends_it() {
    let w = World::new(SLEEPER_AGENT, "wt");
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    let wt = w.worktree(n, "wt");
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && wrapper_pids(&wt).is_some()
    });
    let agent: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (wrapper, _) = wrapper_pids(&wt).unwrap();
    // SIGKILL: the wrapper can't pass anything on. Orca says the terminal
    // is gone, but the agent still runs.
    kill("KILL", wrapper);
    w.orca.set_terminal(false, false);
    wait_until(5, "the wrapper to be gone", || {
        !devlore_launch::process_alive(wrapper)
    });
    assert!(devlore_launch::process_alive(agent));
    let status = w.status(n);
    assert!(status.contains("  live  "), "{status}");
    assert!(
        status.contains(devlore_launch::orca::AGENT_OUTLIVED),
        "{status}"
    );
    // A local start is refused, and `run stop` ends the agent.
    assert_eq!(w.start(n).code, 1);
    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert!(out.stdout.contains("stopped by user"), "{}", out.stdout);
    wait_until(10, "the agent to be gone", || {
        !devlore_launch::process_alive(agent)
    });
    assert!(w.status(n).contains("  stopped  "));
}

/// A `sleep` the test starts as the leader of a process group of its own,
/// with no devlore mark: a group of the human's. Killed on drop.
struct Decoy(std::process::Child);

impl Drop for Decoy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The pid file is in the worktree's git directory, where the agent can
// write. A forged one must never make `run stop` signal a group that isn't
// the run's agent's: not a group of the human's (even with its leader's
// real start time), not group 0 or 1, not devlore's own.
#[test]
fn run_stop_never_signals_a_group_a_forged_pid_file_names() {
    use std::os::unix::process::CommandExt;
    let w = World::new(SLEEPER_AGENT, "wt");
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    let wt = w.worktree(n, "wt");
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && wrapper_pids(&wt).is_some()
    });
    let agent: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (wrapper, real_group) = wrapper_pids(&wt).unwrap();
    // The wrapper is SIGKILLed, so only the pid file says where the agent is.
    kill("KILL", wrapper);
    w.orca.set_terminal(false, false);
    wait_until(5, "the wrapper to be gone", || {
        !devlore_launch::process_alive(wrapper)
    });
    let decoy = Decoy(
        Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let decoy_pid = decoy.0.id();
    let decoy_start = devlore_launch::process::process_info(decoy_pid)
        .unwrap()
        .start;
    let gitdir = git(&wt, &["rev-parse", "--absolute-git-dir"]);
    let pid_file = Path::new(&gitdir).join("devlore/orca-agent.pid");
    let original: Value = serde_json::from_str(&fs::read_to_string(&pid_file).unwrap()).unwrap();
    let own_group = devlore_launch::process::process_group_id().unwrap();
    for (pgid, start) in [
        (Value::from(decoy_pid), Value::from(decoy_start.clone())),
        (Value::from(decoy_pid), Value::Null),
        (Value::from(1), Value::Null),
        (Value::from(0), Value::Null),
        (Value::from(own_group), Value::Null),
    ] {
        let mut forged = original.clone();
        forged["pgid"] = pgid.clone();
        forged["leader_start"] = start;
        fs::write(&pid_file, serde_json::to_string(&forged).unwrap()).unwrap();
        // Whatever `run stop` says, it signals nothing it can't vouch for.
        let _ = run(run_cmd::stop(&w.config, &w.env, n));
        assert!(
            devlore_launch::process_alive(decoy_pid),
            "run stop signalled the forged group {pgid}"
        );
    }
    // The real agent was never signalled either; end it by hand.
    assert!(devlore_launch::process_alive(agent));
    signal::kill_group("KILL", real_group);
    drop(decoy);
}

/// An agent that drops its whole environment (`DEVLORE_RUN` included) as
/// it execs.
const SCRUBBED_AGENT: &str = "cat > /dev/null\necho $$ > \"$SEEN/pid\"\nexec env -i sleep 60";

// A hand-closed terminal must never leave a hidden agent counted as
// stopped, even one whose environment no longer carries devlore's mark.
#[test]
fn an_agent_that_scrubs_its_environment_still_ends_on_hangup_and_counts_as_live_if_orphaned() {
    // SIGHUP: the wrapper ends the agent by the start time it holds.
    let w = World::new(SCRUBBED_AGENT, "wt");
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    let wt = w.worktree(n, "wt");
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && wrapper_pids(&wt).is_some()
    });
    let agent: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (wrapper, _) = wrapper_pids(&wt).unwrap();
    kill("HUP", wrapper);
    wait_until(10, "the agent to be gone", || {
        !devlore_launch::process_alive(agent)
    });

    // SIGKILL: the agent outlives its wrapper, and the run reads live.
    let w = World::new(SCRUBBED_AGENT, "wt");
    w.orca.run_terminals();
    let n = w.approved_issue();
    assert_eq!(w.start(n).code, 0);
    let wt = w.worktree(n, "wt");
    wait_until(20, "the agent to start", || {
        w.seen.join("pid").exists() && wrapper_pids(&wt).is_some()
    });
    let agent: u32 = fs::read_to_string(w.seen.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (wrapper, group) = wrapper_pids(&wt).unwrap();
    kill("KILL", wrapper);
    w.orca.set_terminal(false, false);
    wait_until(5, "the wrapper to be gone", || {
        !devlore_launch::process_alive(wrapper)
    });
    assert!(devlore_launch::process_alive(agent));
    let status = w.status(n);
    assert!(status.contains("  live  "), "{status}");
    signal::kill_group("KILL", group);
}

// An identity's token variable that Orca's environment also sets, to the
// human's token: the agent gets devlore's value, or nothing, never Orca's.
#[test]
fn a_kept_token_variable_never_takes_its_value_from_orcas_environment() {
    for devlore_has_it in [false, true] {
        let w = World::with_flags(SNOOP, "wt", &["auth.agent.env=GH_TOKEN"]);
        assert_eq!(
            devlore_core::run::identity_auth_env(&w.config, "agent").as_deref(),
            Some("GH_TOKEN")
        );
        let mut env = w.env.clone();
        let mut tokens = devlore_tokens();
        if devlore_has_it {
            tokens.insert("GH_TOKEN".into(), DEVLORE_AGENT_TOKEN.into());
        }
        env.tokens = Some(tokens);
        w.orca.run_terminals();
        let n = w.approved_issue();
        let out = run(run_cmd::start(
            &w.agent, &w.config, POLICY, &env, n, None, None,
        ));
        assert_eq!(out.code, 0, "{out:?}");
        wait_until(20, "the agent to finish", || w.seen.join("done").exists());
        let seen = fs::read_to_string(w.seen.join("env")).unwrap();
        // The fake Orca's terminal exports GH_TOKEN=<the human's token>.
        assert!(!seen.contains(HUMAN_SECRET), "{seen}");
        let gh: Vec<&str> = seen
            .lines()
            .filter(|l| l.starts_with("GH_TOKEN="))
            .collect();
        if devlore_has_it {
            assert_eq!(gh, [format!("GH_TOKEN={DEVLORE_AGENT_TOKEN}")], "{seen}");
        } else {
            assert!(gh.is_empty(), "{seen}");
        }
        w.orca.set_terminal(false, false);
    }
}

// A run record is agent-writable: `run stop` closes only a terminal
// devlore registered (outside the worktree) for that run, never one a
// forged record names.
#[test]
fn run_stop_never_closes_a_terminal_a_forged_record_names() {
    let w = World::new("cat > /dev/null", "wt");
    let n = w.approved_issue();
    ok(run_cmd::start(
        &w.agent, &w.config, POLICY, &w.env, n, None, None,
    ));
    let wt = w.worktree(n, "wt");
    let gitdir = git(&wt, &["rev-parse", "--absolute-git-dir"]);
    let record_path = Path::new(&gitdir).join("devlore/run.json");
    let mut record: Value =
        serde_json::from_str(&fs::read_to_string(&record_path).unwrap()).unwrap();
    record["terminal"] = Value::from("someone-elses-terminal");
    fs::write(&record_path, record.to_string()).unwrap();
    let out = ok(run_cmd::stop(&w.config, &w.env, n));
    assert!(out.stdout.contains("stopped by user"), "{}", out.stdout);
    assert!(
        w.orca.calls_to("terminal", "close").is_empty(),
        "{:?}",
        w.orca.calls_to("terminal", "close")
    );
}

// [#15-AC1]
// The built binary, with nothing but a fake `orca` on `PATH` (no orca
// passed in): `launcher: auto` finds it, and the run goes to Orca.
#[test]
fn the_binary_finds_orca_on_path_and_starts_the_run_there() {
    let w = World::with_options("cat > /dev/null", "wt", &[], true);
    let n = w.approved_issue();
    let path = std::env::join_paths(
        std::iter::once(w.orca.bin().to_path_buf()).chain(std::env::split_paths(&no_orca::path())),
    )
    .unwrap();
    let xdg = w.tmp.path().join("xdg-config");
    fs::create_dir_all(&xdg).unwrap();
    let out = Command::new(DEVLORE)
        .args(["run", "start", &n.to_string()])
        .current_dir(&w.env.cwd)
        .env("PATH", path)
        .env("HOME", w.tmp.path())
        .env("XDG_CONFIG_HOME", &xdg)
        .env("XDG_CACHE_HOME", w.tmp.path().join("xdg-cache"))
        .env("DEVLORE_TEST_FAKE_FORGE", w.tmp.path().join("forge.json"))
        .env("NO_COLOR", "1")
        .env_remove("DEVLORE_RUN")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let open = w.orca.calls_to("terminal", "open");
    assert_eq!(open.len(), 1, "{open:?}");
    let wt = w.worktree(n, "wt");
    assert_eq!(open[0][3], format!("--cwd={}", wt.display()));
    let record = w.record(n);
    assert_eq!(record.launcher, "orca");
    assert_eq!(record.terminal.as_deref(), Some("t-7"));
}
