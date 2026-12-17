//! Enum types: a label for each integer a column stores, sorted in the order
//! the labels are given.

use crate::ast;
use crate::{LimboError, Result};

/// A label of an enum type and the integer a column stores for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    pub id: i64,
    pub label: String,
}

/// The ids of `labels`: a label without an id gets the one after the id
/// before it, and the first gets 1. No two labels have the same label or the
/// same id.
pub fn resolve_enum_values(labels: &[ast::EnumLabel]) -> Result<Vec<EnumValue>> {
    let mut values: Vec<EnumValue> = Vec::with_capacity(labels.len());
    for label in labels {
        let id = match (label.id, values.last()) {
            (Some(id), _) => id,
            (None, None) => 1,
            (None, Some(previous)) => previous.id.checked_add(1).ok_or_else(|| {
                LimboError::ParseError(format!("no id is left for enum label '{}'", label.label))
            })?,
        };
        if values.iter().any(|value| value.label == label.label) {
            return Err(LimboError::ParseError(format!(
                "duplicate enum label '{}'",
                label.label
            )));
        }
        if values.iter().any(|value| value.id == id) {
            return Err(LimboError::ParseError(format!(
                "duplicate enum label id {id}"
            )));
        }
        values.push(EnumValue {
            id,
            label: label.label.clone(),
        });
    }
    Ok(values)
}

/// Where the id of a label that `ADD VALUE` adds comes from.
pub enum NewLabelId {
    /// The id after every id the type has now and the largest id it has had
    /// in this database, rolled back or not, so an id never means two labels.
    AfterLargest(Option<i64>),
    /// The catalog gives it while the statement runs.
    Provided,
}

/// The labels of an enum type after `ALTER TYPE`, and which of them has an id
/// that the catalog gives.
pub struct AlteredEnum {
    pub values: Vec<EnumValue>,
    pub provided_at: Option<usize>,
}

/// The labels of an enum type after `ALTER TYPE` applies `body`, or None when
/// it changes nothing (`ADD VALUE IF NOT EXISTS` of a label the type has).
/// The id of a label that is added is 0 when the catalog gives it.
pub fn alter_enum_values(
    values: &[EnumValue],
    new_id: NewLabelId,
    body: &ast::AlterTypeBody,
) -> Result<Option<AlteredEnum>> {
    let position_of = |label: &str| {
        values
            .iter()
            .position(|value| value.label == label)
            .ok_or_else(|| {
                LimboError::ParseError(format!("\"{label}\" is not an existing enum label"))
            })
    };
    let mut altered = values.to_vec();
    let mut provided_at = None;
    match body {
        ast::AlterTypeBody::AddValue {
            label,
            if_not_exists,
            position,
        } => {
            if values.iter().any(|value| &value.label == label) {
                if *if_not_exists {
                    return Ok(None);
                }
                return Err(already_exists(label));
            }
            let at = match position {
                None => values.len(),
                Some(ast::EnumPosition::Before(other)) => position_of(other)?,
                Some(ast::EnumPosition::After(other)) => position_of(other)? + 1,
            };
            let id = match new_id {
                NewLabelId::Provided => 0,
                NewLabelId::AfterLargest(largest_seen) => {
                    match values
                        .iter()
                        .map(|value| value.id)
                        .chain(largest_seen)
                        .max()
                    {
                        None => 1,
                        Some(largest) => largest.checked_add(1).ok_or_else(|| {
                            LimboError::ParseError(format!(
                                "no id is left for enum label '{label}'"
                            ))
                        })?,
                    }
                }
            };
            provided_at = matches!(new_id, NewLabelId::Provided).then_some(at);
            altered.insert(
                at,
                EnumValue {
                    id,
                    label: label.clone(),
                },
            );
        }
        ast::AlterTypeBody::RenameValue { from, to } => {
            let at = position_of(from)?;
            if values.iter().any(|value| &value.label == to) {
                return Err(already_exists(to));
            }
            altered[at].label.clone_from(to);
        }
    }
    Ok(Some(AlteredEnum {
        values: altered,
        provided_at,
    }))
}

fn already_exists(label: &str) -> LimboError {
    LimboError::ParseError(format!("enum label \"{label}\" already exists"))
}

/// An identity for an enum type whose stored statement has none: the same
/// for the same name and labels.
pub fn enum_identity_of(name: &str, values: &[EnumValue]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rapidhash::fast::RapidHasher::default();
    name.hash(&mut hasher);
    for value in values {
        value.id.hash(&mut hasher);
        value.label.hash(&mut hasher);
    }
    hasher.finish()
}
