//! PostgreSQL's text.

use super::{type_param, FormatName, TypeCodec};
use std::sync::Arc;
use turso_core::ast;
use turso_core::types::{Order, Type};
use turso_core::{Connection, Result, Value};

/// Text of any length.
#[derive(Debug, Clone, Copy)]
pub struct Text;

impl TypeCodec for Text {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        Ok(Value::build_text(text.to_string()))
    }

    fn format_name(&self) -> FormatName {
        FormatName::Plain("text")
    }
}

impl Type for Text {
    fn name(&self) -> &str {
        "text"
    }

    fn params(&self) -> Vec<ast::TypeParam> {
        vec![type_param("value", "text")]
    }

    fn base(&self) -> &str {
        "text"
    }

    fn accepts_collate(&self) -> bool {
        true
    }

    fn order(&self) -> Order {
        Order::Stored
    }
}
