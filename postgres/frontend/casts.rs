//! Which casts PostgreSQL has between its types, and how they convert a value.
//!
//! The resolver chooses a coercion path from pg_cast. A function cast
//! names a pg_proc row. A cast through text uses the type input or output.
//!
//! Nothing here reads a statement: `resolve` and `convert` take the types as
//! `CastType`. cast_planning.rs finds the `CastType` of an expression.

use crate::catalog::regclass_text;
use crate::error::sqlstate_error;
use crate::functions::{float4_text, float8_text, float_numeric_text, format_type};
use crate::pg_type::{
    bytea_to_int, char_from_int4, char_text, char_to_int4, check_oid_range, codec_by_oid,
    convert_float, int_to_bytea, name_input, IntegerType,
};
use crate::pg_type::{
    date_out_of_range, date_text, date_to_timestamp, inet_to_cidr, interval_text, interval_to_time,
    mac_address_text, network_text, regtype_text, time_out_of_range, time_text, time_to_interval,
    timestamp_out_of_range, timestamp_text, timestamp_to_date, timestamp_to_time, timestamptz_text,
    vector_text, Interval,
};
use crate::resolve::{find_coercion_pathway, CastMethod, Catalog, CoercionPathType, PgCatalog};
use crate::text::encode_bytea;
use std::sync::Arc;
use turso_core::dialect::CastContext;
use turso_core::{
    numeric_function, stored_numeric_from_text, stored_numeric_text, Connection, LimboError,
    Numeric, NumericFunction, Result, Value,
};
use turso_pg_catalog::PgProc;
use turso_pg_parser::sqlstate::{
    SQLSTATE_CANNOT_COERCE, SQLSTATE_DATATYPE_MISMATCH, SQLSTATE_FEATURE_NOT_SUPPORTED,
    SQLSTATE_INVALID_PARAMETER_VALUE, SQLSTATE_NUMERIC_VALUE_OUT_OF_RANGE,
};
use turso_pg_typing::Coercion;

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum CastType {
    Int2,
    Int4,
    Int8,
    Float4,
    Float8,
    Numeric,
    Text,
    Varchar,
    BpChar,
    Name,
    Char,
    Bool,
    Oid,
    RegClass,
    Uuid,
    RegType,
    RegProc,
    Int2Vector,
    OidVector,
    Bytea,
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Interval,
    Json,
    Jsonb,
    MacAddr,
    MacAddr8,
    Inet,
    Cidr,
}

impl CastType {
    /// Apply the modifier after the input function or cast has produced the stored value.
    pub(crate) fn apply_modifier(
        self,
        value: &Value,
        typmod: i64,
        is_explicit: bool,
    ) -> Result<Value> {
        match modifier_coercion_function(self).map(|proc| proc.prosrc) {
            Some("varchar") => crate::pg_type::varchar_length_coercion(value, typmod, is_explicit),
            Some("bpchar") => crate::pg_type::bpchar_length_coercion(value, typmod, is_explicit),
            Some("numeric") => crate::pg_type::numeric_modifier_coercion(value, typmod),
            _ => Err(crate::error::not_supported(format!(
                "a type modifier on an array of {}",
                self.name()
            ))),
        }
    }

    /// Whether the type is one of the string types, which a value of any type
    /// casts to through its text.
    pub(crate) fn is_string(self) -> bool {
        crate::catalog::pg_type_category(self.oid()) == Some('S')
    }

    pub(crate) fn name(self) -> &'static str {
        self.into()
    }

    /// The name of the type as PostgreSQL's format_type() writes it in an
    /// error, such as `integer` for int4.
    pub(crate) fn formatted_name(self) -> String {
        format_type(self.oid(), None)
    }

    pub(crate) fn oid(self) -> i64 {
        crate::catalog::pg_type_oid(self.name()).expect("every cast type has a pg_type oid")
    }

    /// The type with the name that `name()` gives.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let row = turso_pg_parser::builtin_type(name)?;
        crate::pg_type::implementation(row).map(|(cast, _)| cast)
    }

    pub(crate) fn is_integer(self) -> bool {
        self.integer_type().is_some()
    }

    fn integer_type(self) -> Option<IntegerType> {
        match self {
            Self::Int2 => Some(IntegerType::Int2),
            Self::Int4 => Some(IntegerType::Int4),
            Self::Int8 => Some(IntegerType::Int8),
            _ => None,
        }
    }

    /// The smallest number that a type of integers holds.
    fn smallest_integer(self) -> Option<i64> {
        match self {
            Self::Int2 => Some(i64::from(i16::MIN)),
            Self::Int4 => Some(i64::from(i32::MIN)),
            Self::Int8 => Some(i64::MIN),
            Self::Oid | Self::RegClass | Self::RegType | Self::RegProc => Some(0),
            _ => None,
        }
    }

    fn is_float(self) -> bool {
        matches!(self, Self::Float4 | Self::Float8)
    }
}

use CastType::*;

pub(crate) fn modifier_coercion_function(ty: CastType) -> Option<&'static PgProc> {
    cast_function(ty, ty).filter(|proc| matches!(proc.pronargs, 2 | 3))
}

fn cast_function(source: CastType, target: CastType) -> Option<&'static PgProc> {
    let CastMethod::Function(oid) = PgCatalog.pg_cast(source.oid(), target.oid())?.method else {
        return None;
    };
    Some(PgProc::by_oid(oid as u32).expect("pg_cast.castfunc references pg_proc"))
}

/// An implicit function cast can change the stored representation, for
/// example when bpchar loses its padding.
pub(crate) fn converts_to_text(oid: i64) -> bool {
    PgCatalog.pg_cast(oid, Text.oid()).is_some_and(|row| {
        row.context == Coercion::Implicit && matches!(row.method, CastMethod::Function(_))
    })
}

/// Whether the cast of a value of `source` to `target` changes the number that
/// the engine stores, so that comparing the numbers as they are stored gives
/// another answer than comparing the cast values. `source` is `None` for a
/// value of unknown type, such as a parameter. A negative integer cast to a
/// type that holds no negative number wraps around to a large one.
pub(crate) fn wraps_negative_integers(source: Option<CastType>, target: CastType) -> bool {
    source != Some(target)
        && target.smallest_integer().is_some_and(|min| min >= 0)
        && source.is_none_or(|source| source.smallest_integer().is_some_and(|min| min < 0))
}

pub(crate) enum Resolution {
    Unchanged,
    Convert,
}

pub(crate) fn resolve(
    source: CastType,
    target: CastType,
    context: CastContext,
) -> Result<Resolution> {
    if source == target {
        return Ok(Resolution::Unchanged);
    }
    let coercion = match context {
        CastContext::Implicit => Coercion::Implicit,
        CastContext::Assignment => Coercion::Assignment,
        CastContext::Explicit => Coercion::Explicit,
    };
    match find_coercion_pathway(&PgCatalog, target.oid(), source.oid(), coercion) {
        Ok(CoercionPathType::None) => {}
        Ok(CoercionPathType::Array) | Err(_) => {
            return Err(crate::error::not_supported(format!(
                "cast from {} to {}",
                source.name(),
                target.name()
            )))
        }
        // PostgreSQL relabels signed integers and OIDs in place. Turso
        // stores both as i64 and must preserve the low 32 bits.
        Ok(CoercionPathType::RelabelType) if source != Int4 && target != Int4 => {
            return Ok(Resolution::Unchanged)
        }
        // The session time zone is UTC. These two functions leave
        // the stored timestamp unchanged.
        Ok(CoercionPathType::Func(oid))
            if matches!(
                PgProc::by_oid(oid as u32)
                    .expect("pg_cast references pg_proc")
                    .prosrc,
                "timestamp_timestamptz" | "timestamptz_timestamp"
            ) =>
        {
            return Ok(Resolution::Unchanged)
        }
        Ok(_) => return Ok(Resolution::Convert),
    }
    let (sqlstate, message) = match context {
        CastContext::Assignment => (
            SQLSTATE_DATATYPE_MISMATCH,
            format!(
                "a value of type {} cannot be assigned to type {}",
                source.name(),
                target.name()
            ),
        ),
        _ => (
            SQLSTATE_CANNOT_COERCE,
            format!(
                "cannot cast type {} to {}",
                source.formatted_name(),
                target.formatted_name()
            ),
        ),
    };
    Err(sqlstate_error(sqlstate, message, None))
}

pub(crate) fn convert(
    connection: &Arc<Connection>,
    value: &Value,
    source: CastType,
    target: CastType,
) -> Result<Value> {
    let function = cast_function(source, target).map(|proc| proc.prosrc);
    let converted_text;
    let value = match (source, value) {
        (CastType::Numeric, Value::Blob(stored)) => {
            converted_text = Value::build_text(turso_core::stored_numeric_text(stored)?);
            &converted_text
        }
        (CastType::BpChar, Value::Text(text)) if target.is_string() && target != BpChar => {
            converted_text = Value::build_text(text.as_str().trim_end_matches(' ').to_string());
            &converted_text
        }
        _ => value,
    };
    if let (Value::Text(text), true, Some(ty)) =
        (value, source.is_string(), codec_by_oid(target.oid()))
    {
        return ty.input(Some(connection), text.as_str());
    }
    if let (Value::Numeric(number), true, Date | Time | Timestamp | TimestampTz) =
        (value, source.is_string(), target)
    {
        let ty = codec_by_oid(target.oid()).expect("a date or time type has an INPUT");
        return ty.input(Some(connection), &Value::Numeric(*number).to_string());
    }
    match function {
        Some("macaddrtomacaddr8") => return crate::pg_type::macaddr_to_macaddr8(value),
        Some("macaddr8tomacaddr") => return crate::pg_type::macaddr8_to_macaddr(value),
        Some("bytea_int2" | "bytea_int4" | "bytea_int8") => {
            return from_bytea(value, target.integer_type().expect("integer result"))
        }
        Some("int2_bytea" | "int4_bytea" | "int8_bytea") => {
            return to_bytea(value, source.integer_type().expect("integer argument"))
        }
        Some(
            "jsonb_bool" | "jsonb_int2" | "jsonb_int4" | "jsonb_int8" | "jsonb_float4"
            | "jsonb_float8" | "jsonb_numeric",
        ) => return from_jsonb(connection, value, target),
        Some("inet_to_cidr") => return inet_to_cidr(value),
        Some("chartoi4") => return char_to_int4(value),
        Some("i4tochar") => {
            if let Value::Numeric(Numeric::Integer(number)) = value {
                return char_from_int4(*number);
            }
        }
        Some(
            "date_timestamp" | "date_timestamptz" | "timestamp_date" | "timestamptz_date"
            | "timestamp_time" | "timestamptz_time",
        ) => {
            if let Some(converted) = between_date_and_timestamps(value, source, target) {
                return converted;
            }
        }
        Some("time_interval" | "interval_time") => {
            if let Some(converted) = between_time_and_interval(value, source, target) {
                return converted;
            }
        }
        _ => {}
    }
    if let (Value::Text(text), Json, Jsonb) = (value, source, target) {
        let ty = codec_by_oid(target.oid()).expect("jsonb has an INPUT");
        return ty.input(Some(connection), text.as_str());
    }
    if target.is_integer() {
        return to_integer(value, source, target);
    }
    if target.is_float() {
        return to_float(value, source, target);
    }
    if matches!(target, Oid | RegClass | RegType | RegProc) {
        return to_oid(value, source);
    }
    match target {
        Text | Varchar | BpChar => to_text(connection, value, source),
        Name => to_name(connection, value, source),
        Bool => to_bool(value),
        Numeric => to_numeric(value, source),
        _ => Ok(value.clone()),
    }
}

/// The cast between date, timestamp and timestamptz, for a value of the
/// stored form. The session time zone is UTC, so a timestamp and a timestamptz
/// store the same number.
fn between_date_and_timestamps(
    value: &Value,
    source: CastType,
    target: CastType,
) -> Option<Result<Value>> {
    let Value::Numeric(Numeric::Integer(stored)) = value else {
        return None;
    };
    match (source, target) {
        (Date, Timestamp | TimestampTz) => Some(
            i32::try_from(*stored)
                .map_err(|_| date_out_of_range())
                .and_then(date_to_timestamp)
                .map(Value::from_i64),
        ),
        (Timestamp | TimestampTz, Date) => {
            Some(timestamp_to_date(*stored).map(|days| Value::from_i64(i64::from(days))))
        }
        (Timestamp | TimestampTz, Time) => {
            Some(timestamp_to_time(*stored).map(|time| time.map_or(Value::Null, Value::from_i64)))
        }
        _ => None,
    }
}

/// The cast between time and interval: a time is the interval since midnight,
/// and an interval is the time of its fraction of a day.
fn between_time_and_interval(
    value: &Value,
    source: CastType,
    target: CastType,
) -> Option<Result<Value>> {
    match (source, target, value) {
        (Time, Interval, Value::Numeric(Numeric::Integer(stored))) => {
            Some(Ok(time_to_interval(*stored).to_value()))
        }
        (Interval, Time, Value::Blob(_)) => Some(
            crate::pg_type::Interval::from_value(value)
                .and_then(interval_to_time)
                .map(Value::from_i64),
        ),
        _ => None,
    }
}

/// The name that the output of `value` is, as the cast of a value to a string type goes
/// through the output function of its type.
fn to_name(connection: &Arc<Connection>, value: &Value, source: CastType) -> Result<Value> {
    if let (Value::Numeric(Numeric::Integer(n)), Bool) = (value, source) {
        return Ok(Value::build_text(
            if *n == 0 { "f" } else { "t" }.to_string(),
        ));
    }
    match to_text(connection, value, source)? {
        Value::Text(text) => name_input(text.as_str()),
        other => Ok(other),
    }
}

fn from_bytea(value: &Value, target: IntegerType) -> Result<Value> {
    match value {
        Value::Blob(bytes) => bytea_to_int(bytes, target).map(Value::from_i64),
        other => Ok(other.clone()),
    }
}

fn to_bytea(value: &Value, source: IntegerType) -> Result<Value> {
    match value {
        Value::Numeric(Numeric::Integer(number)) => int_to_bytea(*number, source),
        other => Ok(other.clone()),
    }
}

/// The cast of a jsonb value to a number type or boolean: a JSON number is
/// cast as numeric is, true and false are booleans, and null is NULL. Any
/// other value fails, as in PostgreSQL.
fn from_jsonb(connection: &Arc<Connection>, value: &Value, target: CastType) -> Result<Value> {
    let Value::Text(text) = value else {
        return Ok(value.clone());
    };
    let json = text.as_str();
    let kind = match json.as_bytes().first() {
        Some(b'n') => return Ok(Value::Null),
        Some(b't' | b'f') if target == Bool => {
            return Ok(Value::from_i64(i64::from(json.starts_with('t'))))
        }
        Some(b't' | b'f') => "boolean",
        Some(b'"') => "string",
        Some(b'[') => "array",
        Some(b'{') => "object",
        _ if target == Bool => "numeric",
        // The stored form of a jsonb number is numeric text, which PostgreSQL
        // casts as a numeric: exactly, and not through a float8.
        _ if target.is_integer() => {
            let number = numeric_text_to_i64(json, target)?;
            check_integer_range(number, target)?;
            return Ok(Value::from_i64(number));
        }
        _ if target.is_float() => return convert(connection, value, Text, target),
        _ if target == Numeric => return to_numeric(value, Text),
        _ => return Ok(value.clone()),
    };
    Err(sqlstate_error(
        SQLSTATE_INVALID_PARAMETER_VALUE,
        format!(
            "cannot cast jsonb {kind} to type {}",
            target.formatted_name()
        ),
        None,
    ))
}

fn to_oid(value: &Value, source: CastType) -> Result<Value> {
    match value {
        Value::Numeric(Numeric::Integer(n @ -0x8000_0000..=-1)) if source != Int8 => {
            Ok(Value::from_i64(n + (1 << 32)))
        }
        _ => check_oid_range(value),
    }
}

fn to_integer(value: &Value, source: CastType, target: CastType) -> Result<Value> {
    let number = match (value, source) {
        (Value::Text(text), CastType::Numeric) => numeric_text_to_i64(text.as_str(), target)?,
        (Value::Numeric(Numeric::Integer(n)), Oid | RegClass | RegType | RegProc)
            if target == Int4 =>
        {
            i64::from(*n as u32 as i32)
        }
        (Value::Numeric(Numeric::Integer(n)), _) => *n,
        // The server reads the text of a parameter with no type as a float
        // when it looks like one. As text it is not an integer.
        (Value::Numeric(Numeric::Float(f)), CastType::Text) => {
            let ty = codec_by_oid(target.oid()).expect("an integer type has an INPUT");
            return ty.input(None, &format!("{:?}", f64::from(*f)));
        }
        (Value::Numeric(Numeric::Float(f)), CastType::Numeric) => {
            float_to_i64(f64::from(*f).round(), target)?
        }
        (Value::Numeric(Numeric::Float(f)), _) => {
            float_to_i64(f64::from(*f).round_ties_even(), target)?
        }
        _ => return Ok(value.clone()),
    };
    check_integer_range(number, target)?;
    Ok(Value::from_i64(number))
}

fn to_bool(value: &Value) -> Result<Value> {
    match value {
        Value::Numeric(Numeric::Integer(n)) => Ok(Value::from_i64((*n != 0) as i64)),
        _ => Ok(value.clone()),
    }
}

fn float_to_i64(rounded: f64, target: CastType) -> Result<i64> {
    // 2^63 is not an i64, and every float at or past it is out of range.
    if !(-9223372036854775808.0..9223372036854775808.0).contains(&rounded) {
        return Err(out_of_range(target));
    }
    Ok(rounded as i64)
}

fn check_integer_range(number: i64, target: CastType) -> Result<()> {
    let fits = match target {
        Int2 => i16::try_from(number).is_ok(),
        Int4 => i32::try_from(number).is_ok(),
        _ => true,
    };
    if fits {
        Ok(())
    } else {
        Err(out_of_range(target))
    }
}

fn out_of_range(target: CastType) -> LimboError {
    let message = match target {
        Int2 => "smallint out of range",
        Int4 => "integer out of range",
        _ => "bigint out of range",
    };
    sqlstate_error(SQLSTATE_NUMERIC_VALUE_OUT_OF_RANGE, message, None)
}

fn to_float(value: &Value, source: CastType, target: CastType) -> Result<Value> {
    let single = target == Float4;
    let number = match value {
        Value::Numeric(number) => *number,
        Value::Text(text) if source == CastType::Numeric => {
            let ty = codec_by_oid(target.oid()).expect("a float type has an INPUT");
            match ty.input(None, text.as_str())? {
                Value::Numeric(number) => number,
                other => return Ok(other),
            }
        }
        _ => return Ok(value.clone()),
    };
    let float = convert_float(number, single)?;
    // A numeric has no negative zero.
    Ok(Value::from_f64(
        if source == CastType::Numeric && float == 0.0 {
            0.0
        } else {
            float
        },
    ))
}

/// The numeric that a value of `source` casts to, in its stored form. A float keeps the 6 digits of a float4 and the 15 of a
/// float8, as `float4_numeric` and `float8_numeric` do.
fn to_numeric(value: &Value, source: CastType) -> Result<Value> {
    let text = match (value, source) {
        (Value::Numeric(Numeric::Integer(number)), _) => number.to_string(),
        (Value::Numeric(Numeric::Float(float)), Float4) => float_numeric_text(f64::from(*float), 6),
        (Value::Numeric(Numeric::Float(float)), Float8) => {
            float_numeric_text(f64::from(*float), 15)
        }
        (Value::Numeric(Numeric::Float(float)), _) => f64::from(*float).to_string(),
        (Value::Text(text), _) => text.as_str().to_string(),
        _ => return Ok(value.clone()),
    };
    codec_by_oid(CastType::Numeric.oid())
        .expect("numeric reads text")
        .input(None, &text)
}

/// The integer that the numeric `text` rounds to, half away from zero, as
/// PostgreSQL's numeric to integer casts do.
pub(crate) fn numeric_text_to_i64(text: &str, target: CastType) -> Result<i64> {
    let text = text.trim();
    let message = match text {
        "NaN" => Some("cannot convert NaN to "),
        "Infinity" | "-Infinity" => Some("cannot convert infinity to "),
        _ => None,
    };
    if let Some(message) = message {
        let kind = match target {
            Int2 => "smallint",
            Int4 => "integer",
            _ => "bigint",
        };
        return Err(sqlstate_error(
            SQLSTATE_FEATURE_NOT_SUPPORTED,
            format!("{message}{kind}"),
            None,
        ));
    }
    let rounded = numeric_function(
        NumericFunction::Round,
        &stored_numeric_from_text(text)?,
        None,
    )?;
    let Value::Blob(stored) = rounded else {
        return Err(out_of_range(target));
    };
    let number: i128 = stored_numeric_text(&stored)?
        .parse()
        .map_err(|_| out_of_range(target))?;
    i64::try_from(number).map_err(|_| out_of_range(target))
}

fn to_text(connection: &Arc<Connection>, value: &Value, source: CastType) -> Result<Value> {
    let text = match (value, source) {
        (Value::Numeric(Numeric::Integer(n)), CastType::Bool) => {
            if *n == 0 { "false" } else { "true" }.to_string()
        }
        (Value::Numeric(Numeric::Integer(n)), CastType::RegClass) => regclass_text(connection, *n),
        (Value::Numeric(Numeric::Integer(n)), CastType::RegProc) => {
            crate::pg_type::regproc_text(connection, *n)
        }
        (Value::Numeric(Numeric::Integer(n)), CastType::RegType) => regtype_text(connection, *n),
        (Value::Numeric(Numeric::Integer(stored)), CastType::Date) => i32::try_from(*stored)
            .map(date_text)
            .map_err(|_| date_out_of_range())?,
        (Value::Numeric(Numeric::Integer(stored)), CastType::Time) => {
            time_text(*stored).ok_or_else(time_out_of_range)?
        }
        (Value::Numeric(Numeric::Integer(stored)), CastType::Timestamp) => {
            timestamp_text(*stored).ok_or_else(timestamp_out_of_range)?
        }
        (Value::Numeric(Numeric::Integer(stored)), CastType::TimestampTz) => {
            timestamptz_text(*stored).ok_or_else(timestamp_out_of_range)?
        }
        (Value::Numeric(Numeric::Integer(n)), CastType::Char) if u8::try_from(*n).is_ok() => {
            char_text(*n as u8)
        }
        (Value::Numeric(Numeric::Integer(n)), _) => n.to_string(),
        (Value::Numeric(Numeric::Float(f)), CastType::Float4) => float4_text(f64::from(*f) as f32),
        (Value::Numeric(Numeric::Float(f)), CastType::Float8) => float8_text(f64::from(*f)),
        (Value::Blob(bytes), CastType::Bytea) => encode_bytea(bytes, false),
        (Value::Blob(bytes), CastType::MacAddr | CastType::MacAddr8) => mac_address_text(bytes),
        (Value::Blob(_), CastType::Inet | CastType::Cidr) => network_text(value)?,
        (Value::Blob(_), CastType::Uuid) => crate::pg_type::uuid_output(value)?,
        (Value::Blob(_), CastType::Interval) => interval_text(Interval::from_value(value)?),
        (Value::Blob(bytes), CastType::Int2Vector | CastType::OidVector) => {
            match vector_text(bytes) {
                Some(text) => text,
                None => return Ok(value.clone()),
            }
        }
        _ => return Ok(value.clone()),
    };
    Ok(Value::build_text(text))
}
