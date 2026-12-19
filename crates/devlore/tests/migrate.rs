//! `contract` tests for issue #15's `config migrate` write path: the
//! framework with a test-only schema version 0 and a 0 → 1 migration,
//! through `config_cmd::migrate_with` and real files.

use std::fs;
use std::path::{Path, PathBuf};

use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore_core::config::migrate::Migration;
use devlore_core::config::{FileInput, Inputs};

/// Version 0 named an agent's headless command `agents.<id>.cmd`.
const ZERO_TO_ONE: Migration = Migration {
    from: 0,
    to: 1,
    renames: &[("agents.*.cmd", "command")],
    note: "agents.<id>.cmd is now agents.<id>.command",
    transform: None,
};

const PROJECT: &str = "\
# The team's config.
version: 0  # old
extends: base
agents:
  # the one we use
  claude: { cmd: claude -p }
merge:
  rules:
    - { target: main, merger: human }
";

/// The local file names no version (`version` is shared): left alone.
const LOCAL: &str = "\
agents:
  codex: { command: codex exec }
";

/// The files on disk and the inputs `config migrate` reads from them.
fn scene(project: &str, local: &str) -> (tempfile::TempDir, Inputs, Vec<(String, PathBuf)>) {
    let dir = tempfile::tempdir().unwrap();
    let dot = dir.path().join(".devlore");
    fs::create_dir_all(&dot).unwrap();
    let files = [
        (".devlore/config.yaml", dot.join("config.yaml"), project),
        (
            ".devlore/config.local.yaml",
            dot.join("config.local.yaml"),
            local,
        ),
    ];
    let mut paths = Vec::new();
    for (shown, path, text) in &files {
        fs::write(path, text).unwrap();
        paths.push((shown.to_string(), path.clone()));
    }
    let input = |i: usize| FileInput {
        path: files[i].0.into(),
        id: files[i].1.display().to_string(),
        text: files[i].2.into(),
    };
    let inputs = Inputs {
        project: Some(input(0)),
        local: Some(input(1)),
        ..Inputs::default()
    };
    (dir, inputs, paths)
}

fn migrate(dir: &Path, inputs: Inputs, paths: &[(String, PathBuf)]) -> Result<String, Failure> {
    config_cmd::migrate_with(&[ZERO_TO_ONE], 1, dir, Source::Bundled, inputs, paths)
}

#[test]
fn migrate_rewrites_every_older_file_in_place_and_validates() {
    let (dir, inputs, paths) = scene(PROJECT, LOCAL);
    let out = match migrate(dir.path(), inputs, &paths) {
        Ok(o) => o,
        Err(Failure::Message(m) | Failure::Rendered(m)) => panic!("migrate: {m}"),
        Err(Failure::Silent) => panic!("migrate"),
    };
    assert_eq!(
        out,
        ".devlore/config.yaml: version 0 → 1\n\
         \x20 0 → 1: agents.<id>.cmd is now agents.<id>.command\n\
         config is valid\n"
    );
    assert_eq!(
        fs::read_to_string(&paths[0].1).unwrap(),
        PROJECT
            .replace("version: 0  # old", "version: 1  # old")
            .replace("{ cmd: claude -p }", "{ command: claude -p }")
    );
    assert_eq!(fs::read_to_string(&paths[1].1).unwrap(), LOCAL);
    // No temporary file is left behind.
    let names: Vec<_> = fs::read_dir(dir.path().join(".devlore"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
}

#[test]
fn a_migrated_set_that_doesnt_validate_writes_nothing() {
    // The local file sets a shared key: after migration the whole config
    // doesn't validate, so neither file is touched.
    let local = format!("{LOCAL}merge: {{ method: merge }}\n");
    let (dir, inputs, paths) = scene(PROJECT, &local);
    match migrate(dir.path(), inputs, &paths) {
        Err(Failure::Rendered(t)) => assert!(t.contains("nothing was written"), "{t}"),
        Err(Failure::Message(m)) => panic!("unexpected: {m}"),
        Err(Failure::Silent) => panic!("silent"),
        Ok(o) => panic!("should have been refused: {o}"),
    }
    assert_eq!(fs::read_to_string(&paths[0].1).unwrap(), PROJECT);
    assert_eq!(fs::read_to_string(&paths[1].1).unwrap(), local);
}
