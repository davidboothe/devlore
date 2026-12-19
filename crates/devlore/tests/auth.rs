//! `cli` tests for issue #9's `devlore auth set` and `devlore auth check`:
//! the built binary run against a stub Gitea on a local port.
//!
//! The stub answers `GET /api/v1/user` with `{"login":"agent"}` for the
//! agent's token, `{"login":"david"}` for the human's, and 401 for anything
//! else. The human (the personal `human` key, not an identity) is
//! configured in `.devlore/config.local.yaml` where a test needs it. Tokens reach the binary through
//! `DEVLORE_TOKEN_<IDENTITY>` or stdin, and `DEVLORE_TEST_KEYCHAIN_DIR`
//! points the keychain at a directory in the scene, so no test touches the
//! real OS keychain.
//!
//! That hook exists only in debug builds (so a release binary never stores
//! tokens in plain files), so these tests are compiled only with debug
//! assertions: under `cargo test --release` they would otherwise reach the
//! real OS keychain.

#![cfg(debug_assertions)]

#[path = "support/no_orca.rs"]
mod no_orca;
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
/// The human's token: the stub signs it in as `david`.
const HUMAN_TOKEN: &str = "Pv3Kt7Ex2Wa9Qj5D";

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
            } else if is_user && auth == format!("token {HUMAN_TOKEN}") {
                ("200 OK", r#"{"id":3,"login":"david"}"#)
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

    /// Configures the human, `david`, in the local (personal) layer.
    fn with_human(self) -> Self {
        fs::write(
            self.project().join(".devlore/config.local.yaml"),
            "human: { user: david }\n",
        )
        .unwrap();
        self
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
        cmd.env("PATH", no_orca::path());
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

    /// `devlore auth check` with every token in the environment.
    fn check(&self, extra: &[&str]) -> Output {
        self.devlore()
            .args(["auth", "check"])
            .args(extra)
            .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
            .env("DEVLORE_TOKEN_REVIEWER", REVIEWER_TOKEN)
            .env("DEVLORE_TOKEN_HUMAN", HUMAN_TOKEN)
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
            Some((first, rest)) if first.starts_with("Token for ") => {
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
    // (rejected) token in the environment, and the human after the
    // identities. The Visuals' human comes from `gh auth token`, which is
    // GitHub-only; on this Gitea stub the human's token is in the
    // environment.
    let scene = Scene::new().with_human();
    let set = scene.set("agent", AGENT_TOKEN);
    assert_eq!(set.status.code(), Some(0), "{}", stderr(&set));
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_REVIEWER", REVIEWER_TOKEN)
        .env("DEVLORE_TOKEN_HUMAN", HUMAN_TOKEN)
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "IDENTITY  ACCOUNT  SOURCE                      STATUS\n\
         agent     agent    keychain                    ok\n\
         reviewer  -        env DEVLORE_TOKEN_REVIEWER  401 Unauthorized: token rejected\n\
         human     david    env DEVLORE_TOKEN_HUMAN     ok\n"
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
    assert!(seen.contains(&format!("token {HUMAN_TOKEN}")), "{seen:?}");
}

// [#9-AC13]
#[test]
fn check_verbose_logs_requests_without_any_part_of_a_token() {
    let scene = Scene::new().with_human();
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
    assert!(all.contains("human     david"), "{all}");
    for token in [AGENT_TOKEN, REVIEWER_TOKEN, HUMAN_TOKEN] {
        assert_no_part_of(token, &all);
    }
}

impl Scene {
    /// Replaces the project config's `identities` block with `identities`
    /// (YAML lines after `identities:`, or nothing for none).
    fn with_identities(self, identities: Option<&str>) -> Self {
        let block = identities
            .map(|ids| format!("identities:\n{ids}"))
            .unwrap_or_default();
        fs::write(
            self.project().join(".devlore/config.yaml"),
            format!(
                "version: 1\nforge:\n  kind: gitea\n  url: {}\n  repo: Fynix/content-planner\n{block}",
                self.stub.url
            ),
        )
        .unwrap();
        self
    }
}

// [#9-AC13]
#[test]
fn an_identity_signed_in_as_the_human_is_refused_by_set_and_check() {
    // The agent has no `user` of its own; the human is `david`.
    let scene = Scene::new()
        .with_human()
        .with_identities(Some("  agent: {}\n"));
    let set = scene.set("agent", HUMAN_TOKEN);
    assert_eq!(set.status.code(), Some(1), "{}", stderr(&set));
    assert!(
        stderr(&set).contains("the human's account (human.user)"),
        "{}",
        stderr(&set)
    );
    assert!(scene.stored().is_empty(), "nothing is stored");

    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_AGENT", HUMAN_TOKEN)
        .env("DEVLORE_TOKEN_HUMAN", HUMAN_TOKEN)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let table = stdout(&out);
    assert!(
        table.contains(
            "agent     david    env DEVLORE_TOKEN_AGENT  signed in as `david`, the human's account"
        ),
        "{table}"
    );
    assert!(
        table.contains("human     david    env DEVLORE_TOKEN_HUMAN  ok"),
        "{table}"
    );
}

// [#9-AC13]
#[test]
fn check_with_only_the_human_configured_checks_the_human() {
    let scene = Scene::new().with_human().with_identities(None);
    let out = scene.check(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "IDENTITY  ACCOUNT  SOURCE                   STATUS\n\
         human     david    env DEVLORE_TOKEN_HUMAN  ok\n"
    );

    // Neither identities nor a human: nothing to check.
    let scene = Scene::new().with_identities(None);
    let out = scene.check(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("no identities (identities.*) and no `human` in the config"),
        "{}",
        stderr(&out)
    );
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
fn set_human_stores_the_humans_token_under_its_own_entry() {
    let scene = Scene::new().with_human();
    let out = scene.set("human", HUMAN_TOKEN);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        scene.session("devlore auth set human", &out),
        format!(
            "$ devlore auth set human\n\
             Token for the human on gitea {SHOWN_URL} (input hidden):\n\
             Checking… authenticated as `david`.\n\
             Stored in the test keychain <keychain> as `devlore-fynix-human`.\n\
             $ echo $?\n0\n"
        )
    );
    assert_eq!(
        scene.stored(),
        vec![(
            "devlore-fynix-human@human".to_string(),
            HUMAN_TOKEN.to_string()
        )]
    );
    assert_no_part_of(HUMAN_TOKEN, &format!("{}{}", stdout(&out), stderr(&out)));

    // `auth check` finds it; an agent's token is not the human's account.
    let out = scene
        .devlore()
        .args(["auth", "check"])
        .env("DEVLORE_TOKEN_AGENT", AGENT_TOKEN)
        .env("DEVLORE_TOKEN_REVIEWER", AGENT_TOKEN)
        .output()
        .unwrap();
    assert!(
        stdout(&out).contains("human     david    keychain                    ok\n"),
        "{}",
        stdout(&out)
    );
    let out = scene.set("human", AGENT_TOKEN);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).ends_with(
            "error: signed in as `agent`, but human.user is `david`; nothing was stored\n"
        ),
        "{}",
        stderr(&out)
    );
}

#[test]
fn set_human_without_the_human_key_says_how_to_add_it() {
    let scene = Scene::new();
    let out = scene.set("human", HUMAN_TOKEN);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: no `human` in the config: set `human.user` to your forge login \
         in your user config (~/.config/devlore/config.yaml)\n"
    );
    assert_eq!(scene.stored(), Vec::new());
}

// [#9-AC12]
#[test]
fn an_identity_cant_be_called_human() {
    // Any name whose token variable is DEVLORE_TOKEN_HUMAN: config refuses
    // it, pointing at the line, before any token is looked up.
    for name in ["human", "Human", "HUMAN"] {
        let scene = Scene::new();
        fs::write(
            scene.project().join(".devlore/config.yaml"),
            format!(
                "version: 1\nforge:\n  kind: gitea\n  url: {}\n  repo: Fynix/content-planner\n\
                 identities:\n  agent: {{ user: agent }}\n  {name}: {{ user: david }}\n",
                scene.stub.url
            ),
        )
        .unwrap();
        let out = scene.check(&[]);
        assert_eq!(out.status.code(), Some(1));
        let err = stderr(&out);
        assert!(
            err.contains(&format!(
                "`identities.{name}`: the name is reserved for the human"
            )) && err.contains(".devlore/config.yaml:8:3"),
            "{err}"
        );
        // No token went anywhere.
        assert!(scene.stub.seen.lock().unwrap().is_empty());
    }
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
