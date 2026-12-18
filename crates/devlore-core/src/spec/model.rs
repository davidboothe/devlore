//! The structured spec an agent hands devlore (spec.md, "Writing a spec";
//! ADR 0012), and the JSON skeleton `devlore spec template <type>` prints.

use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

use crate::config::Config;
use crate::config::model::{SectionKind, SpecType};

/// A spec as structured input: the header fields, the prose sections by id,
/// and the acceptance criteria.
///
/// Sections are a map, so the JSON's key order never matters: rendering
/// always follows the type's order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// The spec type, a key of `spec.types`.
    #[serde(rename = "type")]
    pub spec_type: String,
    /// The change has a visual surface, so Visuals are required.
    #[serde(default)]
    pub ui: bool,
    /// The parent spec's issue number, for a child spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// A per-issue merge setting (forge.md, "Merge policy").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<String>,
    /// Prose sections by section id. The acceptance criteria section's id
    /// may appear here too, for prose shown above the criteria.
    #[serde(default)]
    pub sections: BTreeMap<String, String>,
    /// The acceptance criteria.
    #[serde(default)]
    pub acs: Vec<Ac>,
}

/// One acceptance criterion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ac {
    /// `n` in `ACn`. Missing only in a malformed spec, which validation reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// The `###` group heading it sits under; empty for none.
    #[serde(default)]
    pub group: String,
    /// The test level, one of `spec.ac.levels`.
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub given: String,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub then: String,
    /// Tables and examples rendered under the GIVEN / WHEN / THEN bullets.
    #[serde(default)]
    pub extra: String,
}

impl Ac {
    /// `AC3`, or `AC?` when the id is missing.
    pub fn label(&self) -> String {
        match self.id {
            Some(id) => format!("AC{id}"),
            None => "AC?".to_string(),
        }
    }
}

/// Why a spec type couldn't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeError {
    /// `spec.types` has no such type. `known` lists the defined types.
    Unknown { name: String, known: Vec<String> },
}

impl std::fmt::Display for TypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeError::Unknown { name, known } if known.is_empty() => {
                write!(f, "type `{name}` is not defined: spec.types is empty")
            }
            TypeError::Unknown { name, known } => {
                write!(f, "type `{name}` is not one of: {}", known.join(", "))
            }
        }
    }
}

impl std::error::Error for TypeError {}

/// Looks up a spec type in the resolved config.
pub fn spec_type<'a>(config: &'a Config, name: &str) -> Result<&'a SpecType, TypeError> {
    let types = config.spec.as_ref().and_then(|s| s.types.as_ref());
    types
        .and_then(|t| t.get(name))
        .ok_or_else(|| TypeError::Unknown {
            name: name.to_string(),
            known: types
                .map(|t| t.keys().cloned().collect())
                .unwrap_or_default(),
        })
}

/// The AC levels from `spec.ac.levels`, in order.
pub fn ac_levels(config: &Config) -> Vec<String> {
    config
        .spec
        .as_ref()
        .and_then(|s| s.ac.as_ref())
        .and_then(|a| a.levels.clone())
        .unwrap_or_default()
}

/// The id of the type's acceptance criteria section, if it has one.
pub fn acs_section_id(ty: &SpecType) -> Option<&str> {
    ty.sections.iter().flatten().find_map(|s| {
        (s.kind == Some(SectionKind::AcceptanceCriteria)).then(|| s.id.as_deref().unwrap_or(""))
    })
}

/// The JSON skeleton for a type, as `devlore spec template <type>` prints
/// it: `type`, `ui`, every prose section in the type's order (empty), and
/// one empty AC whose `level` lists the allowed levels joined with `|`.
/// Pretty-printed with two-space indents, ending in a newline.
pub fn template(config: &Config, type_name: &str) -> Result<String, TypeError> {
    let ty = spec_type(config, type_name)?;
    let acs_id = acs_section_id(ty);
    let sections: Vec<String> = ty
        .sections
        .iter()
        .flatten()
        .filter_map(|s| s.id.clone())
        .filter(|id| Some(id.as_str()) != acs_id)
        .collect();
    let acs = match acs_id {
        Some(_) => vec![Ac {
            id: Some(1),
            level: ac_levels(config).join("|"),
            ..Ac::default()
        }],
        None => Vec::new(),
    };
    let skeleton = Skeleton {
        spec_type: type_name,
        ui: false,
        sections: OrderedSections(sections),
        acs,
    };
    let mut text = serde_json::to_string_pretty(&skeleton).expect("a skeleton always serializes");
    text.push('\n');
    Ok(text)
}

/// The skeleton's shape: like [`Spec`], with sections kept in type order.
#[derive(Serialize)]
struct Skeleton<'a> {
    #[serde(rename = "type")]
    spec_type: &'a str,
    ui: bool,
    sections: OrderedSections,
    acs: Vec<Ac>,
}

/// Section ids serialized as a map of empty strings, in the order given.
struct OrderedSections(Vec<String>);

impl Serialize for OrderedSections {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for id in &self.0 {
            map.serialize_entry(id, "")?;
        }
        map.end()
    }
}
