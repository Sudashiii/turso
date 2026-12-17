//! PostgreSQL's json type.

use super::{FormatName, TypeCodec};
use crate::functions::{invalid_json, jsonb_text};
use std::sync::Arc;
use turso_core::ast;
use turso_core::types::{Order, Type};
use turso_core::{Connection, Result, Value};

/// PostgreSQL's json: JSON text, stored exactly as it is written, with its
/// spaces, the order of its fields and fields with the same name. Only the
/// syntax is checked. The json of core keeps the compact form that SQLite's
/// json() gives instead.
#[derive(Debug)]
pub(super) struct Json;

impl Type for Json {
    fn name(&self) -> &str {
        "json"
    }

    fn params(&self) -> Vec<ast::TypeParam> {
        vec![ast::TypeParam {
            name: "value".to_string(),
            ty: Some("text".to_string()),
        }]
    }

    fn base(&self) -> &str {
        "text"
    }

    fn distinct_storage(&self) -> bool {
        true
    }

    fn order(&self) -> Order {
        Order::Unordered
    }
}

impl TypeCodec for Json {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        json_input(text)
    }

    fn format_name(&self) -> FormatName {
        FormatName::Plain("json")
    }
}

/// The json value that `text` is, as PostgreSQL's json_in reads it: the text
/// itself, when it is JSON.
fn json_input(text: &str) -> Result<Value> {
    check_json_syntax(text)?;
    Ok(Value::build_text(text.to_string()))
}

/// Fails with 22P02 when `text` is not JSON. As in PostgreSQL, the escapes of
/// strings are not checked further: `"\ud800"` and `"\u0000"` are json.
fn check_json_syntax(text: &str) -> Result<()> {
    serde_json::from_str::<serde::de::IgnoredAny>(text)
        .map(|_| ())
        .map_err(|_| invalid_json())
}

/// PostgreSQL's jsonb: a JSON value stored in the form jsonb_out writes it,
/// as text such as `{"a": 1, "b": [1, 2]}`. An object keeps one field of each
/// name, the last one, and its fields are ordered by the length of their
/// names and then by their bytes. A number is written as numeric writes it,
/// with the decimal places of its text, so `1` and `1.0` are stored apart.
///
// FIXME(pg-jsonb-order): PostgreSQL compares jsonb values by the jsonb order
// of its btree operator class (compareJsonbContainers): `1` equals `1.0`, and
// `[10]` sorts after `[9]`. The engine compares the stored text, so `=`,
// UNIQUE and DISTINCT tell `1` and `1.0` apart, and ORDER BY a jsonb column
// fails because the type has no `<`. An order of the type, as core's
// TypeOrdering gives numeric and arrays one, replaces this.
///
/// Older versions stored a jsonb value in the binary form of SQLite's
/// jsonb(), as the jsonb of core does. The frontend does not convert that
/// form: writing such a value fails with 0A000, and reading a stored one gives
/// its bytes. That is a choice. jsonb columns are custom types, which are an
/// experimental feature, so a file that has them need not open in a newer
/// version.
#[derive(Debug)]
pub(super) struct Jsonb;

impl Type for Jsonb {
    fn name(&self) -> &str {
        "jsonb"
    }

    fn params(&self) -> Vec<ast::TypeParam> {
        vec![ast::TypeParam {
            name: "value".to_string(),
            ty: Some("text".to_string()),
        }]
    }

    fn base(&self) -> &str {
        "text"
    }

    fn distinct_storage(&self) -> bool {
        true
    }

    fn casts_to_numbers_and_booleans(&self) -> bool {
        true
    }

    fn order(&self) -> Order {
        Order::Unordered
    }
}

impl TypeCodec for Jsonb {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        jsonb_input(text)
    }

    fn format_name(&self) -> FormatName {
        FormatName::Plain("jsonb")
    }
}

/// The jsonb value that `text` is, as PostgreSQL's jsonb_in reads it.
fn jsonb_input(text: &str) -> Result<Value> {
    Ok(Value::build_text(jsonb_text(text)?))
}
