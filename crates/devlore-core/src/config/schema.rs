//! The machinery that turns one declaration of the config's keys into the
//! typed Rust struct, the validator's view of the keys ([`Shape`]) and the
//! JSON Schema.
//!
//! The keys themselves are declared once, in [`super::model`], with the
//! [`config_object!`], [`config_enum!`] and [`config_union!`] macros. Each
//! macro emits the Rust type *and* its [`Describe`] impl from the same tokens,
//! so the struct, the strict validator and `devlore config schema` can't
//! disagree.

use std::collections::BTreeMap;

/// Who may set a key (ADR 0019).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Team policy: only built-in defaults, presets and the project file.
    Shared,
    /// Any layer.
    Personal,
}

impl Scope {
    /// The name used in the JSON Schema's `x-devlore-scope`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Personal => "personal",
        }
    }
}

/// The shape of a value, as the validator and the JSON Schema see it.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// A string.
    Str,
    /// An integer.
    Int,
    /// Exactly this integer.
    IntConst(i64),
    /// A boolean.
    Bool,
    /// One of these strings.
    Enum(&'static [&'static str]),
    /// Any one of these shapes.
    AnyOf(Vec<Shape>),
    /// A list whose items all have this shape. Lists replace whole.
    List(Box<Shape>),
    /// A map with free keys (a keyed collection) whose values have this shape.
    Map(Box<Shape>),
    /// A map with these known keys and no others.
    Object(Vec<Field>),
}

impl Shape {
    /// The known key `name`, when this is an object.
    pub fn field(&self, name: &str) -> Option<&Field> {
        match self {
            Self::Object(fields) => fields.iter().find(|f| f.name == name),
            _ => None,
        }
    }

    /// How an error message describes a value of this shape.
    pub fn describe(&self) -> String {
        match self {
            Self::Str => "a string".into(),
            Self::Int => "an integer".into(),
            Self::IntConst(n) => format!("`{n}`"),
            Self::Bool => "a boolean".into(),
            Self::Enum(values) => {
                let quoted: Vec<String> = values.iter().map(|v| format!("`{v}`")).collect();
                if quoted.len() == 1 {
                    quoted[0].clone()
                } else {
                    format!("one of {}", quoted.join(", "))
                }
            }
            Self::AnyOf(shapes) => shapes
                .iter()
                .map(Shape::describe)
                .collect::<Vec<_>>()
                .join(" or "),
            Self::List(_) => "a list".into(),
            Self::Map(_) | Self::Object(_) => "a map".into(),
        }
    }
}

/// A known key of an object.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The key as written in YAML.
    pub name: &'static str,
    /// The doc comment, for the JSON Schema's `description`.
    pub doc: String,
    /// `None` inherits the scope of the enclosing key.
    pub scope: Option<Scope>,
    /// What its value looks like.
    pub shape: Shape,
}

/// A type that knows its own [`Shape`].
pub trait Describe {
    /// The shape of a value of this type.
    fn shape() -> Shape;
}

impl Describe for String {
    fn shape() -> Shape {
        Shape::Str
    }
}

impl Describe for i64 {
    fn shape() -> Shape {
        Shape::Int
    }
}

impl Describe for bool {
    fn shape() -> Shape {
        Shape::Bool
    }
}

impl<T: Describe> Describe for Vec<T> {
    fn shape() -> Shape {
        Shape::List(Box::new(T::shape()))
    }
}

impl<T: Describe> Describe for BTreeMap<String, T> {
    fn shape() -> Shape {
        Shape::Map(Box::new(T::shape()))
    }
}

/// Joins the lines of a doc comment into one description.
pub fn doc_text(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[doc(hidden)]
#[macro_export]
macro_rules! __config_scope {
    () => {
        None
    };
    (shared) => {
        Some($crate::config::schema::Scope::Shared)
    };
    (personal) => {
        Some($crate::config::schema::Scope::Personal)
    };
}

/// Declares a config object: a struct whose fields are all optional (any
/// layer may leave them out), and its [`Describe`] impl.
///
/// A field may be prefixed with `[shared]` or `[personal]`; without one it
/// inherits the scope of the key that contains it.
#[macro_export]
macro_rules! config_object {
    (
        $(#[doc = $sdoc:literal])*
        pub struct $name:ident {
            $(
                $(#[doc = $doc:literal])*
                $([$scope:ident])?
                $field:ident : $ty:ty
            ),* $(,)?
        }
    ) => {
        $(#[doc = $sdoc])*
        #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            $(
                $(#[doc = $doc])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }

        impl $crate::config::schema::Describe for $name {
            fn shape() -> $crate::config::schema::Shape {
                $crate::config::schema::Shape::Object(vec![$(
                    $crate::config::schema::Field {
                        name: stringify!($field),
                        doc: $crate::config::schema::doc_text(&[$($doc),*]),
                        scope: $crate::__config_scope!($($scope)?),
                        shape: <$ty as $crate::config::schema::Describe>::shape(),
                    }
                ),*])
            }
        }
    };
}

/// Declares a config enum: a closed set of strings.
#[macro_export]
macro_rules! config_enum {
    (
        $(#[doc = $sdoc:literal])*
        pub enum $name:ident {
            $(
                $(#[doc = $doc:literal])*
                $variant:ident = $value:literal
            ),* $(,)?
        }
    ) => {
        $(#[doc = $sdoc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $(
                $(#[doc = $doc])*
                #[serde(rename = $value)]
                $variant,
            )*
        }

        impl $name {
            /// The value as written in YAML.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $value,)*
                }
            }
        }

        impl $crate::config::schema::Describe for $name {
            fn shape() -> $crate::config::schema::Shape {
                $crate::config::schema::Shape::Enum(&[$($value),*])
            }
        }
    };
}

/// Declares a value that may take any of several shapes, tried in order.
#[macro_export]
macro_rules! config_union {
    (
        $(#[doc = $sdoc:literal])*
        pub enum $name:ident {
            $(
                $(#[doc = $doc:literal])*
                $variant:ident($ty:ty)
            ),* $(,)?
        }
    ) => {
        $(#[doc = $sdoc])*
        #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(untagged)]
        pub enum $name {
            $(
                $(#[doc = $doc])*
                $variant($ty),
            )*
        }

        impl $crate::config::schema::Describe for $name {
            fn shape() -> $crate::config::schema::Shape {
                $crate::config::schema::Shape::AnyOf(vec![
                    $(<$ty as $crate::config::schema::Describe>::shape()),*
                ])
            }
        }
    };
}
