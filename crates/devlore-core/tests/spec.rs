//! `unit` tests for issue #10's spec render, read and validate (AC3 to AC9),
//! over the shared fixtures in `fixtures/spec/`.

use devlore_core::config::{
    Config, FileInput, Inputs, PresetFile, PresetLoader, PresetOrigin, PresetRef, resolve,
};
use devlore_core::spec::events::{handoff_acs, request_hash};
use devlore_core::spec::model::{spec_type, template};
use devlore_core::spec::read::{ReadError, read};
use devlore_core::spec::render::render;
use devlore_core::spec::validate::{
    Diagnostic, HandoffRecord, History, Level, report, validate, validate_body,
};
use devlore_core::spec::{Ac, Spec};

const BASE: &str = include_str!("../../../content/presets/base.yaml");
const WEBAPP: &str = include_str!("../../../content/presets/webapp.yaml");
const WEBAPP_NUXT: &str = include_str!("../../../content/presets/webapp-nuxt.yaml");

const EXPORT_CAMPAIGN: &str = include_str!("fixtures/spec/export-campaign.json");
const EXPORT_CAMPAIGN_REVERSED: &str = include_str!("fixtures/spec/export-campaign.reversed.json");
const EXPORT_CAMPAIGN_REQUEST: &str = include_str!("fixtures/spec/export-campaign.request.md");
const EXPORT_CAMPAIGN_BODY: &str = include_str!("fixtures/spec/export-campaign.body.md");
const EDITED_ON_FORGE: &str = include_str!("fixtures/spec/edited-on-forge.md");
const LOGIN_BUG: &str = include_str!("fixtures/spec/login-bug.json");
const LOGIN_BUG_REQUEST: &str = include_str!("fixtures/spec/login-bug.request.md");

/// Bundled presets, from `content/presets/`.
struct Bundled;

impl PresetLoader for Bundled {
    fn load(&self, _from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let PresetRef::Bundled(name) = reference else {
            return Err("no local presets here".into());
        };
        let text = match name.as_str() {
            "base" => BASE,
            "webapp" => WEBAPP,
            "webapp-nuxt" => WEBAPP_NUXT,
            _ => return Err("no bundled preset with that name".into()),
        };
        Ok(PresetFile {
            id: format!("bundled:{name}"),
            origin: PresetOrigin::Bundled {
                name: name.clone(),
                path: format!("content/presets/{name}.yaml"),
            },
            text: text.into(),
        })
    }
}

fn config_from(project: &str) -> Config {
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: ".devlore/config.yaml".into(),
            text: project.into(),
        }),
        ..Inputs::default()
    };
    match resolve(&inputs, &Bundled) {
        Ok(r) => r.config,
        Err(e) => panic!("config failed:\n{e}"),
    }
}

/// The content-planner setup: `webapp-nuxt`, with agent and reviewer identities.
fn config() -> Config {
    config_from(
        "version: 1\nextends: webapp-nuxt\nidentities:\n  agent: { user: agent }\n  reviewer: { user: reviewer }\n",
    )
}

fn spec(json: &str) -> Spec {
    serde_json::from_str(json).expect("fixture parses")
}

fn export_campaign() -> Spec {
    spec(EXPORT_CAMPAIGN)
}

fn render_spec(spec: &Spec, request: &str) -> String {
    let config = config();
    let ty = spec_type(&config, &spec.spec_type).unwrap();
    render(spec, ty, Some(request))
}

/// A history with the request recorded and no hand-offs.
fn started(request: &str) -> History {
    History {
        handoffs: Vec::new(),
        request_hash: Some(request_hash(request)),
    }
}

fn diag(level: Level, subject: &str, message: &str) -> Diagnostic {
    Diagnostic {
        level,
        subject: subject.into(),
        message: message.into(),
    }
}

#[test]
fn bundled_webapp_presets_resolve_with_both_spec_types() {
    let config = config();
    let types = config.spec.as_ref().unwrap().types.as_ref().unwrap();
    assert_eq!(types.keys().collect::<Vec<_>>(), ["bug", "feature"]);
    let commands = config.commands.as_ref().unwrap();
    assert_eq!(commands["install"], "pnpm install");
    let webapp = config_from("version: 1\nextends: webapp\n");
    assert_eq!(webapp.commands.as_ref().unwrap()["install"], "npm install");
    assert!(webapp.spec.unwrap().types.unwrap().contains_key("feature"));
}

#[test]
fn template_lists_sections_in_type_order() {
    let text = template(&config(), "feature").unwrap();
    insta::assert_snapshot!(text);
    let skeleton: Spec = serde_json::from_str(&text).unwrap();
    assert_eq!(skeleton.acs[0].level, "unit|route|story|qa");
    assert!(template(&config(), "epic").is_err());
}

#[test]
fn export_campaign_fixture_is_valid_and_matches_its_body_fixture() {
    let spec = export_campaign();
    let config = config();
    let history = started(EXPORT_CAMPAIGN_REQUEST);
    assert_eq!(
        validate(&spec, Some(EXPORT_CAMPAIGN_REQUEST), &config, &history),
        []
    );
    assert_eq!(spec.acs.len(), 5);
    assert_eq!(
        render_spec(&spec, EXPORT_CAMPAIGN_REQUEST),
        EXPORT_CAMPAIGN_BODY
    );
    let (_, diagnostics) = validate_body(EXPORT_CAMPAIGN_BODY, &config, &history);
    assert_eq!(diagnostics, []);
}

// [#10-AC3]
#[test]
fn same_spec_with_keys_in_another_order_renders_the_same_bytes() {
    let a = render_spec(&export_campaign(), EXPORT_CAMPAIGN_REQUEST);
    let b = render_spec(&spec(EXPORT_CAMPAIGN_REVERSED), EXPORT_CAMPAIGN_REQUEST);
    assert_eq!(a.as_bytes(), b.as_bytes());
}

// [#10-AC4]
#[test]
fn sections_follow_the_type_and_acs_are_grouped() {
    let body = render_spec(&spec(EXPORT_CAMPAIGN_REVERSED), EXPORT_CAMPAIGN_REQUEST);
    insta::assert_snapshot!(body);
}

// [#10-AC5]
#[test]
fn every_bundled_type_round_trips_through_render_and_read() {
    let config = config();
    let examples = [
        ("feature", EXPORT_CAMPAIGN, EXPORT_CAMPAIGN_REQUEST),
        ("bug", LOGIN_BUG, LOGIN_BUG_REQUEST),
    ];
    let types = config.spec.as_ref().unwrap().types.as_ref().unwrap();
    let covered: Vec<&str> = examples.iter().map(|(t, _, _)| *t).collect();
    for ty in types.keys() {
        assert!(covered.contains(&ty.as_str()), "no example for type {ty}");
    }
    for (ty, json, request) in examples {
        let input = spec(json);
        assert_eq!(input.spec_type, ty);
        let body = render_spec(&input, request);
        let back = read(&body, &config).unwrap();
        assert_eq!(back.spec, input, "type {ty}");
        assert_eq!(back.original_request.as_deref(), Some(request.trim_end()));
        assert_eq!(
            validate(&back.spec, Some(request), &config, &started(request)),
            [],
            "type {ty}"
        );
    }
}

// [#10-AC6]
#[test]
fn body_edited_on_the_forge_reads_and_reports_its_problems() {
    let config = config();
    let history = started(EXPORT_CAMPAIGN_REQUEST);
    let back = read(EDITED_ON_FORGE, &config).unwrap();
    // It reads into JSON, keeping the new section.
    let json = serde_json::to_string(&back.spec).unwrap();
    let again: Spec = serde_json::from_str(&json).unwrap();
    assert_eq!(again, back.spec);
    assert!(back.spec.sections.contains_key("Notes"));
    assert_eq!(back.spec.acs.len(), 5);

    let (_, diagnostics) = validate_body(EDITED_ON_FORGE, &config, &history);
    assert_eq!(
        diagnostics,
        [
            diag(
                Level::Error,
                "Notes",
                "unknown section: type `feature` has no such section"
            ),
            diag(Level::Error, "AC4", "missing THEN"),
            diag(
                Level::Warn,
                "diagrams",
                "mermaid block 1 doesn't mention any AC"
            ),
        ]
    );
    assert_eq!(
        report(&diagnostics),
        "error  Notes         unknown section: type `feature` has no such section\n\
         error  AC4           missing THEN\n\
         warn   diagrams      mermaid block 1 doesn't mention any AC\n\
         2 errors, 1 warning\n"
    );
}

/// The history of AC7: AC1 to AC5 of the Export campaign at hand-off 1.
fn handed_off_once() -> History {
    let acs = handoff_acs(&export_campaign())
        .into_iter()
        .map(|(id, fp)| (id.parse().unwrap(), fp))
        .collect();
    History {
        handoffs: vec![HandoffRecord { number: 1, acs }],
        request_hash: Some(request_hash(EXPORT_CAMPAIGN_REQUEST)),
    }
}

fn different_criterion(id: u64) -> Ac {
    Ac {
        id: Some(id),
        group: "Export file".into(),
        level: "unit".into(),
        given: "a campaign with a scheduled post".into(),
        when: "the campaign is exported".into(),
        then: "the scheduled post's file records its publish date".into(),
        extra: String::new(),
    }
}

// [#10-AC7]
#[test]
fn reusing_a_retired_id_for_a_different_criterion_fails() {
    let config = config();
    let history = handed_off_once();
    let mut reused = export_campaign();
    reused.acs.retain(|ac| ac.id != Some(2));
    reused.acs.push(different_criterion(2));
    assert_eq!(
        validate(&reused, Some(EXPORT_CAMPAIGN_REQUEST), &config, &history),
        [diag(
            Level::Error,
            "AC2",
            "id was used at hand-off 1 for a different criterion; use a new id (next free: AC6)"
        )]
    );

    let mut renumbered = export_campaign();
    renumbered.acs.retain(|ac| ac.id != Some(2));
    renumbered.acs.push(different_criterion(6));
    assert_eq!(
        validate(
            &renumbered,
            Some(EXPORT_CAMPAIGN_REQUEST),
            &config,
            &history
        ),
        []
    );
}

#[test]
fn rewording_one_of_when_or_then_is_an_edit_not_a_new_criterion() {
    let config = config();
    let history = handed_off_once();
    let mut edited = export_campaign();
    edited.acs[1].then = "its file is named after the post's URL slug".into();
    edited.acs[1].when = "  Its   campaign is EXPORTED ".into();
    edited.acs[2].when = "an export is requested over the API".into();
    assert_eq!(
        validate(&edited, Some(EXPORT_CAMPAIGN_REQUEST), &config, &history),
        []
    );
}

// [#10-AC8]
#[test]
fn edited_original_request_fails() {
    let config = config();
    let body = render_spec(&export_campaign(), EXPORT_CAMPAIGN_REQUEST)
        .replace("send it to a reviewer", "send it to anyone");
    let (_, diagnostics) = validate_body(&body, &config, &started(EXPORT_CAMPAIGN_REQUEST));
    assert_eq!(
        diagnostics,
        [diag(Level::Error, "original", "original request changed")]
    );
}

/// Config with a type whose section must contain a table, for that row.
fn config_with_table_type() -> Config {
    config_from(
        "version: 1\nextends: base\nspec:\n  types:\n    mechanic:\n      sections:\n        \
         - { id: goal, heading: Player goal, required: true }\n        \
         - { id: tuning, heading: Tuning values, required: true, must_contain: table }\n        \
         - { id: acs, heading: Acceptance criteria, required: true, kind: acceptance_criteria, min: 2 }\n",
    )
}

// [#10-AC9]
#[test]
fn each_failing_row_of_the_validation_table_gives_exactly_its_diagnostic() {
    let config = config();
    let request = EXPORT_CAMPAIGN_REQUEST;
    let history = started(request);
    let base = export_campaign();
    let with = |f: &dyn Fn(&mut Spec)| {
        let mut s = base.clone();
        f(&mut s);
        s
    };
    let check_spec = |row: &str, s: &Spec, want: Diagnostic| {
        let got = validate(s, Some(request), &config, &history);
        assert_eq!(got, std::slice::from_ref(&want), "row: {row}");
        // The same problem in a rendered body gives the same diagnostic.
        let (_, from_body) = validate_body(&render_spec(s, request), &config, &history);
        assert_eq!(from_body, [want], "row (body): {row}");
    };

    // Header block present, type known.
    let body = render_spec(&base, request);
    let headless = body.split_once('\n').unwrap().1;
    assert_eq!(
        validate_body(headless, &config, &history).1,
        [diag(
            Level::Error,
            "header",
            "the first line is not a `devlore:spec v1` header"
        )]
    );
    let unknown = with(&|s| s.spec_type = "epic".into());
    assert_eq!(
        validate(&unknown, Some(request), &config, &history),
        [diag(
            Level::Error,
            "header",
            "type `epic` is not one of: bug, feature"
        )]
    );
    assert!(matches!(
        read(&body.replace("\"feature\"", "\"epic\""), &config),
        Err(ReadError::UnknownType(_))
    ));

    // Required sections present and not empty.
    check_spec(
        "required missing",
        &with(&|s| {
            s.sections.remove("data");
        }),
        diag(Level::Error, "data", "required section is missing"),
    );
    check_spec(
        "required empty",
        &with(&|s| {
            s.sections.insert("data".into(), String::new());
        }),
        diag(Level::Error, "data", "required section is empty"),
    );

    // Unknown sections.
    check_spec(
        "unknown section",
        &with(&|s| {
            s.sections.insert("notes".into(), "Some notes.".into());
        }),
        diag(
            Level::Error,
            "notes",
            "unknown section: type `feature` has no such section",
        ),
    );

    // Conditional sections (when_ui).
    check_spec(
        "when_ui",
        &with(&|s| {
            s.sections.remove("visuals");
        }),
        diag(
            Level::Error,
            "visuals",
            "required section is missing (ui is true)",
        ),
    );
    assert_eq!(
        validate(
            &with(&|s| {
                s.ui = false;
                s.sections.remove("visuals");
            }),
            Some(request),
            &config,
            &history
        ),
        []
    );

    // must_contain: mermaid.
    check_spec(
        "must_contain mermaid",
        &with(&|s| {
            s.sections
                .insert("diagrams".into(), "The flow is described in AC1.".into());
        }),
        diag(Level::Error, "diagrams", "must contain a ```mermaid block"),
    );

    // AC fields: level from ac.levels, and given / when / then.
    check_spec(
        "AC level",
        &with(&|s| s.acs[2].level = "e2e".into()),
        diag(
            Level::Error,
            "AC3",
            "level `e2e` is not one of: unit, route, story, qa",
        ),
    );
    check_spec(
        "AC given",
        &with(&|s| s.acs[0].given = String::new()),
        diag(Level::Error, "AC1", "missing GIVEN"),
    );
    check_spec(
        "AC id",
        &with(&|s| s.acs[4].id = None),
        diag(Level::Error, "AC?", "missing id"),
    );

    // AC ids unique, never reused or renumbered.
    let mut dup = base.clone();
    dup.acs[4].id = Some(4);
    assert_eq!(
        validate(&dup, Some(request), &config, &history),
        [diag(Level::Error, "AC4", "id is used more than once")]
    );
    let mut reused = base.clone();
    reused.acs[1] = different_criterion(2);
    assert_eq!(
        validate(&reused, Some(request), &config, &handed_off_once()),
        [diag(
            Level::Error,
            "AC2",
            "id was used at hand-off 1 for a different criterion; use a new id (next free: AC6)"
        )]
    );

    // Original request unchanged.
    assert_eq!(
        validate(&base, Some("Something else."), &config, &history),
        [diag(Level::Error, "original", "original request changed")]
    );

    // Images point at the assets branch.
    check_spec(
        "image host",
        &with(&|s| {
            s.sections.insert(
                "visuals".into(),
                "![Export dialog](https://i.imgur.com/export.png)".into(),
            );
        }),
        diag(
            Level::Warn,
            "visuals",
            "image `https://i.imgur.com/export.png` is not on the assets branch `devlore-assets`",
        ),
    );

    // No code references.
    check_spec(
        "code reference",
        &with(&|s| {
            s.sections.insert(
                "constraints".into(),
                "- Reuse the zip writer in `app/export.ts:42`.".into(),
            );
        }),
        diag(
            Level::Warn,
            "constraints",
            "code reference `app/export.ts:42`: specs describe behavior, not files",
        ),
    );

    // Diagrams label ACs.
    check_spec(
        "unlabeled diagram",
        &with(&|s| {
            let text = format!(
                "{}\n\n```mermaid\nflowchart LR\n  A --> B\n```",
                s.sections["diagrams"]
            );
            s.sections.insert("diagrams".into(), text);
        }),
        diag(
            Level::Warn,
            "diagrams",
            "mermaid block 2 doesn't mention any AC",
        ),
    );

    // must_contain: table, and `min` on the AC section.
    let config = config_with_table_type();
    let mechanic = |tuning: &str, acs: usize| Spec {
        spec_type: "mechanic".into(),
        sections: [
            ("goal".to_string(), "Jump higher.".to_string()),
            ("tuning".to_string(), tuning.to_string()),
        ]
        .into(),
        acs: base.acs[..acs].to_vec(),
        ..Spec::default()
    };
    let table = "| Value | Default |\n| --- | --- |\n| height | 2 |";
    assert_eq!(
        validate(&mechanic(table, 2), None, &config, &History::default()),
        []
    );
    assert_eq!(
        validate(
            &mechanic("Height is 2.", 2),
            None,
            &config,
            &History::default()
        ),
        [diag(
            Level::Error,
            "tuning",
            "must contain a markdown table"
        )]
    );
    assert_eq!(
        validate(&mechanic(table, 1), None, &config, &History::default()),
        [diag(
            Level::Error,
            "acs",
            "needs at least 2 acceptance criteria, has 1"
        )]
    );
}

#[test]
fn code_reference_lint_follows_config() {
    let mut s = export_campaign();
    s.sections
        .insert("constraints".into(), "Keep `app/export.ts:42`.".into());
    for (level, want) in [("off", None), ("error", Some(Level::Error))] {
        let config = config_from(&format!(
            "version: 1\nextends: webapp\nspec:\n  lint:\n    code_references: {level}\n"
        ));
        let got = validate(&s, None, &config, &History::default());
        assert_eq!(got.first().map(|d| d.level), want, "{level}");
    }
}

#[test]
fn body_without_original_request_block_reports_it_missing() {
    let config = config();
    let ty = spec_type(&config, "feature").unwrap();
    let body = render(&export_campaign(), ty, None);
    assert_eq!(
        validate_body(&body, &config, &started(EXPORT_CAMPAIGN_REQUEST)).1,
        [diag(
            Level::Error,
            "original",
            "original request block is missing"
        )]
    );
}

/// A blank line inside GIVEN, WHEN or THEN would end the bullet in the
/// rendered body, so the body wouldn't read back as the same spec.
/// Validation refuses it and points at `extra`.
#[test]
fn a_blank_line_inside_an_ac_field_is_an_error() {
    let config = config();
    let request = EXPORT_CAMPAIGN_REQUEST;
    let history = started(request);
    for (field, word) in [("given", "given"), ("when", "when"), ("then", "then")] {
        let mut spec = export_campaign();
        let ac = &mut spec.acs[2];
        let value = match field {
            "given" => &mut ac.given,
            "when" => &mut ac.when,
            _ => &mut ac.then,
        };
        value.push_str("\n\nand a second paragraph");
        assert_eq!(
            validate(&spec, Some(request), &config, &history),
            [diag(
                Level::Error,
                "AC3",
                &format!("{word}: a blank line ends the field; put more text in extra"),
            )],
            "{field}"
        );
    }
    // A single line break is fine, and survives render and read.
    let mut spec = export_campaign();
    spec.acs[2]
        .then
        .push_str("\nand the same paragraph goes on");
    assert_eq!(validate(&spec, Some(request), &config, &history), []);
    let body = render_spec(&spec, request);
    assert_eq!(read(&body, &config).unwrap().spec, spec);
}
