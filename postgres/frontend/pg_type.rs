//! PostgreSQL type names and properties come from pg_type. The input
//! function of a catalog row selects the engine implementation.

mod boolean;
mod bpchar;
mod byte_char;
mod bytea;
mod bytea_functions;
mod datetime;
pub(crate) mod enums;
mod float;
mod float_operators;
mod format_parser;
mod input;
pub(crate) use input::register_input_functions;
mod integer;
mod integer_casts;
mod integer_comparisons;
mod integer_operators;
mod json;
mod length;
mod macaddr;
mod money;
mod name;
mod network;
mod network_functions;
mod number_format;
mod numeric;
mod numeric_operators;
mod oid;
mod oid_alias;
pub(crate) use oid_alias::regproc_text;
mod operator_function;
mod ordinal;
mod pseudo;
mod regclass;
mod regtype;
mod resolve;
mod text;
mod uuid;
mod varchar;
mod vector;

pub use bpchar::BpChar;
pub(crate) use byte_char::{char_from_int4, char_input, char_text, char_to_int4};
pub(crate) use bytea_functions::{bytea_to_int, int_to_bytea, register_bytea_functions};
pub(crate) use datetime::interval::{
    interval_text, interval_to_time, register_interval_aggregates,
    register_interval_operator_functions, time_to_interval, timestamp_age, Interval,
    IntervalOperator, StoredInterval, INTERVAL_AVG, INTERVAL_SUM,
};
pub(crate) use datetime::{
    date_finite, date_out_of_range, date_text, date_to_timestamp, foreign_key_conversion,
    interval_finite, register_date_operator_functions, register_datetime_functions,
    time_out_of_range, time_text, timestamp_at_zone, timestamp_finite, timestamp_from_unix,
    timestamp_json_text, timestamp_out_of_range, timestamp_text, timestamp_to_date,
    timestamp_to_time, timestamptz_at_zone, timestamptz_json_text, timestamptz_text,
    truncate_timestamp, DateOperator,
};
pub(crate) use float::convert_float;
pub(crate) use float_operators::{register_float_operator_functions, FloatOperator, FloatType};
pub use integer::IntegerType;
pub(crate) use integer_casts::register_integer_cast_functions;
pub(crate) use integer_comparisons::register_integer_comparison_functions;
pub(crate) use integer_operators::{register_integer_operator_functions, IntegerOperator};
pub(crate) use length::{
    bpchar_length_coercion, length_coercion_function, varchar_length_coercion,
};
pub(crate) use macaddr::{mac_address_text, macaddr8_to_macaddr, macaddr_to_macaddr8};
pub(crate) use name::name_input;
pub(crate) use network::{inet_to_cidr, network_text};
pub(crate) use network_functions::register_network_functions;
pub(crate) use number_format::register_number_format_functions;
pub(crate) use numeric::numeric_modifier_coercion;
pub use numeric::NumericType;
pub(crate) use numeric_operators::{
    numeric_function_name, numeric_function_takes, register_numeric_operator_functions,
    NUMERIC_AVG, NUMERIC_SUM,
};
pub(crate) use oid::{check_oid_range, oid_input};
pub(crate) use regclass::{parse_regclass, RegClassInput};
pub(crate) use regtype::{regtype_oid_of_text, regtype_text};
pub(crate) use resolve::{
    resolve_type, resolve_user_type, type_exists, type_has_array, ResolvedType,
};
pub use text::Text;
pub(crate) use uuid::{random_uuid, uuid_output};
pub use varchar::Varchar;
pub(crate) use vector::{int2vector_value, oidvector_value, vector_text};

/// Whether `byte` is white space as C's `isspace` says in the C locale.
/// PostgreSQL's FLOAT8_FITS_IN_INT64: whether `value` converts to an `i64`.
pub(crate) fn fits_in_i64(value: f64) -> bool {
    value >= i64::MIN as f64 && value < -(i64::MIN as f64)
}

fn is_c_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

use crate::error::sqlstate_error;
use std::sync::Arc;
use turso_core::schema::SchemaBuilder;
use turso_core::types::{Order, Type};
use turso_core::{Connection, LimboError, Result, Value};
use turso_pg_catalog::{PgProc, PgType, PG_TYPE};
use turso_pg_parser::sqlstate::{
    SQLSTATE_FEATURE_NOT_SUPPORTED, SQLSTATE_INVALID_PARAMETER_VALUE, SQLSTATE_SYNTAX_ERROR,
};
use turso_pg_parser::ParseError;

/// How PostgreSQL prints a type with its modifier.
pub(crate) enum FormatName {
    /// The same name for every modifier, such as `integer`.
    Plain(&'static str),
    /// The name and the length that the modifier holds, such as
    /// `character varying(5)`. The length is left out without a modifier.
    Length(&'static str),
    /// `numeric`, with the precision and the scale that the modifier holds.
    Numeric,
    /// `character(n)` for the length that the modifier holds, `bpchar` for a
    /// modifier that was given as -1, and `character` when none was given.
    BpChar,
}

impl FormatName {
    /// The name for the modifier `typmod`, which is `None` when the caller
    /// gives none, as `format_type(oid, NULL)` and a regtype do, and -1 when
    /// the type has no modifier.
    fn render(self, typmod: Option<i64>) -> String {
        let length = typmod.filter(|typmod| *typmod > 4).map(|typmod| typmod - 4);
        match (self, length) {
            (FormatName::Plain(name), _) => name.to_string(),
            (FormatName::Length(name), Some(length)) => format!("{name}({length})"),
            (FormatName::Length(name), None) => name.to_string(),
            (FormatName::Numeric, Some(modifier)) => {
                let precision = (modifier >> 16) & 0xffff;
                let scale = ((modifier & 0x7ff) ^ 0x400) - 0x400;
                format!("numeric({precision},{scale})")
            }
            (FormatName::Numeric, None) => "numeric".to_string(),
            (FormatName::BpChar, Some(length)) => format!("character({length})"),
            (FormatName::BpChar, None) if typmod.is_some() => "bpchar".to_string(),
            (FormatName::BpChar, None) => "character".to_string(),
        }
    }
}

/// The parameter `name` of a type, which takes values of the type `ty`.
fn type_param(name: &str, ty: &str) -> turso_core::ast::TypeParam {
    turso_core::ast::TypeParam {
        name: name.to_string(),
        ty: Some(ty.to_string()),
    }
}

/// Engine operations for values of a catalog type.
pub(crate) trait TypeCodec: Type {
    /// Read text as a stored value. Types that resolve database objects need a connection.
    fn input(&self, connection: Option<&Arc<Connection>>, text: &str) -> Result<Value>;

    fn format_name(&self) -> FormatName;

    /// The type modifier that the modifiers written after the name of the type
    /// make, as the `typmodin` function of its pg_type row does: the 5 of
    /// `varchar(5)` make 9. Fails with 22023 when the type does not allow the
    /// modifiers. `None` for a type that takes no modifier.
    ///
    /// FIXME(pg-catalog): The `typmodin` column of pg_type names a function for each type that takes a modifier (`varchartypmodin`, `numerictypmodin`), which tursopg does not have. This stands for them. The functions of pg_proc replace it.
    fn type_modifier(&self, _modifiers: &[i64]) -> Result<Option<i64>, InvalidModifier> {
        Ok(None)
    }
}

/// The size in bytes of the header of a value (`VARHDRSZ`), which the type
/// modifier of a string type adds to its length.
pub(crate) const VARHDRSZ: i64 = 4;

/// The longest value of a string type (`MaxAttrSize`), which limits the length
/// that `varchar(n)` and `char(n)` take.
const MAX_STRING_LENGTH: i64 = 10_485_760;

/// The type modifier of a string type, as `anychar_typmodin` makes it, where
/// `type_name` is the name PostgreSQL gives in its error.
pub(crate) fn string_length_modifier(
    type_name: &str,
    modifiers: &[i64],
) -> Result<Option<i64>, InvalidModifier> {
    let [length] = modifiers else {
        return Err(InvalidModifier("invalid type modifier".to_string()));
    };
    if *length < 1 {
        return Err(InvalidModifier(format!(
            "length for type {type_name} must be at least 1"
        )));
    }
    if *length > MAX_STRING_LENGTH {
        return Err(InvalidModifier(format!(
            "length for type {type_name} cannot exceed {MAX_STRING_LENGTH}"
        )));
    }
    Ok(Some(length + VARHDRSZ))
}

/// The message of the error that a `typmodin` function gives for modifiers
/// that its type does not allow, with SQLSTATE 22023.
#[derive(Debug)]
pub(crate) struct InvalidModifier(pub(crate) String);

impl From<InvalidModifier> for LimboError {
    fn from(error: InvalidModifier) -> Self {
        sqlstate_error(SQLSTATE_INVALID_PARAMETER_VALUE, error.0, None)
    }
}

impl From<InvalidModifier> for ParseError {
    fn from(error: InvalidModifier) -> Self {
        ParseError::sqlstate(SQLSTATE_INVALID_PARAMETER_VALUE, error.0)
    }
}

/// The type modifier that the modifiers written after the type with the pg_type
/// oid `oid` make, `None` when there are none or the type takes none. Fails
/// with 22023 when the type does not allow the modifiers.
pub(crate) fn type_modifier(oid: i64, modifiers: &[i64]) -> Result<Option<i64>, InvalidModifier> {
    match built_in_type(oid).and_then(codec) {
        Some(ty) if !modifiers.is_empty() => ty.type_modifier(modifiers),
        _ => Ok(None),
    }
}

/// The name of a built-in type. A type can have a catalog entry even
/// when the engine cannot read its values.
pub(crate) fn type_format_name(oid: i64, typmod: Option<i64>) -> Option<String> {
    use turso_pg_catalog::{PgNamespace, PG_CATALOG_NAMESPACE};
    let row = PgType::by_oid(oid.try_into().ok()?)?;
    if let Some(element) = row.array_element() {
        return Some(format!(
            "{}[]",
            type_format_name(element.oid.into(), typmod)?
        ));
    }
    if let Some(ty) = codec(row) {
        return Some(ty.format_name().render(typmod));
    }
    let name = turso_pg_parser::quote_identifier(row.typname);
    if row.typnamespace != PG_CATALOG_NAMESPACE {
        let schema = PgNamespace::by_oid(row.typnamespace)?;
        return Some(format!(
            "{}.{name}",
            turso_pg_parser::quote_identifier(schema.nspname)
        ));
    }
    // FIXME(pg-catalog): format_type uses the SQL spelling of these
    // types. Move these rules to their formatters when they have codecs.
    Some(match row.typname {
        "timetz" => "time with time zone".to_owned(),
        "bit" => "bit".to_owned(),
        "varbit" => "bit varying".to_owned(),
        _ => name,
    })
}

/// Read the built-in row even if the engine cannot execute its input function.
pub(crate) fn built_in_type(oid: i64) -> Option<&'static PgType> {
    PgType::by_oid(oid.try_into().ok()?)
}

/// Build core's execution descriptors from the catalog. Arrays use the
/// descriptor of their element and a dimension count.
pub(crate) fn with_catalog_types(builder: SchemaBuilder) -> Result<SchemaBuilder> {
    let mut builder = builder.type_catalog(Arc::new(crate::type_catalog::TypeCatalog::default()));
    for row in &PG_TYPE {
        if row.typnamespace != turso_pg_catalog::PG_CATALOG_NAMESPACE {
            continue;
        }
        let id = turso_core::ast::TypeId(row.oid);
        // Core reserves ANY for an unconstrained storage class. Giving it
        // a pseudo-type descriptor breaks conversions through that class.
        if row.typtype == 'p' && row.typname != "any" && row.array_element().is_none() {
            builder = builder.catalog_type(id, &pseudo::Pseudo(row.typname), None)?;
        } else if let Some(ty) = codec(row) {
            builder =
                builder.catalog_type(id, ty, Some(turso_core::ast::FunctionId(row.typinput)))?;
        }
    }
    Ok(builder)
}

/// Read a text parameter with the input function of its catalog type.
/// Return None when the frontend has no scalar implementation for the type.
pub fn type_input(
    oid: i64,
    connection: Option<&Arc<Connection>>,
    text: &str,
) -> Option<Result<Value>> {
    Some(codec_by_oid(oid)?.input(connection, text))
}

pub(crate) fn codec_by_oid(oid: i64) -> Option<&'static dyn TypeCodec> {
    codec(built_in_type(oid)?)
}

pub(crate) fn codec(row: &PgType) -> Option<&'static dyn TypeCodec> {
    implementation(row).map(|(_, codec)| codec)
}

/// Dispatch on pg_proc.prosrc. A shared function such as record_in or
/// array_in cannot read a concrete row or array without a descriptor.
pub(crate) fn implementation(
    row: &PgType,
) -> Option<(crate::casts::CastType, &'static dyn TypeCodec)> {
    use crate::casts::CastType;
    let input = PgProc::by_oid(row.typinput)?;
    if input.prorettype != row.oid {
        return None;
    }
    Some(match input.prosrc {
        "boolin" => (CastType::Bool, &boolean::Boolean),
        "byteain" => (CastType::Bytea, &bytea::Bytea),
        "charin" => (CastType::Char, &byte_char::ByteChar),
        "namein" => (CastType::Name, &name::Name),
        "int8in" => (CastType::Int8, &IntegerType::Int8),
        "int2in" => (CastType::Int2, &IntegerType::Int2),
        "int2vectorin" => (CastType::Int2Vector, &vector::Vector::Int2),
        "int4in" => (CastType::Int4, &IntegerType::Int4),
        "regprocin" => (CastType::RegProc, &oid_alias::OidAlias::Proc),
        "textin" => (CastType::Text, &Text),
        "oidin" => (CastType::Oid, &oid::Oid),
        "oidvectorin" => (CastType::OidVector, &vector::Vector::Oid),
        "json_in" => (CastType::Json, &json::Json),
        "cidr_in" => (CastType::Cidr, &network::Network::Cidr),
        "float4in" => (CastType::Float4, &float::Float4),
        "float8in" => (CastType::Float8, &float::Float8),
        "macaddr8_in" => (CastType::MacAddr8, &macaddr::MacAddress::Eight),
        "macaddr_in" => (CastType::MacAddr, &macaddr::MacAddress::Six),
        "inet_in" => (CastType::Inet, &network::Network::Inet),
        "bpcharin" => (CastType::BpChar, &BpChar),
        "varcharin" => (CastType::Varchar, &Varchar),
        "date_in" => (CastType::Date, &datetime::DateTime::Date),
        "time_in" => (CastType::Time, &datetime::DateTime::Time),
        "timestamp_in" => (CastType::Timestamp, &datetime::DateTime::Timestamp),
        "timestamptz_in" => (CastType::TimestampTz, &datetime::DateTime::TimestampTz),
        "interval_in" => (CastType::Interval, &datetime::interval::IntervalType),
        "numeric_in" => (CastType::Numeric, &NumericType),
        "regclassin" => (CastType::RegClass, &oid_alias::OidAlias::Class),
        "regtypein" => (CastType::RegType, &oid_alias::OidAlias::Type),
        "uuid_in" => (CastType::Uuid, &uuid::Uuid),
        "jsonb_in" => (CastType::Jsonb, &json::Jsonb),
        _ => return None,
    })
}

/// Catalog rows already hold text in its stored form. Other columns need input.
pub(crate) fn non_text_codec(declared_type: &str) -> Option<&'static dyn TypeCodec> {
    let ty = codec_by_oid(crate::catalog::pg_type_oid(declared_type)?)?;
    (!ty.base().eq_ignore_ascii_case("text")).then_some(ty)
}

/// A type name as PostgreSQL reads it from text.
#[derive(Debug)]
pub(crate) struct NamedType {
    pub(crate) written_name: String,
    pub(crate) typmod: Option<i64>,
    pub(crate) array_dimensions: u32,
    pub(crate) element_oid: i64,
}

/// Resolve the name before checking for a codec. A regtype value needs
/// only the OID, while pg_input_is_valid also needs the input function.
pub(crate) fn lookup_type_name(conn: &Arc<Connection>, text: &str) -> Result<NamedType> {
    let written = turso_pg_parser::parse_type_name(text).map_err(crate::error::sql_parse_error)?;
    let written_name = written.qualified_name();
    let schema = written.schema.as_deref();
    let name = &written.name;
    let mut dimensions = written.array_dimensions;
    let missing = || {
        let name = format!(
            "{written_name}{}",
            "[]".repeat(written.array_dimensions as usize)
        );
        let (code, message) = resolve::missing_type(conn, schema, &name);
        sqlstate_error(code, message, None)
    };
    let resolved = resolve_type(conn, schema, name).ok_or_else(missing)?;
    let mut array = |element| {
        if dimensions != 0 {
            return Err(missing());
        }
        dimensions = 1;
        Ok(element)
    };
    let element_oid = match resolved {
        ResolvedType::BuiltIn(row) => match row.array_element() {
            Some(element) => array(element.oid)?,
            None => row.oid,
        },
        ResolvedType::UserArray(element) => array(element)?,
        ResolvedType::User(key) | ResolvedType::RowOfRelation(key) => {
            crate::type_catalog::by_key(&conn.current_schema(), &key)
                .ok_or_else(|| crate::type_catalog::missing(name))?
                .oid
        }
    };
    let element_oid = i64::from(element_oid);
    let typmod = if written.modifiers.is_empty() {
        None
    } else {
        if type_modifier_input(element_oid).is_none() {
            return Err(sqlstate_error(
                SQLSTATE_SYNTAX_ERROR,
                format!("type modifier is not allowed for type \"{written_name}\""),
                None,
            ));
        }
        if built_in_type(element_oid).and_then(codec).is_none() {
            return Err(sqlstate_error(
                SQLSTATE_FEATURE_NOT_SUPPORTED,
                format!("type modifiers for {written_name} are not supported"),
                None,
            ));
        }
        type_modifier(element_oid, &written.modifiers)?
    };
    Ok(NamedType {
        written_name,
        typmod,
        array_dimensions: dimensions,
        element_oid,
    })
}

/// `typmodin` of the pg_type row `oid` in PostgreSQL 18: the name of the
/// function that reads the modifiers written after the name of the type, such
/// as the 10 of `varchar(10)`. None for a type that takes no modifier.
pub(crate) fn type_modifier_input(oid: i64) -> Option<&'static str> {
    let row = turso_pg_catalog::PgType::by_oid(u32::try_from(oid).ok()?)?;
    row.typmodin_function()
}

/// Whether an array of the type with the pg_type oid `oid` can hold its
/// elements: they compare by their stored form, so a type with an order of
/// its own, such as numeric or bpchar, has no array.
pub(crate) fn has_array_form(oid: i64) -> bool {
    built_in_type(oid)
        .filter(|row| row.typarray != 0)
        .and_then(codec)
        .is_some_and(|ty| !matches!(ty.order(), Order::Own(_)))
}

/// Refuses the modifiers written after the type `name` of a column or a cast:
/// with 42601 when the `typmodin` of its `pg_type` row is 0, so that a modifier
/// is a syntax error, and with 22023 when the type does not allow them. An
/// array such as `text[]` is the row `_text`, and its modifiers go to the
/// element type. A name that `pg_type` does not have takes any modifier.
pub(crate) fn check_written_modifiers(name: &str, modifiers: &[i64]) -> Result<(), ParseError> {
    if modifiers.is_empty() {
        return Ok(());
    }
    let element = name.trim_end_matches("[]");
    let is_array = element.len() != name.len();
    let Some(element_row) = turso_pg_catalog::PgType::by_name(crate::procs::PG_CATALOG, element)
    else {
        return Ok(());
    };
    let row = if is_array {
        turso_pg_catalog::PgType::by_oid(element_row.typarray).unwrap_or(element_row)
    } else {
        element_row
    };
    if type_modifier_input(i64::from(row.oid)).is_none() {
        return Err(ParseError::sqlstate(
            SQLSTATE_SYNTAX_ERROR,
            format!(
                "type modifier is not allowed for type \"{element}{}\"",
                if is_array { "[]" } else { "" }
            ),
        ));
    }
    type_modifier(i64::from(element_row.oid), modifiers)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_type_has_a_name_even_without_a_codec() {
        for row in &turso_pg_catalog::PG_TYPE {
            assert_eq!(
                crate::catalog::pg_type_name(row.oid.into()),
                Some(row.typname)
            );
        }
    }

    #[test]
    fn pseudo_types_except_the_any_storage_class_have_descriptors() {
        let schema = with_catalog_types(SchemaBuilder::new().unwrap())
            .unwrap()
            .build();
        for row in &PG_TYPE {
            if row.typtype == 'p' && row.typname != "any" && row.array_element().is_none() {
                let ty = schema.get_type_def_unchecked(row.typname).unwrap();
                assert!(ty.is_pseudo, "{}", row.typname);
                assert!(!has_array_form(row.oid.into()));
            }
        }
    }

    #[test]
    fn stored_names_resolve_to_their_catalog_oids() {
        let schema = with_catalog_types(SchemaBuilder::new().unwrap())
            .unwrap()
            .build();
        let mut count = 0;
        for row in &PG_TYPE {
            let Some(ty) = codec(row) else { continue };
            let name = ty.name();
            let descriptor = schema
                .type_registry()
                .by_id(turso_core::ast::TypeId(row.oid))
                .unwrap();
            for spelling in [name, row.typname] {
                let found = schema.get_type_def_unchecked(spelling).unwrap();
                assert!(Arc::ptr_eq(descriptor, found), "{spelling}");
            }
            count += 1;
            assert_eq!(
                crate::catalog::builtin_type_oid(name),
                Some(row.oid.into()),
                "{name}"
            );
        }
        assert_eq!(
            schema
                .type_registry()
                .values()
                .filter(|ty| !ty.is_pseudo)
                .count(),
            count
        );
        for name in ["INTEGER", "REAL", "BLOB"] {
            assert!(schema.get_type_def_unchecked(name).is_none());
            assert_eq!(crate::catalog::builtin_type_oid(&name.to_lowercase()), None);
        }
        assert_eq!(
            crate::catalog::builtin_type_oid("double precision"),
            Some(701)
        );
    }

    #[test]
    fn named_rows_cannot_use_the_anonymous_record_input() {
        let record = turso_pg_catalog::PgType::by_oid(2249).unwrap();
        let row = turso_pg_catalog::PgType::by_oid(71).unwrap();
        assert_eq!(row.typinput, record.typinput);
        assert!(type_input(row.oid.into(), None, "").is_none());
    }

    #[test]
    fn built_in_values_have_no_storage_encoder() {
        for row in &PG_TYPE {
            let Some(ty) = codec(row) else { continue };
            assert!(ty.encode().is_none(), "{}", row.typname);
        }
    }

    #[test]
    fn each_codec_implements_the_catalog_function() {
        for row in &PG_TYPE {
            let Some(ty) = codec(row) else { continue };
            let (cast, _) = implementation(row).unwrap();
            assert_eq!(cast.name(), row.typname);
            let proc = PgProc::by_oid(row.typinput).unwrap();
            assert_eq!(proc.prorettype, row.oid, "{}", row.typname);
            assert_eq!(codec_by_oid(row.oid.into()).unwrap().name(), ty.name());
        }
    }
}
