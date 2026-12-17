use super::operator_function::native_function;
use crate::error::sqlstate_error;
use std::sync::Arc;
use turso_core::native_ext::FunctionArity;
use turso_core::types::{EnumValue, TextOutput};
use turso_core::{ExternalFunc, LimboError, Numeric, Result, Value};
use turso_pg_catalog::{PgProc, PgType};
use turso_pg_parser::sqlstate::SQLSTATE_INVALID_TEXT_REPRESENTATION;

pub(crate) fn procedures(row: &PgType<&str>) -> Option<&'static PgProc> {
    let input = PgProc::by_oid(row.typinput)?;
    let output = PgProc::by_oid(row.typoutput)?;
    match (input.prosrc, output.prosrc) {
        ("enum_in", "enum_out") => Some(input),
        _ => None,
    }
}

/// Bind the type argument of enum_in at plan time. A statement must use
/// the same labels for input, ordering and output after ALTER TYPE.
pub(crate) fn bind(row: &PgType<&str>, values: Arc<[EnumValue]>) -> (ExternalFunc, TextOutput) {
    let proc = procedures(row).expect("the catalog checked the enum procedures");
    let output = enum_output(Arc::clone(&values));
    let name = row.typname.to_owned();
    let input = native_function(
        proc.proname.to_owned(),
        FunctionArity::Exact(1),
        proc.provolatile == 'i',
        Arc::new(move |args| enum_input(&name, &values, args[0].get_value())),
    );
    (input, output)
}

pub(crate) fn enum_input(name: &str, values: &[EnumValue], value: &Value) -> Result<Value> {
    match value {
        Value::Null => return Ok(Value::Null),
        Value::Text(text) => {
            if let Some(label) = values.iter().find(|v| v.label == text.as_str()) {
                return Ok(Value::from_i64(label.id));
            }
        }
        // An assignment can copy a value already stored in another column.
        Value::Numeric(Numeric::Integer(id)) if values.iter().any(|v| v.id == *id) => {
            return Ok(value.clone());
        }
        _ => {}
    }
    Err(sqlstate_error(
        SQLSTATE_INVALID_TEXT_REPRESENTATION,
        format!(
            "invalid input value for enum {}: \"{value}\"",
            turso_pg_parser::quote_identifier(name)
        ),
        None,
    ))
}

/// The OUTPUT of an enum type: the label of an id.
fn enum_output(values: Arc<[EnumValue]>) -> TextOutput {
    TextOutput::new(move |value| {
        let label = match value {
            Value::Numeric(Numeric::Integer(id)) => values
                .iter()
                .find(|candidate| candidate.id == *id)
                .map(|candidate| candidate.label.clone()),
            _ => None,
        };
        label.ok_or_else(|| {
            LimboError::InternalError(format!("the value {value} is not the id of an enum label"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_enum_output_writes_the_label_of_an_id() {
        let output = enum_output(
            std::vec![
                EnumValue {
                    id: 30,
                    label: "sad".to_string(),
                },
                EnumValue {
                    id: 10,
                    label: "ok".to_string(),
                },
            ]
            .into(),
        );
        assert_eq!(output.write(&Value::from_i64(10)).unwrap(), "ok");
        assert_eq!(output.write(&Value::from_i64(30)).unwrap(), "sad");
        assert!(output.write(&Value::from_i64(20)).is_err());
        assert!(output.write(&Value::build_text("ok")).is_err());
    }
}
