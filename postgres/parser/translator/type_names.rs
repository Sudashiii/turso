//! How the translator reads the name of a type.

use super::{check_array_dimensions, type_name_integer_typmods, PostgreSQLTranslator};
use crate::names::{
    extract_key_columns, is_default_schema, is_mangled_name, is_pg_catalog, object_name,
};
use crate::ParseError;
use std::cell::RefCell;
use std::collections::BTreeMap;
use turso_ast as ast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeResolution {
    /// A type that exists.
    Existing { dimensions: usize },
    /// A type that the statement makes.
    Created,
    /// A type that the statement drops, which may not exist.
    Dropped,
    /// The type that a cast names, written with `dimensions` array brackets.
    CastTarget { dimensions: usize },
}

/// Gives the key of the user type that `schema.name` means, or None.
type TypeResolver =
    Box<dyn Fn(Option<&str>, &str, TypeResolution) -> Result<Option<String>, ParseError>>;

/// What the translator keeps to name the types of a statement by key.
#[derive(Default)]
pub(super) struct TypeNaming {
    resolver: Option<TypeResolver>,
    splices: RefCell<BTreeMap<usize, String>>,
    written_keys: RefCell<BTreeMap<usize, String>>,
    source: Option<String>,
}

/// A type name that the statement wrote, read once.
pub(super) struct WrittenType {
    base: String,
    dimensions: u32,
}

impl WrittenType {
    pub(super) fn base(&self) -> &str {
        &self.base
    }

    pub(super) fn dimensions(&self) -> u32 {
        self.dimensions
    }

    /// The name with a `[]` for each dimension.
    pub(super) fn sql_name(&self) -> String {
        format!("{}{}", self.base, "[]".repeat(self.dimensions as usize))
    }
}

impl PostgreSQLTranslator {
    /// Replaces the name of each user type by the key that `resolve` gives.
    pub fn with_type_resolver(
        mut self,
        resolve: impl Fn(Option<&str>, &str, TypeResolution) -> Result<Option<String>, ParseError>
            + 'static,
    ) -> Self {
        self.type_naming.resolver = Some(Box::new(resolve));
        self
    }

    /// Reads the names of types from `sql`, so that a long key is read whole.
    pub fn with_source_text(mut self, sql: &str) -> Self {
        self.type_naming.source = Some(sql.to_string());
        self
    }

    /// The byte offsets of the replaced names with their keys, last first.
    pub fn type_name_splices(&self) -> Vec<(usize, String)> {
        last_first(&self.type_naming.splices)
    }

    /// The byte offsets of the keys that the text of the statement has, with
    /// the keys, last first.
    pub fn written_type_keys(&self) -> Vec<(usize, String)> {
        last_first(&self.type_naming.written_keys)
    }

    pub(super) fn read_type_name(
        &self,
        type_name: &pg_query::protobuf::TypeName,
    ) -> Result<WrittenType, ParseError> {
        self.read_type_name_as(
            type_name,
            TypeResolution::Existing {
                dimensions: type_name.array_bounds.len(),
            },
        )
    }

    pub(super) fn read_type_name_as(
        &self,
        type_name: &pg_query::protobuf::TypeName,
        resolution: TypeResolution,
    ) -> Result<WrittenType, ParseError> {
        let location = usize::try_from(type_name.location).ok();
        let dimensions = type_name.array_bounds.len();
        let base = match self.resolve(&type_name.names, location, resolution)? {
            Some(key) => key,
            None => {
                let name = object_name(&type_name.names, is_default_schema, "type")?;
                let name = self.whole_key(name, location);
                self.note_written_key(&name, location);
                check_type_is_supported(&name, dimensions)?;
                name
            }
        };
        let written = WrittenType {
            base,
            dimensions: dimensions as u32,
        };
        if !type_name.typmods.is_empty() {
            let modifiers = type_name_integer_typmods(type_name)?;
            self.check_type_modifiers(&written.sql_name(), &modifiers)?;
        }
        Ok(written)
    }

    pub(super) fn column_type_name(
        &self,
        col_def: &pg_query::protobuf::ColumnDef,
    ) -> Result<String, ParseError> {
        let type_name = col_def
            .type_name
            .as_ref()
            .ok_or_else(|| ParseError::internal_error("column missing type"))?;
        Ok(self.read_type_name(type_name)?.sql_name())
    }

    /// The offset of the name of the type that CREATE TYPE, CREATE DOMAIN or
    /// ALTER TYPE makes or changes.
    pub(super) fn statement_target_location(&self) -> Option<usize> {
        crate::type_statement_target_location(self.type_naming.source.as_ref()?)
    }

    /// The name of a type that a statement makes, changes or drops.
    pub(super) fn type_target_name(
        &self,
        names: &[pg_query::protobuf::Node],
        location: Option<usize>,
        resolution: TypeResolution,
    ) -> Result<String, ParseError> {
        match self.resolve(names, location, resolution)? {
            Some(key) => Ok(key),
            None => {
                let name = object_name(names, is_default_schema, "type")?;
                Ok(self.whole_key(name, location))
            }
        }
    }

    fn resolve(
        &self,
        names: &[pg_query::protobuf::Node],
        location: Option<usize>,
        resolution: TypeResolution,
    ) -> Result<Option<String>, ParseError> {
        let Some(resolver) = &self.type_naming.resolver else {
            return Ok(None);
        };
        let names = extract_key_columns(names)?;
        let (schema, name) = match names.as_slice() {
            [name] => (None, name),
            [schema, name] => (Some(schema.as_str()), name),
            _ => return Ok(None),
        };
        if schema.is_some_and(is_pg_catalog) && matches!(resolution, TypeResolution::Dropped) {
            return Ok(None);
        }
        let key = resolver(schema, name, resolution)?;
        if let (Some(key), Some(location)) = (&key, location) {
            self.type_naming
                .splices
                .borrow_mut()
                .insert(location, key.clone());
        }
        Ok(key)
    }

    fn note_written_key(&self, name: &str, location: Option<usize>) {
        if let (true, Some(location)) = (is_mangled_name(name), location) {
            self.type_naming
                .written_keys
                .borrow_mut()
                .insert(location, name.to_string());
        }
    }

    /// `name` read whole from the text when pg_query cut it.
    fn whole_key(&self, name: String, location: Option<usize>) -> String {
        match (&self.type_naming.source, location) {
            (Some(source), Some(location)) if is_mangled_name(&name) => {
                crate::name_at_location(source, location).unwrap_or(name)
            }
            _ => name,
        }
    }
}

fn last_first(offsets: &RefCell<BTreeMap<usize, String>>) -> Vec<(usize, String)> {
    offsets
        .borrow()
        .iter()
        .rev()
        .map(|(location, key)| (*location, key.clone()))
        .collect()
}

/// Casts and columns accept the same length and precision modifiers.
pub(super) fn takes_modifier_in_cast(written: &WrittenType) -> bool {
    crate::builtin_type(written.base()).is_some_and(|row| {
        matches!(
            row.typmodin_function(),
            Some("varchartypmodin" | "bpchartypmodin" | "numerictypmodin")
        )
    })
}

/// Use the column mapping for casts too, including directly named arrays.
pub(super) fn cast_target_type(written: &WrittenType) -> Result<ast::Type, ParseError> {
    let name = written.sql_name();
    let mapping = super::map_pg_type(&name, &[])
        .ok_or_else(|| ParseError::not_supported(format!("casts of type {name}")))?;
    check_array_dimensions(mapping.array_dimensions)?;
    Ok(ast::Type {
        name: if mapping.type_name == "TEXT" && mapping.array_dimensions == 0 {
            "text".to_owned()
        } else {
            mapping.type_name
        },
        size: None,
        array_dimensions: mapping.array_dimensions,
    })
}

/// Core cannot order arrays of date, time, interval or numeric values.
pub(super) fn check_type_is_supported(
    name: &str,
    array_dimensions: usize,
) -> Result<(), ParseError> {
    let Some(row) = crate::builtin_type(&name.to_ascii_lowercase()) else {
        return Ok(());
    };
    let element = row.array_element().unwrap_or(row);
    let array = array_dimensions > 0 || element.oid != row.oid;
    if element.typname == "timetz"
        || (array && (matches!(element.typcategory, 'D' | 'T') || element.typname == "numeric"))
    {
        return Err(ParseError::not_supported(format!(
            "type \"{name}{}\"",
            "[]".repeat(array_dimensions)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG_NAME: &str = "a_type_whose_name_has_sixty_two_characters_in_total_aaaaaaaa";

    fn resolver_of_s_color(
        schema: Option<&str>,
        name: &str,
        resolution: TypeResolution,
    ) -> Result<Option<String>, ParseError> {
        Ok(match (schema, name) {
            (None | Some("s"), "color") => Some("__turso_ns2_color".to_string()),
            (Some("s"), LONG_NAME) if resolution == TypeResolution::Created => {
                Some(format!("__turso_ns2_{LONG_NAME}"))
            }
            _ => None,
        })
    }

    fn translate_with(
        sql: &str,
        translator: PostgreSQLTranslator,
    ) -> (ast::Stmt, Vec<(usize, String)>) {
        let parsed = crate::parse(sql).unwrap();
        let translator = translator.with_source_text(sql);
        let stmt = translator.translate(&parsed).unwrap();
        (stmt, translator.type_name_splices())
    }

    fn column_type(stmt: &ast::Stmt, index: usize) -> String {
        let ast::Stmt::CreateTable {
            body: ast::CreateTableBody::ColumnsAndConstraints { columns, .. },
            ..
        } = stmt
        else {
            panic!("not a CREATE TABLE: {stmt:?}");
        };
        columns[index].col_type.as_ref().unwrap().name.clone()
    }

    #[test]
    fn a_column_type_is_the_key_that_the_resolver_gives() {
        let sql = "CREATE TABLE t (a s.color, b color, c int)";
        let translator = PostgreSQLTranslator::new().with_type_resolver(resolver_of_s_color);
        let (stmt, splices) = translate_with(sql, translator);
        assert_eq!(column_type(&stmt, 0), "__turso_ns2_color");
        assert_eq!(column_type(&stmt, 1), "__turso_ns2_color");
        assert_eq!(column_type(&stmt, 2), "int4");
        assert_eq!(
            splices,
            [
                (
                    sql.find("color, c").unwrap(),
                    "__turso_ns2_color".to_string()
                ),
                (
                    sql.find("s.color").unwrap(),
                    "__turso_ns2_color".to_string()
                ),
            ]
        );
    }

    #[test]
    fn a_name_that_the_resolver_does_not_know_keeps_its_name_and_has_no_splice() {
        let translator = PostgreSQLTranslator::new().with_type_resolver(resolver_of_s_color);
        let (stmt, splices) = translate_with("CREATE TABLE t (a text, b varchar(5))", translator);
        assert_eq!(column_type(&stmt, 0), "TEXT");
        assert!(splices.is_empty());
    }

    #[test]
    fn a_cast_is_read_once_and_has_one_splice() {
        let sql = "SELECT 1::s.color, 2::color[]";
        let translator = PostgreSQLTranslator::new().with_type_resolver(resolver_of_s_color);
        let (_, splices) = translate_with(sql, translator);
        assert_eq!(splices.len(), 2);
        assert!(splices.iter().all(|(_, key)| key == "__turso_ns2_color"));
    }

    #[test]
    fn the_name_that_create_type_makes_is_spliced_with_its_key() {
        let sql = "-- a comment\nCREATE TYPE s.color AS ENUM ('a')";
        let translator = PostgreSQLTranslator::new().with_type_resolver(resolver_of_s_color);
        let (stmt, splices) = translate_with(sql, translator);
        let ast::Stmt::CreateType { type_name, .. } = stmt else {
            panic!("not a CREATE TYPE");
        };
        assert_eq!(type_name, "__turso_ns2_color");
        assert_eq!(
            splices,
            [(
                sql.find("s.color").unwrap(),
                "__turso_ns2_color".to_string()
            )]
        );
    }

    #[test]
    fn a_name_that_is_not_after_the_two_first_words_has_no_target_location() {
        assert_eq!(
            crate::type_statement_target_location("CREATE TABLE t (a int)"),
            None
        );
        assert_eq!(crate::type_statement_target_location("SELECT 1"), None);
        assert_eq!(
            crate::type_statement_target_location("ALTER TYPE s.color ADD VALUE 'x'"),
            Some(11)
        );
    }

    #[test]
    fn a_key_that_pg_query_cut_is_read_whole_from_the_text() {
        let key = format!("__turso_ns2_{LONG_NAME}");
        assert!(key.len() > 63);
        let sql = format!("CREATE TABLE t (c {key})");
        let (stmt, splices) = translate_with(&sql, PostgreSQLTranslator::new());
        assert_eq!(column_type(&stmt, 0), key);
        assert!(splices.is_empty());
    }

    #[test]
    fn a_created_key_longer_than_the_limit_is_read_whole_when_the_statement_is_translated_again() {
        let key = format!("__turso_ns2_{LONG_NAME}");
        let sql = format!("CREATE TYPE {key} AS ENUM ('a')");
        let (stmt, _) = translate_with(&sql, PostgreSQLTranslator::new());
        let ast::Stmt::CreateType { type_name, .. } = stmt else {
            panic!("not a CREATE TYPE");
        };
        assert_eq!(type_name, key);
    }

    #[test]
    fn a_key_is_not_read_as_an_array_name() {
        let mapping = crate::translator::map_pg_type("__turso_ns2_color", &[]).unwrap();
        assert_eq!(mapping.type_name, "__turso_ns2_color");
        assert_eq!(mapping.array_dimensions, 0);
        let array = crate::translator::map_pg_type("_int4", &[]).unwrap();
        assert_eq!(array.array_dimensions, 1);
        let keys = crate::translator::map_pg_type("__turso_ns2_color[][]", &[]).unwrap();
        assert_eq!(keys.type_name, "__turso_ns2_color");
        assert_eq!(keys.array_dimensions, 2);
    }
}
