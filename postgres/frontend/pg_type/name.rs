//! PostgreSQL's name type.

use super::{FormatName, TypeCodec};
use std::sync::Arc;
use turso_core::ast;
use turso_core::types::{Order, Subscript, Type};
use turso_core::{Connection, Result, Value};
use turso_pg_parser::translator::clip_to_identifier_length;

/// The highest subscript of a name: its longest length in bytes.
const MAX_NAME_SUBSCRIPT: i64 = 63;

/// PostgreSQL's name: the type of the names of the objects in the catalogs.
/// It holds at most 63 bytes of text, and a longer text is cut.
#[derive(Debug)]
pub(super) struct Name;

impl Type for Name {
    fn name(&self) -> &str {
        "name"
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

    fn subscript(&self) -> Option<Subscript> {
        Some(name_subscript)
    }

    fn accepts_collate(&self) -> bool {
        true
    }

    fn order(&self) -> Order {
        Order::Stored
    }
}

/// The name that `text` is, as `namein` reads it: the text cut before the
/// first character that does not end within 63 bytes.
pub(crate) fn name_input(text: &str) -> Result<Value> {
    Ok(Value::build_text(
        clip_to_identifier_length(text).to_string(),
    ))
}

/// The byte of `name` at `subscript`, as PostgreSQL's raw array subscripts
/// of a name give it: from 0 to 63, empty past the end of the name. A byte
/// that is not ASCII is not text, so it gives NULL.
fn name_subscript(name: &str, subscript: i64) -> Option<String> {
    if !(0..=MAX_NAME_SUBSCRIPT).contains(&subscript) {
        return None;
    }
    match name.as_bytes().get(subscript as usize) {
        None => Some(String::new()),
        Some(byte) if byte.is_ascii() => Some(char::from(*byte).to_string()),
        Some(_) => None,
    }
}

impl TypeCodec for Name {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        name_input(text)
    }

    fn format_name(&self) -> FormatName {
        FormatName::Plain("name")
    }
}
