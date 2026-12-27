//! Unified type system for ConcIR v2.
//!
//! Modeling is type-driven rather than flag-driven (`modeled: bool` is eliminated):
//! bounded finite types enter the Petri net state space by default, while `Opaque`
//! type holes are abstracted away in model checking and materialized as placeholder
//! domain types during Anchor Safe Rust code generation.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// Unified type representation across `req`, `conc`, `spec`, `cs`, and `pn`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Type {
    Unit,
    Bool,
    /// Unbounded integer (SMT / codegen layer; excluded from finite PN state space).
    Int,
    BoundedInt {
        lo: i64,
        hi: i64,
    },
    Enum {
        variants: Vec<String>,
    },
    Struct {
        fields: BTreeMap<String, Type>,
    },
    Array {
        elem: Box<Type>,
        len: usize,
    },
    /// Sequential domain-data type hole (`opaque("description")`).
    Opaque {
        description: String,
    },
    /// Reference to a declared named type (`Record` or `mod::Record`).
    Named(String),
}

impl Type {
    /// True if this type is finite and modeled in the Petri net state space by default.
    pub fn is_modeled_default(&self) -> bool {
        match self {
            Type::Unit | Type::Bool | Type::BoundedInt { .. } | Type::Enum { .. } => true,
            Type::Struct { fields } => fields.values().all(Type::is_modeled_default),
            Type::Array { elem, .. } => elem.is_modeled_default(),
            Type::Int | Type::Opaque { .. } | Type::Named(_) => false,
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Type::Int | Type::BoundedInt { .. })
    }

    pub fn is_bool(&self) -> bool {
        matches!(self, Type::Bool)
    }

    /// Validate structural well-formedness of this type expression.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Type::Unit | Type::Bool | Type::Int | Type::Opaque { .. } => Ok(()),
            Type::Named(name) => {
                if name.trim().is_empty() {
                    Err("named type reference must not be empty".to_string())
                } else {
                    Ok(())
                }
            }
            Type::BoundedInt { lo, hi } => {
                if lo > hi {
                    Err(format!("bounded int range {lo}..={hi} has lo > hi"))
                } else {
                    Ok(())
                }
            }
            Type::Enum { variants } => {
                if variants.is_empty() {
                    return Err("enum type must declare at least one variant".to_string());
                }
                let mut seen = HashSet::new();
                for v in variants {
                    if v.trim().is_empty() {
                        return Err("enum variant name must not be empty".to_string());
                    }
                    if !seen.insert(v.as_str()) {
                        return Err(format!("duplicate enum variant '{v}'"));
                    }
                }
                Ok(())
            }
            Type::Struct { fields } => {
                if fields.is_empty() {
                    return Err("struct type must declare at least one field".to_string());
                }
                for (name, ty) in fields {
                    if name.trim().is_empty() {
                        return Err("struct field name must not be empty".to_string());
                    }
                    ty.validate()?;
                }
                Ok(())
            }
            Type::Array { elem, len } => {
                if *len == 0 {
                    return Err("array length must be greater than zero".to_string());
                }
                elem.validate()
            }
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Unit => write!(f, "()"),
            Type::Bool => write!(f, "Bool"),
            Type::Int => write!(f, "Int"),
            Type::BoundedInt { lo, hi } => write!(f, "{lo}..={hi}"),
            Type::Enum { variants } => write!(f, "enum {{ {} }}", variants.join(", ")),
            Type::Struct { fields } => {
                write!(f, "struct {{ ")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, " }}")
            }
            Type::Array { elem, len } => write!(f, "[{elem}; {len}]"),
            Type::Opaque { description } => write!(f, "opaque({description:?})"),
            Type::Named(name) => f.write_str(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_validation_and_default_modeling() {
        let bounded = Type::BoundedInt { lo: 0, hi: 10 };
        assert!(bounded.validate().is_ok());
        assert!(bounded.is_modeled_default());
        assert_eq!(bounded.to_string(), "0..=10");

        let bad_range = Type::BoundedInt { lo: 5, hi: 2 };
        assert!(bad_range.validate().is_err());

        let opaque = Type::Opaque {
            description: "audit log".into(),
        };
        assert!(opaque.validate().is_ok());
        assert!(!opaque.is_modeled_default());
        assert_eq!(opaque.to_string(), "opaque(\"audit log\")");

        let mut fields = BTreeMap::new();
        fields.insert("ready".into(), Type::Bool);
        fields.insert("payload".into(), opaque);
        let st = Type::Struct { fields };
        assert!(!st.is_modeled_default());

        let dup_enum = Type::Enum {
            variants: vec!["A".into(), "A".into()],
        };
        assert!(dup_enum.validate().is_err());
    }
}
