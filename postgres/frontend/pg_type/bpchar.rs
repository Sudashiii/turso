//! PostgreSQL's bpchar, the type of `char(n)`.

use super::{type_param, FormatName, TypeCodec};
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use turso_core::ast;
use turso_core::type_ordering::{OrderingDef, TypeOrdering};
use turso_core::types::{Order, Type};
use turso_core::{Connection, Result, Value, ValueRef};

/// Text that is padded with spaces to `maxlen` characters. A column declared
/// `bpchar`, without a length, has no limit and no padding.
#[derive(Debug, Clone, Copy)]
pub struct BpChar;

impl TypeCodec for BpChar {
    fn input(&self, _: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        Ok(Value::build_text(text.to_string()))
    }

    fn format_name(&self) -> FormatName {
        FormatName::BpChar
    }

    fn type_modifier(&self, modifiers: &[i64]) -> Result<Option<i64>, super::InvalidModifier> {
        super::string_length_modifier("char", modifiers)
    }
}

impl Type for BpChar {
    fn name(&self) -> &str {
        "bpchar"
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

    fn order(&self) -> Order {
        Order::Own(TypeOrdering::new(&BPCHAR_ORDER))
    }

    fn accepts_collate(&self) -> bool {
        true
    }
}

/// Two texts of a bpchar are equal when only spaces at the end tell them
/// apart, as `bpchareq` and `bpcharcmp` compare them.
static BPCHAR_ORDER: OrderingDef = OrderingDef {
    name: "bpchar",
    compare: bpchar_compare,
    compare_operands: None,
    reads_text_operands: false,
    hash: bpchar_hash,
};

fn bpchar_compare(left: ValueRef, right: ValueRef) -> Ordering {
    match (left, right) {
        (ValueRef::Text(left), ValueRef::Text(right)) => left
            .as_str()
            .trim_end_matches(' ')
            .cmp(right.as_str().trim_end_matches(' ')),
        _ => left.cmp(&right),
    }
}

fn bpchar_hash(value: ValueRef, mut state: &mut dyn Hasher) {
    match value {
        ValueRef::Text(text) => text.as_str().trim_end_matches(' ').hash(&mut state),
        _ => 0u8.hash(&mut state),
    }
}
