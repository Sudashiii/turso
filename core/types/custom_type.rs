//! Types other than the storage types of SQLite (INTEGER, REAL, TEXT, BLOB).
//!
//! [`Type`] describes a built-in type. The schema builds a
//! [`TypeDef`](crate::schema::TypeDef) from it or from a SQL declaration.

use crate::ast;
use crate::schema::{OperatorSignature, RangeOffsets};
use crate::type_ordering::TypeOrdering;
use crate::{Result, Value};
use std::fmt::Debug;
use std::sync::Arc;

/// A Rust function that converts `value`, which is never NULL. `params` are
/// the values written after the type name, such as 10 and 2 in
/// `numeric(10, 2)`, with NULL for one that is left out. Only a COERCE gets
/// them. An ENCODE gets none.
pub type ConversionFn = fn(value: &Value, params: &[Value]) -> Result<Value>;

/// A Rust function that writes `value`, a value of a type as it is read, as
/// the text of that type.
pub type TextOutputFn = fn(value: &Value) -> Result<String>;

type TextOutputClosure = dyn Fn(&Value) -> Result<String> + Send + Sync;

/// How a type writes a value as text: its OUTPUT. It can hold data, such as
/// the labels of an enum type.
#[derive(Clone)]
pub struct TextOutput(Arc<TextOutputClosure>);

impl TextOutput {
    /// An OUTPUT that a Rust function gives.
    pub fn from_fn(output: TextOutputFn) -> Self {
        Self(Arc::new(output))
    }

    /// An OUTPUT that a closure gives.
    pub fn new(output: impl Fn(&Value) -> Result<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(output))
    }

    /// The text of `value`, which is not NULL.
    pub fn write(&self, value: &Value) -> Result<String> {
        (self.0)(value)
    }
}

impl Debug for TextOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TextOutput")
    }
}

impl PartialEq for TextOutput {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TextOutput {}

/// A Rust function that gives the element of `text` at `subscript`, or None
/// when the type has no element there.
pub type Subscript = fn(text: &str, subscript: i64) -> Option<String>;

/// How a type converts a value when it stores the value or reads it back.
#[derive(Debug, Clone)]
pub enum Conversion {
    /// The value stays as it is. `ENCODE value` says this in CREATE TYPE.
    Unchanged,
    /// A Rust function converts the value. NULL is not converted.
    Function(ConversionFn),
    /// A SQL expression gives the converted value. It reads the value as
    /// `value`. The translator compiles it into each statement that uses the
    /// type.
    Expr(Box<ast::Expr>),
}

impl Conversion {
    /// Whether the converted value is always the value itself.
    pub fn keeps_value(&self) -> bool {
        match self {
            Conversion::Unchanged => true,
            Conversion::Function(_) => false,
            Conversion::Expr(expr) => {
                matches!(&**expr, ast::Expr::Id(name) if name.as_str().eq_ignore_ascii_case("value"))
            }
        }
    }

    /// The SQL expression, when the conversion is written in SQL.
    pub fn expr(&self) -> Option<&ast::Expr> {
        match self {
            Conversion::Expr(expr) => Some(expr),
            Conversion::Unchanged | Conversion::Function(_) => None,
        }
    }
}

/// The conversion as the type listing of `PRAGMA list_types` shows it: the
/// SQL expression, or `built-in` for a Rust function, which has no SQL text.
impl std::fmt::Display for Conversion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Conversion::Unchanged => f.write_str("value"),
            Conversion::Function(_) => f.write_str("built-in"),
            Conversion::Expr(expr) => write!(f, "{expr}"),
        }
    }
}

/// The order of the values of a type.
#[derive(Debug, Clone)]
pub enum Order {
    /// The stored forms sort in the order of the values.
    Stored,
    /// The type compares its values with an order of its own.
    Own(TypeOrdering),
    /// The values have no order. ORDER BY and CREATE INDEX refuse the type.
    Unordered,
}

/// What a type takes, stores and reads back.
///
/// A column of the type stores a value in three steps. ENCODE turns the value
/// that was written into the form the type stores. The stored form is then
/// converted to the BASE as a STRICT column of the BASE converts it. COERCE
/// checks or adjusts the stored form with the parameters of the column, such
/// as the 10 and 2 of `numeric(10, 2)`.
///
/// The schema reads a `Type` once, when the type is registered.
pub trait Type: Debug + Send + Sync {
    /// The name of the type, in lowercase.
    fn name(&self) -> &str;

    /// Other names of the type, such as `bool` for `boolean`.
    fn aliases(&self) -> &[&str] {
        &[]
    }

    /// The parameters of the type, in the order CREATE TYPE writes them:
    /// `value` with the type of the values the type takes, then the
    /// parameters a column gives after the type name.
    fn params(&self) -> Vec<ast::TypeParam>;

    /// The SQLite type that holds the stored form: integer, real, text or
    /// blob.
    fn base(&self) -> &str;

    /// OUTPUT: writes a value of the type as text, as the output function of a
    /// PostgreSQL type does (`typoutput` in pg_type). A dialect calls it where
    /// its rules write a value as the type, such as an element of an array.
    ///
    /// FIXME(pg-catalog): Only a type written in Rust has an OUTPUT. PostgreSQL's CREATE TYPE names the output function of a new type (`CREATE TYPE name (INPUT = function, OUTPUT = function, ...)`). When the PostgreSQL frontend supports that statement, the function it names is the OUTPUT of the type it creates, as for INPUT. Do not add another way to write the text of a type.
    fn output(&self) -> Option<TextOutput> {
        None
    }

    /// The subscripts of the type, as `typsubscript` in pg_type names them:
    /// gives the element of a value that `value[subscript]` reaches. A value
    /// of a type without one gives NULL for a subscript, as a value that is
    /// not an array does.
    fn subscript(&self) -> Option<Subscript> {
        None
    }

    /// Whether the stored representation has a different meaning from
    /// the base type, even when no conversion runs on a typed value.
    fn distinct_storage(&self) -> bool {
        false
    }

    /// ENCODE: turns a value that is written into the stored form.
    fn encode(&self) -> Option<Conversion> {
        None
    }

    /// COERCE: checks or adjusts the stored form with the parameters of the
    /// column.
    fn coerce(&self) -> Option<Conversion> {
        None
    }

    /// Turns a value that a CAST to the type takes into a value that a
    /// column of the type takes. The CAST then stores the result as a column
    /// does, with ENCODE and COERCE. Without one, a CAST takes the values
    /// that a column takes.
    fn cast(&self) -> Option<Conversion> {
        None
    }

    /// Whether a comparison and the other conditions (`NOT`, `AND`, `OR`,
    /// `IN`, `BETWEEN`, `IS NULL`, `LIKE`, `EXISTS`) give a value of this
    /// type. Their value is the integer 1 or 0 or NULL, so the type must
    /// store and read these as they are. Without such a type in the schema a
    /// condition is an integer, as in SQLite. A schema has at most one.
    fn is_type_of_conditions(&self) -> bool {
        false
    }

    /// Whether the type is a pseudo-type: the type of an expression, never
    /// the type of a column.
    fn is_pseudo(&self) -> bool {
        false
    }

    /// Whether values of the type take a COLLATE.
    fn accepts_collate(&self) -> bool {
        false
    }

    /// The offsets a RANGE frame over values of the type may have.
    fn range_offsets(&self) -> RangeOffsets {
        RangeOffsets::None
    }

    /// FIXME(pg-catalog): This hand-codes the pg_cast entries from jsonb to boolean, smallint, integer, bigint, real, double precision and numeric. A lookup in a pg_cast table replaces this.
    /// Whether values of the type may be cast to number and boolean types, as
    /// PostgreSQL casts jsonb to the integer types, real, double precision,
    /// numeric and boolean.
    fn casts_to_numbers_and_booleans(&self) -> bool {
        false
    }

    /// Whether a column or a CAST may name the type without its parameters,
    /// as PostgreSQL's `numeric`, which then has no limits. When it may not,
    /// the bare name is SQLite's own type, as in `CAST(x AS NUMERIC)`.
    fn params_optional(&self) -> bool {
        false
    }

    /// The type of the elements, when values of the type are arrays.
    fn array_element(&self) -> Option<&str> {
        None
    }

    /// The order of the values of the type, for ORDER BY, indexes and
    /// comparisons. Every type declares it.
    fn order(&self) -> Order;

    /// How operators such as `+` and `-x` run on values of the type.
    fn operator_signatures(&self) -> Vec<OperatorSignature> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_output_can_hold_data() {
        let prefix = "n=".to_string();
        let output = TextOutput::new(move |value| Ok(std::format!("{prefix}{value}")));
        assert_eq!(output.write(&Value::from_i64(3)).unwrap(), "n=3");
        assert_eq!(output.clone(), output);
    }
}
