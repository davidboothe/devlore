//! The `devlore:v1` event marker (issue #8, AC1 to AC5).

use devlore_core::event::{Event, EventKind, IgnoreReason, Parsed, parse};
use proptest::prelude::*;
use serde_json::{Map, Value, json};

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn ignored(reason: IgnoreReason, raw: Option<Value>) -> Parsed {
    Parsed::Ignored {
        reason,
        raw: raw.map(object),
    }
}

// [#8-AC1]
#[test]
fn first_line_marker_parses_into_an_event_with_its_body() {
    let comment = concat!(
        r#"<!-- devlore:v1 {"id":"ev_01JF8ZK3M5N7Q9R1S3T5V7X9Z1","kind":"review","round":1,"verdict":"changes"} -->"#,
        "\n**reviewer · codex** · Review round 1: changes requested\n\n- R1.1\n",
    );

    assert_eq!(
        parse(comment),
        Parsed::Event(Event {
            id: "ev_01JF8ZK3M5N7Q9R1S3T5V7X9Z1".into(),
            kind: EventKind::Review,
            fields: object(json!({ "round": 1, "verdict": "changes" })),
            body: "**reviewer · codex** · Review round 1: changes requested\n\n- R1.1\n".into(),
        })
    );
}

// [#8-AC1]
#[test]
fn marker_alone_has_an_empty_body_and_crlf_is_tolerated() {
    let Parsed::Event(event) = parse(r#"<!-- devlore:v1 {"id":"ev_1","kind":"qa"} -->"#) else {
        panic!("expected an event");
    };
    assert_eq!((event.kind, event.body.as_str()), (EventKind::Qa, ""));

    let Parsed::Event(event) = parse("<!-- devlore:v1 {\"id\":\"ev_1\",\"kind\":\"qa\"} -->\r\nok")
    else {
        panic!("expected an event");
    };
    assert_eq!(event.body, "ok");
}

// [#8-AC2]
#[test]
fn marker_on_the_second_line_or_no_marker_is_not_an_event() {
    let marker = r#"<!-- devlore:v1 {"id":"ev_1","kind":"review","round":1} -->"#;
    for comment in [
        format!("Some prose first\n{marker}\nbody"),
        format!("\n{marker}"),
        "Just a comment, no marker at all.".to_string(),
        String::new(),
        r#"<!-- devlore:spec v1 {"type":"feature"} -->"#.to_string(),
        "<!-- devlore:verbose -->".to_string(),
        "<!-- a plain html comment -->".to_string(),
    ] {
        assert_eq!(parse(&comment), Parsed::NotAnEvent, "{comment:?}");
    }
}

// [#8-AC3]
#[test]
fn marker_whose_json_does_not_parse_is_ignored_as_malformed() {
    for comment in [
        r#"<!-- devlore:v1 {"id":"ev_1","kind":"review", -->"#,
        "<!-- devlore:v1 not json -->",
        "<!-- devlore:v1  -->",
        "<!-- devlore:v1 -->",
        r#"<!-- devlore:v1 ["id","kind"] -->"#,
        r#"<!-- devlore:v1 {"id":"ev_1","kind":"review"}"#,
        r#"<!-- devlore:v1{"id":"ev_1","kind":"review"} -->"#,
        r#"<!-- devlore:v1 {"kind":"review"} -->"#,
        r#"<!-- devlore:v1 {"id":7,"kind":"review"} -->"#,
        r#"<!-- devlore:v1 {"id":"ev_1","kind":null} -->"#,
        "<!-- devlore:v1",
    ] {
        assert_eq!(
            parse(comment),
            ignored(IgnoreReason::Malformed, None),
            "{comment:?}"
        );
    }
}

proptest! {
    // [#8-AC3]
    #[test]
    fn parse_never_panics(first in ".*", rest in ".*") {
        let _ = parse(&format!("{first}\n{rest}"));
        let _ = parse(&format!("<!-- devlore:v1 {first} -->\n{rest}"));
        let _ = parse(&format!("<!-- devlore:v{first}"));
    }
}

// [#8-AC5]
#[test]
fn other_versions_are_ignored_as_unsupported_with_raw_fields_kept() {
    assert_eq!(
        parse("<!-- devlore:v9 {\"id\":\"ev_1\",\"kind\":\"warp\",\"x\":[1]} -->\nbody"),
        ignored(
            IgnoreReason::UnsupportedVersion,
            Some(json!({ "id": "ev_1", "kind": "warp", "x": [1] }))
        )
    );
    // Where the payload isn't a JSON object, there is nothing to keep.
    assert_eq!(
        parse("<!-- devlore:v2 something else entirely -->"),
        ignored(IgnoreReason::UnsupportedVersion, None)
    );
    assert_eq!(
        parse("<!-- devlore:v10 {} -->"),
        ignored(IgnoreReason::UnsupportedVersion, Some(json!({})))
    );
}

// [#8-AC5]
#[test]
fn unknown_kind_is_ignored_with_raw_fields_kept() {
    assert_eq!(
        parse(
            "<!-- devlore:v1 {\"id\":\"ev_1\",\"kind\":\"from_the_future\",\"warp\":9} -->\nbody"
        ),
        ignored(
            IgnoreReason::UnknownKind,
            Some(json!({ "id": "ev_1", "kind": "from_the_future", "warp": 9 }))
        )
    );
}

// [#8-AC4]
#[test]
fn unknown_fields_survive_a_round_trip_and_close_no_comment_early() {
    let event = Event {
        id: "ev_01JF8ZK3M5N7Q9R1S3T5V7X9Z1".into(),
        kind: EventKind::FixCheck,
        fields: object(json!({
            "finding": "R1.1",
            "added_by_a_newer_binary": { "nested": ["-->", "--!>", "a--!>b-->c", "line\nbreak"] },
            "also--!>in-a-key": "x",
        })),
        body: "Fix holds.\n".into(),
    };
    let comment = event.to_comment();

    let marker = comment.lines().next().unwrap();
    assert!(marker.starts_with(
        "<!-- devlore:v1 {\"id\":\"ev_01JF8ZK3M5N7Q9R1S3T5V7X9Z1\",\"kind\":\"fix_check\","
    ));
    assert_eq!(marker.matches("-->").count(), 1, "{marker}");
    assert_eq!(marker.matches("--!>").count(), 0, "{marker}");
    assert_eq!(parse(&comment), Parsed::Event(event));
}

/// Any JSON value, nested a few levels deep.
fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>()
            .prop_filter("finite", |f| f.is_finite())
            .prop_map(Value::from),
        any::<String>().prop_map(Value::from),
        "[-> <!]{0,8}".prop_map(Value::from),
        "(-->|--!>|[-!> a]){0,6}".prop_map(Value::from),
        // Numbers beyond i64/u64/f64 precision, kept digit for digit.
        "-?[1-9][0-9]{19,40}(\\.[0-9]{1,30})?"
            .prop_map(|n| serde_json::from_str::<Value>(&n).unwrap()),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(any::<String>(), inner, 0..4)
                .prop_map(|map| Value::Object(map.into_iter().collect())),
        ]
    })
}

/// Any event of any known kind, with arbitrary extra fields.
fn event() -> impl Strategy<Value = Event> {
    (
        "ev_[0-9A-HJKMNP-TV-Z]{26}",
        prop::sample::select(EventKind::ALL.to_vec()),
        prop::collection::btree_map(
            prop_oneof![any::<String>(), "(--!>|-->|[-!>k]){0,4}"]
                .prop_filter("not id or kind", |k| k != "id" && k != "kind"),
            json_value(),
            0..6,
        ),
        prop_oneof![any::<String>(), "(--!>|-->|[a\n]){0,6}"],
    )
        .prop_map(|(id, kind, fields, body)| Event {
            id,
            kind,
            fields: fields.into_iter().collect(),
            body,
        })
}

proptest! {
    // [#8-AC4]
    #[test]
    fn serialize_then_parse_gives_back_the_event(event in event()) {
        let marker = event.marker();
        prop_assert!(!marker.contains("--!>"), "marker leaks `--!>`: {}", marker);
        prop_assert_eq!(marker.matches("-->").count(), 1, "marker: {}", marker);
        prop_assert!(marker.ends_with("-->"), "marker: {}", marker);
        prop_assert_eq!(parse(&event.to_comment()), Parsed::Event(event));
    }
}

// [#8-AC4]
#[test]
fn every_known_kind_round_trips_by_name() {
    for kind in EventKind::ALL {
        assert_eq!(EventKind::from_name(kind.as_str()), Some(kind));
    }
    assert_eq!(EventKind::from_name("from_the_future"), None);
}

#[test]
fn kind_names_match_the_documented_list() {
    let names: Vec<&str> = EventKind::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        names,
        [
            "review_request",
            "change_request",
            "spec_approval",
            "drift",
            "escalation",
            "review",
            "response",
            "ruling",
            "fix_check",
            "qa",
            "merge_approval",
            "decision",
            "spec_start",
            "spec_submit",
            "spec_review",
            "pr_open",
            "issue_closed",
            "sequence",
            "run_request",
            "integration_review",
        ]
    );
    // The old name is no longer a kind.
    assert_eq!(EventKind::from_name("approval"), None);
}

#[test]
fn big_unknown_numbers_survive_exactly() {
    let comment = "<!-- devlore:v1 {\"id\":\"ev_1\",\"kind\":\"qa\",\
                   \"future_counter\":18446744073709551617,\
                   \"tiny\":-123456789012345678901234567890,\
                   \"precise\":0.1000000000000000000000000000001} -->\nbody";
    let Parsed::Event(event) = parse(comment) else {
        panic!("not an event");
    };
    let marker = event.marker();
    for digits in [
        "\"future_counter\":18446744073709551617",
        "\"tiny\":-123456789012345678901234567890",
        "\"precise\":0.1000000000000000000000000000001",
    ] {
        assert!(marker.contains(digits), "{marker}");
    }
    assert_eq!(parse(&event.to_comment()), Parsed::Event(event));
}
