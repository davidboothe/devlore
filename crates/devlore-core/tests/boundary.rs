//! Enforces "no I/O in core" (issue #7, AC3): `devlore-core` must not depend,
//! directly or through other crates, on any crate that does network,
//! filesystem-locking, keychain or async I/O.
//!
//! Only normal and build dependencies count. Dev-dependencies never reach the
//! library that other crates link.

use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;

use serde_json::{Value, json};

/// Crates `devlore-core` must never depend on.
const DENY_LIST: &[&str] = &["reqwest", "hyper", "keyring", "fs4", "rust-embed", "tokio"];

/// A denied crate found in the dependency tree, with the path that reaches it.
#[derive(Debug, PartialEq, Eq)]
struct Violation {
    krate: String,
    /// Package names from the root to the denied crate, inclusive.
    path: Vec<String>,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` is on the deny list: {}",
            self.krate,
            self.path.join(" -> ")
        )
    }
}

/// Walks the resolved dependency graph in `cargo metadata --format-version 1`
/// output from the workspace package `root`, following normal and build
/// dependencies, and returns every denied crate it reaches with the shortest
/// path to it.
fn find_denied(metadata: &Value, root: &str, deny: &[&str]) -> Result<Vec<Violation>, String> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or("metadata has no packages")?;
    let names: HashMap<&str, &str> = packages
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p["name"].as_str()?)))
        .collect();
    let members: HashSet<&str> = metadata["workspace_members"]
        .as_array()
        .ok_or("metadata has no workspace_members")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let root_id = members
        .iter()
        .copied()
        .find(|id| names.get(id) == Some(&root))
        .ok_or_else(|| format!("{root} is not a workspace member"))?;

    let nodes = metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("metadata has no resolve graph")?;
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    for node in nodes {
        let Some(id) = node["id"].as_str() else {
            continue;
        };
        let deps = node["deps"].as_array().into_iter().flatten();
        let linked = deps.filter(|dep| {
            dep["dep_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|kind| kind["kind"].as_str() != Some("dev"))
        });
        edges.insert(id, linked.filter_map(|dep| dep["pkg"].as_str()).collect());
    }

    // Breadth-first, so each reported path is a shortest one.
    let mut parent: HashMap<&str, &str> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::from([root_id]);
    let mut queue = VecDeque::from([root_id]);
    let mut violations = Vec::new();
    while let Some(id) = queue.pop_front() {
        let name = names.get(id).copied().unwrap_or(id);
        if id != root_id && deny.contains(&name) {
            let mut path = vec![name.to_string()];
            let mut at = id;
            while let Some(&up) = parent.get(at) {
                path.push(names.get(up).copied().unwrap_or(up).to_string());
                at = up;
            }
            path.reverse();
            violations.push(Violation {
                krate: name.to_string(),
                path,
            });
            continue;
        }
        for &dep in edges.get(id).into_iter().flatten() {
            if seen.insert(dep) {
                parent.insert(dep, id);
                queue.push_back(dep);
            }
        }
    }
    Ok(violations)
}

fn cargo_metadata() -> Value {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");
    let out = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
            manifest,
        ])
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cargo metadata")
}

// [#7-AC3]
#[test]
fn core_depends_on_no_denied_crate() {
    let violations = find_denied(&cargo_metadata(), "devlore-core", DENY_LIST).unwrap();
    let report: Vec<String> = violations.iter().map(ToString::to_string).collect();
    assert!(
        violations.is_empty(),
        "devlore-core must stay pure (no network, filesystem or clock):\n{}",
        report.join("\n")
    );
}

/// A package entry for synthetic metadata.
fn pkg(name: &str) -> Value {
    json!({ "id": format!("{name} 1.0.0"), "name": name })
}

/// A resolve node with `(dep name, kind)` edges; kind is null, "dev" or "build".
fn node(name: &str, deps: &[(&str, Value)]) -> Value {
    let deps: Vec<Value> = deps
        .iter()
        .map(|(dep, kind)| {
            json!({
                "name": dep.replace('-', "_"),
                "pkg": format!("{dep} 1.0.0"),
                "dep_kinds": [{ "kind": kind, "target": null }],
            })
        })
        .collect();
    json!({ "id": format!("{name} 1.0.0"), "deps": deps })
}

// [#7-AC3]
#[test]
fn denied_crate_is_reported_with_its_path() {
    let metadata = json!({
        "packages": [
            pkg("devlore-core"), pkg("foo"), pkg("bar"), pkg("reqwest"),
            pkg("tokio"), pkg("fs4"), pkg("serde"),
        ],
        "workspace_members": ["devlore-core 1.0.0"],
        "resolve": { "nodes": [
            node("devlore-core", &[
                ("foo", Value::Null),
                ("serde", Value::Null),
                ("tokio", json!("dev")),
                ("bar", json!("build")),
            ]),
            node("foo", &[("reqwest", Value::Null)]),
            node("bar", &[("fs4", Value::Null)]),
            node("reqwest", &[]),
            node("tokio", &[]),
            node("fs4", &[]),
            node("serde", &[]),
        ]},
    });

    let violations = find_denied(&metadata, "devlore-core", DENY_LIST).unwrap();

    // The dev-dependency on tokio doesn't count; the normal and build paths do.
    assert_eq!(
        violations,
        [
            Violation {
                krate: "reqwest".into(),
                path: ["devlore-core", "foo", "reqwest"]
                    .map(String::from)
                    .to_vec(),
            },
            Violation {
                krate: "fs4".into(),
                path: ["devlore-core", "bar", "fs4"].map(String::from).to_vec(),
            },
        ]
    );
    assert_eq!(
        violations[0].to_string(),
        "`reqwest` is on the deny list: devlore-core -> foo -> reqwest"
    );
}
