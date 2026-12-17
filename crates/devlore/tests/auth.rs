//! `cli` tests for issue #9's `devlore auth set` and `devlore auth check`:
//! the built binary run against a stub Gitea on a local port.
//!
//! The stub answers `GET /api/v1/user` with `{"login":"agent"}` for the
//! agent's token and 401 for anything else. Tokens reach the binary through
//! `DEVLORE_TOKEN_<IDENTITY>` or stdin, and `DEVLORE_TEST_KEYCHAIN_DIR`
//! points the keychain at a directory in the scene, so no test touches the
//! real OS keychain.
//!
//! That hook exists only in debug builds (so a release binary never stores
//! tokens in plain files), so these tests are compiled only with debug
//! assertions: under `cargo test --release` they would otherwise reach the
//! real OS keychain.

#![cfg(debug_assertions)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Output;
use std::sync::{Arc, Mutex};

use assert_cmd::Command;

/// The agent's token: the stub accepts it.
const AGENT_TOKEN: &str = "Zq8Xw3Vk7Jp2Rt5Y";
/// The reviewer's token: the stub rejects it.
const REVIEWER_TOKEN: &str = "Hm4Gd9Ns6Bf1Lc8W";

/// What the stub shows instead of its random port.
const SHOWN_URL: &str = "http://fynix-dev:3000";

/// A stub Gitea on 127.0.0.1. Each request's `Authorization` value is
/// recorded.
struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

fn stub() -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            let mut auth = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("authorization")
                {
                    auth = value.trim().to_string();
                }
            }
            log.lock().unwrap().push(auth.clone());
            let is_user = request_line.starts_with("GET /api/v1/user ");
            let (status, body) = if is_user && auth == format!("token {AGENT_TOKEN}") {
                ("200 OK", r#"{"id":1,"login":"agent"}"#)
            } else {
                // What Gitea says for a bad token.
                (
                    "401 Unauthorized",
                    r#"{"message":"user does not exist","url":"/api/swagger"}"#,
                )
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Stub { url, seen }
}

/// A project configuring the stub as its Gitea, with identities `agent`
/// and `reviewer`, a home directory, and a test keychain.
struct Scene {
    dir: tempfile::TempDir,
    stub: Stub,
}

impl Scene {
    fn new() -> Self {
        let scene = Scene {
            dir: tempfile::tempdir().unwrap(),
            stub: stub(),
        };
        let config = format!(
            "version: 1\n\
             forge:\n  kind: gitea\n  url: {}\n  repo: Fynix/content-planner\n\
             identities:\n  agent: {{ user: agent }}\n  reviewer: {{ user: reviewer }}\n",
            scene.stub.url
        );
        fs::create_dir_all(scene.project().join(".devlore")).unwrap();
        fs::create_dir_all(scene.home()).unwrap();
        fs::write(scene.project().join(".devlore/config.yaml"), config).unwrap();
        scene
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn keychain(&self) -> PathBuf {
        self.dir.path().join("keychain")
    }

    /// `devlore` in the project, with no `DEVLORE_*` variables from the real
    /// environment, the test keychain, and no proxy for the stub.
    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        for (key, _) in std::env::vars_os() {
            let key_text = key.to_string_lossy();
            if key_text.starts_with("DEVLORE_") || key_text.to_lowercase().ends_with("_proxy") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.project())
            .env("HOME", self.home())
            .env_remove("XDG_CONFIG_HOME")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("DEVLORE_TEST_KEYCHAIN_DIR", self.keychain())
            .env("NO_COLOR", "1");
        cmd
    }

    /// `devlore auth check` with both tokens in the environment.
    fn check(&self, extra: &[&str]) -> Output {
        self.devlore()
            .args(["auth", "check"])
            .args(extra)
            .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
            .env("DEVLORE_TOKEN_REVIEWER", REVIEWER_TOKEN)
            .output()
            .unwrap()
    }

    /// `devlore auth set <identity>` with `token` on stdin.
    fn set(&self, identity: &str, token: &str) -> Output {
        self.devlore()
            .args(["auth", "set", identity])
            .write_stdin(format!("{token}\n"))
            .output()
            .unwrap()
    }

    /// The test keychain's files.
    fn stored(&self) -> Vec<(String, String)> {
        let Ok(dir) = fs::read_dir(self.keychain()) else {
            return Vec::new();
        };
        let mut files: Vec<_> = dir
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read_to_string(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    /// The output as a terminal shows it: the token prompt (stderr), then
    /// stdout, then the rest of stderr; with the stub's URL and the scene's
    /// paths made stable.
    fn session(&self, command: &str, out: &Output) -> String {
        let err = stderr(out);
        let (prompt, rest) = match err.split_once('\n') {
            Some((first, rest)) if first.starts_with("Token for identity") => {
                (format!("{first}\n"), rest.to_string())
            }
            _ => (String::new(), err.clone()),
        };
        let text = format!(
            "$ {command}\n{prompt}{}{rest}$ echo $?\n{}\n",
            stdout(out),
            out.status.code().unwrap()
        );
        text.replace(&self.stub.url, SHOWN_URL)
            .replace(&self.keychain().display().to_string(), "<keychain>")
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

/// Fails if `text` holds `token` or any 4-character piece of it.
fn assert_no_part_of(token: &str, text: &str) {
    let chars: Vec<char> = token.chars().collect();
    for window in chars.windows(4) {
        let piece: String = window.iter().collect();
        assert!(
            !text.contains(&piece),
            "output holds `{piece}`, part of a token:\n{text}"
        );
    }
}

// [#9-AC13]
#[test]
fn check_prints_the_table_and_exits_1_when_an_identity_fails() {
    // The Visuals rows: the agent's token in the keychain, the reviewer's
    // (rejected) token in the environment.
    let scene = Scene::new();
    let set = scene.set("agent", AGENT_TOKEN);
    assert_eq!(set.status.code(), Some(0), "{}", stderr(&set));
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_REVIEWER", REVIEWER_TOKEN)
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "IDENTITY  ACCOUNT  SOURCE                      STATUS\n\
         agent     agent    keychain                    ok\n\
         reviewer  -        env DEVLORE_TOKEN_REVIEWER  401 Unauthorized: token rejected\n"
    );
    insta::assert_snapshot!(
        "check_one_failing",
        scene.session("devlore auth check", &out)
    );
    // Each identity's token went to the forge as a Gitea token.
    let seen = scene.stub.seen.lock().unwrap().clone();
    assert!(seen.contains(&format!("token {AGENT_TOKEN}")), "{seen:?}");
    assert!(
        seen.contains(&format!("token {REVIEWER_TOKEN}")),
        "{seen:?}"
    );
}

// [#9-AC13]
#[test]
fn check_verbose_logs_requests_without_any_part_of_a_token() {
    let scene = Scene::new();
    let out = scene.check(&["--verbose"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    // The requests were logged, with the header redacted.
    assert!(
        err.contains(&format!("GET {}/api/v1/user", scene.stub.url)),
        "{err}"
    );
    assert!(err.contains("authorization: token ***"), "{err}");
    assert!(err.contains("<- 401 GET"), "{err}");
    let all = format!("{}{err}", stdout(&out));
    assert_no_part_of(AGENT_TOKEN, &all);
    assert_no_part_of(REVIEWER_TOKEN, &all);
}

#[test]
fn check_flags_a_wrong_account_and_exits_0_when_all_pass() {
    let scene = Scene::new();
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
        .env("DEVLORE_TOKEN_REVIEWER", AGENT_TOKEN)
        .output()
        .unwrap();
    // The reviewer's token signs in as `agent`, not `reviewer`.
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains(
            "reviewer  agent    env DEVLORE_TOKEN_REVIEWER  \
             signed in as `agent`, but identities.reviewer.user is `reviewer`"
        ),
        "{}",
        stdout(&out)
    );

    // With only the agent configured, everything passes.
    fs::write(
        scene.project().join(".devlore/config.yaml"),
        format!(
            "version: 1\nforge:\n  kind: gitea\n  url: {}\n  repo: Fynix/content-planner\n\
             identities:\n  agent: {{ user: agent }}\n",
            scene.stub.url
        ),
    )
    .unwrap();
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "IDENTITY  ACCOUNT  SOURCE                   STATUS\n\
         agent     agent    env DEVLORE_TOKEN_AGENT  ok\n"
    );
}

#[test]
fn check_without_a_token_names_the_fix() {
    let scene = Scene::new();
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "IDENTITY  ACCOUNT  SOURCE                   STATUS\n\
         agent     agent    env DEVLORE_TOKEN_AGENT  ok\n\
         reviewer  -        -                        no token: run devlore auth set reviewer\n"
    );
}

#[test]
fn set_checks_then_stores_the_token_and_check_finds_it() {
    let scene = Scene::new();
    let out = scene.set("agent", AGENT_TOKEN);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    insta::assert_snapshot!("set_ok", scene.session("devlore auth set agent", &out));
    assert_eq!(
        scene.stored(),
        vec![(
            "devlore-fynix-agent@agent".to_string(),
            AGENT_TOKEN.to_string()
        )]
    );
    assert_no_part_of(AGENT_TOKEN, &format!("{}{}", stdout(&out), stderr(&out)));

    // `auth check` now finds it in the keychain.
    let out = scene.devlore().args(["auth", "check"]).output().unwrap();
    assert!(
        stdout(&out).contains("agent     agent    keychain  ok\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn set_with_a_rejected_token_stores_nothing() {
    let scene = Scene::new();
    let out = scene.set("reviewer", REVIEWER_TOKEN);
    assert_eq!(out.status.code(), Some(1));
    insta::assert_snapshot!(
        "set_rejected",
        scene.session("devlore auth set reviewer", &out)
    );
    assert_eq!(scene.stored(), Vec::new());
    assert_no_part_of(REVIEWER_TOKEN, &format!("{}{}", stdout(&out), stderr(&out)));
}

#[test]
fn set_with_another_accounts_token_stores_nothing() {
    let scene = Scene::new();
    let out = scene.set("reviewer", AGENT_TOKEN);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).ends_with(
            "error: signed in as `agent`, but identities.reviewer.user is `reviewer`; \
             nothing was stored\n"
        ),
        "{}",
        stderr(&out)
    );
    assert_eq!(scene.stored(), Vec::new());
}

#[test]
fn set_rejects_an_unknown_identity_before_asking() {
    let scene = Scene::new();
    let out = scene.set("nobody", AGENT_TOKEN);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: no identity `nobody` in the config (identities.nobody)\n"
    );
    assert_eq!(stdout(&out), "");
}
