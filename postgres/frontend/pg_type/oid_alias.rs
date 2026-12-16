//! OID aliases name relations, types and functions.

use super::oid::oid_coerce;
use super::regtype::regtype_oid_of_text;
use super::{FormatName, RegisteredType};
use std::sync::Arc;
use turso_core::ast;
use turso_core::types::{Conversion, Order, TextInput, Type};
use turso_core::{Connection, LimboError, Result, Value};

/// An oid alias value is the oid of the object, stored as that integer.
#[derive(Debug, Clone, Copy)]
pub(super) enum OidAlias {
    Class,
    Type,
    Proc,
}

impl OidAlias {
    /// The oid of the object that `text` names. The input of an oid alias
    /// looks the object up, so it needs a connection.
    fn read(self, connection: Option<&Arc<Connection>>, text: &str) -> Result<Value> {
        let connection = connection.ok_or_else(|| {
            LimboError::InternalError(format!("the input of {} needs a connection", self.name()))
        })?;
        let oid = match self {
            OidAlias::Class => crate::catalog::regclass_oid_of_text(connection, text)?,
            OidAlias::Proc => regproc_oid(connection, text)?,
            OidAlias::Type => regtype_oid_of_text(connection, text)?,
        };
        Ok(Value::from_i64(oid))
    }

    fn name(self) -> &'static str {
        match self {
            OidAlias::Class => "regclass",
            OidAlias::Type => "regtype",
            OidAlias::Proc => "regproc",
        }
    }
}

impl Type for OidAlias {
    fn name(&self) -> &str {
        OidAlias::name(*self)
    }

    fn params(&self) -> Vec<ast::TypeParam> {
        vec![ast::TypeParam {
            name: "value".to_string(),
            ty: Some("any".to_string()),
        }]
    }

    fn base(&self) -> &str {
        "integer"
    }

    fn input(&self) -> Option<TextInput> {
        Some(match self {
            OidAlias::Class => |connection, text| OidAlias::Class.read(connection, text),
            OidAlias::Proc => |connection, text| OidAlias::Proc.read(connection, text),
            OidAlias::Type => |connection, text| OidAlias::Type.read(connection, text),
        })
    }

    fn coerce(&self) -> Option<Conversion> {
        Some(Conversion::Function(oid_coerce))
    }

    fn order(&self) -> Order {
        Order::Stored
    }
}

impl RegisteredType for OidAlias {
    fn format_name(&self) -> FormatName {
        FormatName::Plain(OidAlias::name(*self))
    }
}

fn regproc_oid(conn: &Connection, text: &str) -> Result<i64> {
    use super::RegClassInput;
    let (schema, name) = match super::parse_regclass(text)? {
        RegClassInput::Oid(oid) => return Ok(oid),
        RegClassInput::Name { schema, name } => (schema, name),
    };
    let target = turso_pg_parser::translator::PgFunctionTarget {
        schema,
        name,
        argument_types: None,
    };
    let mut found = None;
    if target.schema.as_deref().is_none_or(|s| s == "pg_catalog") {
        for row in turso_pg_catalog::PG_PROC
            .iter()
            .filter(|p| p.pronamespace == crate::procs::PG_CATALOG && p.proname == target.name)
        {
            if found.replace(i64::from(row.oid)).is_some() {
                return Err(ambiguous(text));
            }
        }
    }
    if target.schema.as_deref() != Some("pg_catalog") {
        if let Some(oid) = crate::sql_functions::find_regproc(conn, &target)? {
            if found.replace(oid).is_some() {
                return Err(ambiguous(text));
            }
        }
    }
    found.ok_or_else(|| crate::sql_functions::undefined_function(conn, &target))
}

fn ambiguous(text: &str) -> LimboError {
    crate::error::sqlstate_error(
        turso_pg_parser::sqlstate::SQLSTATE_AMBIGUOUS_FUNCTION,
        format!("more than one function named \"{text}\""),
        None,
    )
}

pub(crate) fn regproc_text(conn: &Connection, oid: i64) -> String {
    if oid == 0 {
        return "-".into();
    }
    let schema = conn.current_schema();
    let (namespace, name) = if let Some(row) = u32::try_from(oid)
        .ok()
        .and_then(turso_pg_catalog::PgProc::by_oid)
    {
        let ns = turso_pg_catalog::PgNamespace::by_oid(row.pronamespace)
            .expect("a built-in function has a namespace");
        (ns.nspname, row.proname)
    } else if let Some(f) = crate::schema_state::schema_state(&schema)
        .and_then(|s| s.functions.iter().find(|f| f.oid == oid))
    {
        let Some(ns) = schema.namespace_name(f.namespace) else {
            return oid.to_string();
        };
        (ns, f.name.as_str())
    } else {
        return oid.to_string();
    };
    let name = turso_pg_parser::quote_identifier(name);
    if regproc_oid(conn, &name).ok() == Some(oid) {
        return name;
    }
    // PostgreSQL qualifies an ambiguous name even when several overloads
    // belong to the same schema.
    format!("{}.{name}", turso_pg_parser::quote_identifier(namespace))
}
