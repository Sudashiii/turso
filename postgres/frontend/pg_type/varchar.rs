//! PostgreSQL's varchar.

use super::{type_param, FormatName, TypeCodec};
use std::sync::Arc;
use turso_core::ast;
use turso_core::types::{Order, Type};
use turso_core::{Connection, Result, Value};

/// Text of at most `maxlen` characters. A column declared `varchar`, without
/// a length, has no limit.
#[derive(Debug, Clone, Copy)]
pub struct Varchar;

impl TypeCodec for Varchar {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        Ok(Value::build_text(text.to_string()))
    }

    fn format_name(&self) -> FormatName {
        FormatName::Length("character varying")
    }

    fn type_modifier(&self, modifiers: &[i64]) -> Result<Option<i64>, super::InvalidModifier> {
        super::string_length_modifier("varchar", modifiers)
    }
}

impl Type for Varchar {
    fn name(&self) -> &str {
        "varchar"
    }

    fn params(&self) -> Vec<ast::TypeParam> {
        vec![type_param("value", "text"), type_param("maxlen", "integer")]
    }

    fn base(&self) -> &str {
        "text"
    }

    fn params_optional(&self) -> bool {
        true
    }

    fn accepts_collate(&self) -> bool {
        true
    }

    fn order(&self) -> Order {
        Order::Stored
    }
}
