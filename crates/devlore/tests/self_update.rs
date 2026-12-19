//! Tests for issue #15's `devlore self update`: `contract` tests in-process
//! against releases served from memory, a `cli` test of the built binary
//! (a copy of it) against a release served over HTTP on a local port, and
//! the `live` AC13 against the real releases, opt-in with
//! `DEVLORE_LIVE_RELEASE=1`.
//!
//! The "binaries" in these releases are shell scripts that would leave a
//! mark if anything ran them: nothing may.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use devlore::Output;
use devlore::config_cmd::Failure;
use devlore::self_cmd::{self, UpdateEnv};
use sha2::{Digest, Sha256};

const TARGET: &str = "x86_64-unknown-linux-gnu";
const BASE: &str = "https://releases.example/devlore/releases";

/// A dist-style `.tar.xz` holding `devlore-<target>/devlore` (mode 0755)
/// with `binary`, and a README.
fn archive(target: &str, binary: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, bytes, mode) in [
        (
            format!("devlore-{target}/README.md"),
            &b"readme\n"[..],
            0o644,
        ),
        (format!("devlore-{target}/devlore"), binary, 0o755),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(mode);
        h.set_cksum();
        tar.append_data(&mut h, name, bytes).unwrap();
    }
    let tar = tar.into_inner().unwrap();
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut std::io::Cursor::new(tar), &mut xz).unwrap();
    xz
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A script that leaves `mark` if it is ever run.
fn trap(mark: &Path, version: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\ntouch '{}'\necho 'devlore {version} (new)'\n",
        mark.display()
    )
    .into_bytes()
}

/// Release `version` for [`TARGET`], as files by URL.
fn release(version: &str, binary: &[u8], checksum: Checksum) -> HashMap<String, Vec<u8>> {
    let name = format!("devlore-{TARGET}.tar.xz");
    let bytes = archive(TARGET, binary);
    let dir = format!("{BASE}/download/v{version}");
    let mut files = HashMap::new();
    files.insert(
        format!("{BASE}/latest/download/dist-manifest.json"),
        serde_json::json!({ "announcement_tag": format!("v{version}") })
            .to_string()
            .into_bytes(),
    );
    match checksum {
        Checksum::PerFile => {
            files.insert(
                format!("{dir}/{name}.sha256"),
                format!("{}  {name}\n", hex(&bytes)).into_bytes(),
            );
        }
        Checksum::SumFile => {
            files.insert(
                format!("{dir}/sha256.sum"),
                format!(
                    "{}  devlore-other.tar.xz\n{} *{name}\n",
                    "0".repeat(64),
                    hex(&bytes)
                )
                .into_bytes(),
            );
        }
        Checksum::Wrong => {
            files.insert(
                format!("{dir}/{name}.sha256"),
                format!("{}  {name}\n", hex(b"something else")).into_bytes(),
            );
        }
        Checksum::Missing => {}
    }
    files.insert(format!("{dir}/{name}"), bytes);
    files
}

enum Checksum {
    PerFile,
    SumFile,
    Wrong,
    Missing,
}

/// The installed "binary": a script, mode 0755.
fn installed(dir: &Path) -> PathBuf {
    let exe = dir.join("devlore");
    fs::write(&exe, b"#!/bin/sh\necho 'devlore 0.1.0 (old)'\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

fn update(
    files: &HashMap<String, Vec<u8>>,
    exe: &Path,
    current: &str,
    fetched: &Mutex<Vec<String>>,
) -> Result<Output, Failure> {
    let fetch = |url: &str| -> Result<Option<Vec<u8>>, String> {
        fetched.lock().unwrap().push(url.to_string());
        Ok(files.get(url).cloned())
    };
    self_cmd::update(&UpdateEnv {
        base: BASE.into(),
        current: current.into(),
        target: TARGET.into(),
        exe: exe.to_path_buf(),
        fetch: &fetch,
    })
}

fn message(r: Result<Output, Failure>) -> String {
    match r {
        Ok(o) => panic!("should have been refused: {o:?}"),
        Err(Failure::Message(m) | Failure::Rendered(m)) => m,
        Err(Failure::Silent) => String::new(),
    }
}

#[test]
fn a_newer_release_with_a_matching_checksum_replaces_the_binary_keeping_its_mode() {
    for checksum in [Checksum::PerFile, Checksum::SumFile] {
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path());
        let mark = dir.path().join("ran");
        let new = trap(&mark, "0.2.0");
        let files = release("0.2.0", &new, checksum);
        let fetched = Mutex::new(Vec::new());
        let out = update(&files, &exe, "0.1.0", &fetched).unwrap_or_else(|_| panic!("update"));
        assert_eq!(
            out.stdout,
            format!(
                "Updated devlore 0.1.0 → 0.2.0 ({}, SHA-256 verified).\n\
                 This is a 0.x minor release, which may change behaviour: read the changelog.\n",
                exe.display()
            )
        );
        assert_eq!(fs::read(&exe).unwrap(), new);
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!mark.exists(), "nothing downloaded was run");
        // Only the binary is left in the directory: no temporary file.
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }
}

#[test]
fn a_checksum_that_does_not_match_refuses_and_leaves_the_binary_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let exe = installed(dir.path());
    let before = fs::read(&exe).unwrap();
    let files = release(
        "0.2.0",
        &trap(&dir.path().join("ran"), "0.2.0"),
        Checksum::Wrong,
    );
    let m = message(update(&files, &exe, "0.1.0", &Mutex::new(Vec::new())));
    assert!(
        m.starts_with("refused:") && m.contains("nothing was installed"),
        "{m}"
    );
    assert_eq!(fs::read(&exe).unwrap(), before);
}

#[test]
fn a_release_without_a_checksum_refuses_and_leaves_the_binary_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let exe = installed(dir.path());
    let before = fs::read(&exe).unwrap();
    let files = release("0.2.0", b"new", Checksum::Missing);
    let m = message(update(&files, &exe, "0.1.0", &Mutex::new(Vec::new())));
    assert!(m.contains("publishes no checksum"), "{m}");
    assert_eq!(fs::read(&exe).unwrap(), before);
}

#[test]
fn an_equal_or_older_release_changes_nothing_and_downloads_no_archive() {
    let dir = tempfile::tempdir().unwrap();
    let exe = installed(dir.path());
    let before = fs::read(&exe).unwrap();
    for current in ["0.2.0", "0.3.0"] {
        let files = release("0.2.0", b"new", Checksum::PerFile);
        let fetched = Mutex::new(Vec::new());
        let out = update(&files, &exe, current, &fetched).unwrap_or_else(|_| panic!("update"));
        assert!(out.stdout.contains("is up to date"), "{}", out.stdout);
        assert_eq!(
            *fetched.lock().unwrap(),
            [format!("{BASE}/latest/download/dist-manifest.json")]
        );
        assert_eq!(fs::read(&exe).unwrap(), before);
    }
}

#[test]
fn only_https_releases_unless_they_are_on_this_machine() {
    assert_eq!(
        self_cmd::releases_base(None).unwrap(),
        self_cmd::DEFAULT_RELEASES
    );
    assert!(self_cmd::releases_base(Some("http://evil.test/r".into())).is_err());
    assert!(self_cmd::releases_base(Some("http://localhost.evil.test/r".into())).is_err());
    assert!(self_cmd::releases_base(Some("http://127.0.0.1:8080/r/".into())).is_ok());
    assert!(self_cmd::releases_base(Some("https://mirror.example/r".into())).is_ok());
}

/// Serves `files` (by path) on a local port until the test ends; 404 for
/// anything else.
fn serve(files: HashMap<String, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let files = Arc::new(files);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let files = Arc::clone(&files);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let mut stream = stream;
                match files.get(&path) {
                    Some(body) => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                }
            });
        }
    });
    format!("http://{addr}")
}

#[test]
fn the_binary_updates_itself_from_a_release_served_over_http() {
    let target = env!("DEVLORE_TARGET");
    let dir = tempfile::tempdir().unwrap();
    // A copy of the built binary is the installed 0.0.1.
    let exe = dir.path().join("devlore");
    fs::copy(env!("CARGO_BIN_EXE_devlore"), &exe).unwrap();
    let mark = dir.path().join("ran");
    let new = trap(&mark, "9.0.0");
    let name = format!("devlore-{target}.tar.xz");
    let bytes = archive(target, &new);
    let mut files = HashMap::new();
    files.insert(
        "/r/latest/download/dist-manifest.json".to_string(),
        br#"{"announcement_tag":"v9.0.0"}"#.to_vec(),
    );
    files.insert(
        format!("/r/download/v9.0.0/{name}.sha256"),
        format!("{}  {name}\n", hex(&bytes)).into_bytes(),
    );
    files.insert(format!("/r/download/v9.0.0/{name}"), bytes);
    let base = format!("{}/r", serve(files));
    let mut cmd = std::process::Command::new(&exe);
    for (k, _) in std::env::vars_os() {
        let t = k.to_string_lossy().to_lowercase();
        if t.ends_with("_proxy") || t.starts_with("devlore_") {
            cmd.env_remove(&k);
        }
    }
    let out = cmd
        .args(["self", "update"])
        .env("DEVLORE_RELEASES_URL", &base)
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("Updated devlore 0.0.1 → 9.0.0"),
        "{stdout}"
    );
    assert_eq!(fs::read(&exe).unwrap(), new);
    assert!(!mark.exists(), "the downloaded binary was never run");
}

// [#15-AC13]
#[test]
#[ignore = "live: needs DEVLORE_LIVE_RELEASE=1 and a published release"]
fn self_update_installs_the_latest_release() {
    assert!(
        std::env::var("DEVLORE_LIVE_RELEASE").is_ok_and(|v| v == "1"),
        "set DEVLORE_LIVE_RELEASE=1 to update a copy of this build from the real releases"
    );
    let dir = tempfile::tempdir().unwrap();
    // This build (0.0.1) is an installed 0.x release older than the latest.
    let exe = dir.path().join("devlore");
    fs::copy(env!("CARGO_BIN_EXE_devlore"), &exe).unwrap();
    let manifest = self_cmd::http_fetch(&format!(
        "{}/latest/download/dist-manifest.json",
        self_cmd::DEFAULT_RELEASES
    ))
    .unwrap()
    .expect("a published release");
    let latest =
        devlore_core::selfupdate::manifest_version(&serde_json::from_slice(&manifest).unwrap())
            .unwrap();
    let out = std::process::Command::new(&exe)
        .args(["self", "update"])
        .env_remove("DEVLORE_RELEASES_URL")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let version = std::process::Command::new(&exe)
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8_lossy(&version.stdout);
    assert!(
        version.starts_with(&format!("devlore {latest}")),
        "{version}"
    );
}

#[test]
fn a_pre_release_or_a_bare_sum_in_sha256_sum_is_refused_and_setuid_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let exe = installed(dir.path());
    let before = fs::read(&exe).unwrap();
    // A pre-release as the latest: refused, nothing downloaded.
    let mut files = release("0.2.0", b"new", Checksum::PerFile);
    files.insert(
        format!("{BASE}/latest/download/dist-manifest.json"),
        br#"{"announcement_tag":"v0.2.0-rc.1"}"#.to_vec(),
    );
    let fetched = Mutex::new(Vec::new());
    let m = message(update(&files, &exe, "0.1.0", &fetched));
    assert!(m.contains("pre-release"), "{m}");
    assert_eq!(fetched.lock().unwrap().len(), 1);
    // `sha256.sum` holding only a bare sum names no file: refused.
    let mut files = release("0.2.0", b"new", Checksum::Missing);
    let name = format!("devlore-{TARGET}.tar.xz");
    let sum = hex(&files[&format!("{BASE}/download/v0.2.0/{name}")]);
    files.insert(
        format!("{BASE}/download/v0.2.0/sha256.sum"),
        format!("{sum}\n").into_bytes(),
    );
    let m = message(update(&files, &exe, "0.1.0", &Mutex::new(Vec::new())));
    assert!(m.contains("no checksum for"), "{m}");
    assert_eq!(fs::read(&exe).unwrap(), before);
    // A setuid binary is replaced without the setuid bit.
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o4755)).unwrap();
    let files = release("0.2.0", b"new", Checksum::PerFile);
    update(&files, &exe, "0.1.0", &Mutex::new(Vec::new())).unwrap_or_else(|_| panic!("update"));
    assert_eq!(
        fs::metadata(&exe).unwrap().permissions().mode() & 0o7777,
        0o755
    );
}

#[test]
fn self_update_is_refused_in_a_launched_agent_run() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("devlore");
    fs::copy(env!("CARGO_BIN_EXE_devlore"), &exe).unwrap();
    let before = fs::read(&exe).unwrap();
    let mut cmd = std::process::Command::new(&exe);
    for (k, _) in std::env::vars_os() {
        let t = k.to_string_lossy().to_lowercase();
        if t.ends_with("_proxy") || t.starts_with("devlore_") {
            cmd.env_remove(&k);
        }
    }
    let out = cmd
        .args(["self", "update"])
        .current_dir(dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("DEVLORE_RUN", "42:developer")
        // Nothing listens here: a request would fail differently.
        .env("DEVLORE_RELEASES_URL", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("can't update itself from a launched agent run"),
        "{out:?}"
    );
    assert_eq!(fs::read(&exe).unwrap(), before);
}

#[test]
fn with_a_broken_config_self_update_still_scans_the_user_files_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("devlore");
    fs::copy(env!("CARGO_BIN_EXE_devlore"), &exe).unwrap();
    // A project whose config this binary can't read…
    let project = dir.path().join("project");
    fs::create_dir_all(project.join(".devlore")).unwrap();
    fs::write(project.join(".devlore/config.yaml"), "version: 99\n").unwrap();
    // …and, in the user file, worktrees holding a run (of another
    // repository) that counts as live without naming its supervisor.
    let worktrees = dir.path().join("wt");
    let wt = worktrees.join("other-app/7");
    fs::create_dir_all(&wt).unwrap();
    let ok = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&wt)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    fs::create_dir_all(wt.join(".git/devlore")).unwrap();
    fs::write(
        wt.join(".git/devlore/run.json"),
        r#"{"launcher":"orca","issue":7,"role":"developer","agent":"fake","started":"2026-12-19T00:00:00Z","log":"/x.log"}"#,
    )
    .unwrap();
    let xdg = dir.path().join("xdg");
    fs::create_dir_all(xdg.join("devlore")).unwrap();
    fs::write(
        xdg.join("devlore/config.yaml"),
        format!("paths: {{ worktrees: \"{}\" }}\n", worktrees.display()),
    )
    .unwrap();
    let before = fs::read(&exe).unwrap();
    let mut cmd = std::process::Command::new(&exe);
    for (k, _) in std::env::vars_os() {
        let t = k.to_string_lossy().to_lowercase();
        if t.ends_with("_proxy") || t.starts_with("devlore_") || t.starts_with("git_") {
            cmd.env_remove(&k);
        }
    }
    let out = cmd
        .args(["self", "update"])
        .current_dir(&project)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("PATH", "/usr/bin:/bin")
        .env("DEVLORE_RELEASES_URL", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("can't tell whether this is one") && stderr.contains("#7's run"),
        "{stderr}"
    );
    assert_eq!(fs::read(&exe).unwrap(), before);
}
