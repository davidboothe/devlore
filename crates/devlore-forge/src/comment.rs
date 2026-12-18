//! Formatting devlore comments: the marker line, the visible actor header,
//! then the markdown (forge.md, "Events"; ADR 0006).
//!
//! ```text
//! <!-- devlore:v1 {"id":"ev_01J…","kind":"review",…} -->
//! **reviewer · codex** · Review round 1: changes requested
//!
//! Two blocking findings. R1.1 …
//! ```
//!
//! Backends never format comments themselves: they post
//! [`NewComment::render`], so the text is the same on every forge.

use devlore_core::event::{self, Event, Parsed};
use serde_json::Value;

/// The visible line under the marker that names the logical actor. On
/// GitHub one machine account writes for every identity, so this is how a
/// reader tells the reviewer from the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorHeader {
    /// The role or identity, e.g. `reviewer`.
    pub actor: String,
    /// The agent playing it, e.g. `codex`; `None` for a human or for devlore
    /// itself.
    pub agent: Option<String>,
    /// A short summary, e.g. `Review round 1: changes requested`. May be
    /// empty.
    pub summary: String,
}

impl ActorHeader {
    /// A header for `actor` played by `agent`.
    pub fn new(actor: impl Into<String>, agent: Option<&str>, summary: impl Into<String>) -> Self {
        ActorHeader {
            actor: actor.into(),
            agent: agent.map(str::to_string),
            summary: summary.into(),
        }
    }

    /// `**reviewer · codex** · Review round 1: changes requested`.
    pub fn render(&self) -> String {
        let who = match &self.agent {
            Some(agent) => format!("**{} · {}**", self.actor, agent),
            None => format!("**{}**", self.actor),
        };
        if self.summary.is_empty() {
            who
        } else {
            format!("{who} · {}", self.summary)
        }
    }
}

/// A comment to post: an optional event marker, an optional actor header and
/// markdown.
#[derive(Debug, Clone, PartialEq)]
pub struct NewComment {
    /// The event whose marker opens the comment. Its `body` is not used:
    /// the markdown is [`NewComment::body`]. [`NewComment::event`] moves an
    /// event's body there.
    pub marker: Option<Event>,
    pub header: Option<ActorHeader>,
    /// The markdown under the header.
    pub body: String,
}

impl Eq for NewComment {}

impl NewComment {
    /// A comment carrying `event`: its marker, then `header`, then the
    /// event's body as the markdown.
    pub fn event(mut event: Event, header: ActorHeader) -> Self {
        let body = std::mem::take(&mut event.body);
        NewComment {
            marker: Some(event),
            header: Some(header),
            body,
        }
    }

    /// A plain comment with no marker and no header.
    pub fn plain(body: impl Into<String>) -> Self {
        NewComment {
            marker: None,
            header: None,
            body: body.into(),
        }
    }

    /// The event id this comment carries, if any. Writes that carry one are
    /// idempotent ([`crate::idempotent`]).
    pub fn event_id(&self) -> Option<&str> {
        self.marker.as_ref().map(|e| e.id.as_str())
    }

    /// The full comment text to post: marker line, header line, a blank
    /// line, then the body. Missing parts are left out.
    pub fn render(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        if let Some(event) = &self.marker {
            lines.push(event.marker());
        }
        if let Some(header) = &self.header {
            lines.push(header.render());
        }
        let mut text = lines.join("\n");
        if !self.body.is_empty() {
            if !text.is_empty() {
                text.push_str(if self.header.is_some() { "\n\n" } else { "\n" });
            }
            text.push_str(&self.body);
        }
        text
    }
}

/// The event id in a comment's marker line, if it has one. Markers this
/// binary can't fully read (an unknown kind, a newer version) still count
/// when their JSON has a string `id`, so a retry never duplicates them.
pub fn event_id(comment: &str) -> Option<String> {
    match event::parse(comment) {
        Parsed::Event(e) => Some(e.id),
        Parsed::Ignored { raw: Some(raw), .. } => match raw.get("id") {
            Some(Value::String(id)) => Some(id.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// A new event id: `ev_` followed by a ULID.
pub fn new_event_id() -> String {
    format!("ev_{}", ulid::Ulid::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use devlore_core::event::EventKind;
    use serde_json::Map;

    fn review_event() -> Event {
        let mut fields = Map::new();
        fields.insert("round".into(), Value::from(1));
        Event {
            id: "ev_01J0000000000000000000000".into(),
            kind: EventKind::Review,
            fields,
            body: "Two blocking findings.".into(),
        }
    }

    #[test]
    fn header_matches_adr_0006() {
        let h = ActorHeader::new(
            "reviewer",
            Some("codex"),
            "Review round 1: changes requested",
        );
        assert_eq!(
            h.render(),
            "**reviewer · codex** · Review round 1: changes requested"
        );
        assert_eq!(ActorHeader::new("human", None, "").render(), "**human**");
    }

    #[test]
    fn event_comment_is_marker_header_then_body() {
        let c = NewComment::event(
            review_event(),
            ActorHeader::new(
                "reviewer",
                Some("codex"),
                "Review round 1: changes requested",
            ),
        );
        assert_eq!(
            c.render(),
            "<!-- devlore:v1 {\"id\":\"ev_01J0000000000000000000000\",\"kind\":\"review\",\"round\":1} -->\n\
             **reviewer · codex** · Review round 1: changes requested\n\
             \n\
             Two blocking findings."
        );
        assert_eq!(c.event_id(), Some("ev_01J0000000000000000000000"));
        assert_eq!(
            event_id(&c.render()).as_deref(),
            Some("ev_01J0000000000000000000000")
        );
    }

    #[test]
    fn the_rendered_comment_parses_back_to_the_event() {
        let c = NewComment::event(review_event(), ActorHeader::new("reviewer", None, "x"));
        match event::parse(&c.render()) {
            Parsed::Event(e) => {
                assert_eq!(e.kind, EventKind::Review);
                assert_eq!(e.body, "**reviewer** · x\n\nTwo blocking findings.");
            }
            other => panic!("not an event: {other:?}"),
        }
    }

    #[test]
    fn plain_comment_is_just_the_body() {
        assert_eq!(NewComment::plain("hi").render(), "hi");
        assert_eq!(event_id("hi"), None);
    }

    #[test]
    fn unknown_kind_markers_still_have_an_id() {
        let text = "<!-- devlore:v1 {\"id\":\"ev_x\",\"kind\":\"from_the_future\"} -->\nbody";
        assert_eq!(event_id(text).as_deref(), Some("ev_x"));
    }

    #[test]
    fn new_event_ids_are_ulids() {
        let id = new_event_id();
        assert!(id.starts_with("ev_"));
        assert_eq!(id.len(), 3 + 26);
    }
}
