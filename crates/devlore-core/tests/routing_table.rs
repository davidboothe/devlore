//! `unit` test for issue #11, AC21: every row of `dl-build-issue`'s routing
//! table, as a recorded history, gives the action that row prescribes.
//!
//! The rows live in `fixtures/routing_table.json`, reconstructed from #11's
//! decision tree and the design docs because the real table couldn't be
//! reached; swap that one file for the real rows. Each failure names its
//! row.

mod common;

use common::history::{History, merge_json, replay, subset};
use serde_json::{Value, json};

const ROUTING_TABLE: &str = include_str!("fixtures/routing_table.json");

/// One row's history: its preludes' steps, then its own.
fn row_history(table: &Value, row: &Value) -> History {
    let mut steps = Vec::new();
    for name in row["prelude"].as_array().expect("prelude") {
        let name = name.as_str().unwrap();
        let prelude = table["preludes"][name]
            .as_array()
            .unwrap_or_else(|| panic!("row {:?}: no prelude {name}", row["name"]));
        steps.extend(prelude.iter().cloned());
    }
    steps.extend(row["steps"].as_array().expect("steps").iter().cloned());
    let mut history = json!({
        "name": row["name"],
        "body_hash": table["body_hash"],
        "steps": steps,
    });
    for key in ["config", "policy"] {
        if let Some(v) = row.get(key) {
            merge_json(&mut history, &json!({ key: v }));
        }
    }
    History::from_value(&history)
}

// [#11-AC21]
#[test]
fn every_routing_table_row_gives_its_action() {
    let table: Value = serde_json::from_str(ROUTING_TABLE).unwrap();
    let rows = table["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    let mut failures = Vec::new();
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let rule = row["rule"].as_str().unwrap();
        let history = row_history(&table, row);
        let (world, _) = replay(&history);
        let actual = world.next().to_json();
        if !subset(&row["expect"], &actual) {
            failures.push(format!(
                "row {name:?} ({rule}): expected {}, got {actual}",
                row["expect"]
            ));
        }
        if !world.build().ignored.is_empty() {
            failures.push(format!(
                "row {name:?}: events ignored: {:?}",
                world.build().ignored
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn row_names_are_unique() {
    let table: Value = serde_json::from_str(ROUTING_TABLE).unwrap();
    let mut names: Vec<&str> = table["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count);
}
