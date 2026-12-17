//! The JSON Schema printed by `devlore config schema`, generated from the
//! same key definitions as the typed struct and the validator.

use serde_json::{Map, Value, json};

use super::preset_shape;
use super::schema::{Field, Shape};

/// The JSON Schema (draft 2020-12) for a devlore config file.
///
/// Any key may be `null`, which removes it from lower layers. Each key's
/// scope is given as `x-devlore-scope` (`shared` or `personal`); the schema
/// can't express where a key is set, so shared keys at personal layers are
/// caught only by devlore itself. Likewise `name` is accepted in any file,
/// since presets and project files share this schema, but the resolver
/// allows it only in a preset.
pub fn json_schema() -> Value {
    let Shape::Object(fields) = preset_shape() else {
        unreachable!("a config file is an object");
    };
    let mut schema = Map::new();
    schema.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    schema.insert("title".into(), json!("devlore config"));
    schema.insert(
        "description".into(),
        json!("A devlore config file: .devlore/config.yaml, a preset, ~/.config/devlore/config.yaml or .devlore/config.local.yaml."),
    );
    // A file that is just `~` (or empty) sets nothing; the resolver accepts
    // it, so the schema does too.
    schema.insert("type".into(), json!(["object", "null"]));
    schema.insert("additionalProperties".into(), json!(false));
    schema.insert("properties".into(), properties(&fields));
    Value::Object(schema)
}

fn properties(fields: &[Field]) -> Value {
    let mut props = Map::new();
    for field in fields {
        let mut s = shape_schema(&field.shape, true);
        if let Value::Object(obj) = &mut s {
            if !field.doc.is_empty() {
                obj.insert("description".into(), json!(field.doc));
            }
            if let Some(scope) = field.scope {
                obj.insert("x-devlore-scope".into(), json!(scope.as_str()));
            }
        }
        props.insert(field.name.into(), s);
    }
    Value::Object(props)
}

fn typed(ty: &str, nullable: bool) -> Value {
    if nullable {
        json!([ty, "null"])
    } else {
        json!(ty)
    }
}

fn shape_schema(shape: &Shape, nullable: bool) -> Value {
    match shape {
        Shape::Str => json!({ "type": typed("string", nullable) }),
        Shape::Int => json!({ "type": typed("integer", nullable) }),
        Shape::Bool => json!({ "type": typed("boolean", nullable) }),
        Shape::IntConst(n) if nullable => json!({ "anyOf": [{ "const": n }, { "type": "null" }] }),
        Shape::IntConst(n) => json!({ "const": n }),
        Shape::Enum(values) => {
            let mut values: Vec<Value> = values.iter().map(|v| json!(v)).collect();
            if nullable {
                values.push(Value::Null);
            }
            json!({ "enum": values })
        }
        Shape::AnyOf(shapes) => {
            let mut any: Vec<Value> = shapes.iter().map(|s| shape_schema(s, false)).collect();
            if nullable {
                any.push(json!({ "type": "null" }));
            }
            json!({ "anyOf": any })
        }
        Shape::List(inner) => json!({
            "type": typed("array", nullable),
            "items": shape_schema(inner, false),
        }),
        Shape::Map(inner) => json!({
            "type": typed("object", nullable),
            "additionalProperties": shape_schema(inner, true),
        }),
        Shape::Object(fields) => json!({
            "type": typed("object", nullable),
            "additionalProperties": false,
            "properties": properties(fields),
        }),
    }
}
