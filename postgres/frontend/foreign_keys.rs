//! How PostgreSQL compares the type of each column of a foreign key with the
//! type of the column that it references. PostgreSQL decides this when it
//! adds the key (ATAddForeignKeyConstraint in tablecmds.c), and refuses the
//! key when it cannot compare the two types.

use crate::error::{default_fk_constraint_name, sqlstate_error};
use crate::operator_classes::default_btree_class;
use crate::resolve::{can_coerce_type, catalog::get_base_type, Catalog, ANYARRAYOID, ANYENUMOID};
use crate::type_catalog::{column_oid, SchemaTypes};
use turso_core::dialect::ForeignKeyComparison;
use turso_core::schema::{BTreeTable, Column, ForeignKey, Schema};
use turso_core::Result;
use turso_pg_catalog::{PgType, PG_AMOP};
use turso_pg_parser::sqlstate::SQLSTATE_DATATYPE_MISMATCH;
use turso_pg_typing::Coercion;

/// Fails as PostgreSQL does when a column of the foreign key `fk` of the
/// table `child` has a type that PostgreSQL cannot compare with the type of
/// the column of `parent` that it references. The error names the first pair
/// of columns that fails.
pub(crate) fn check_foreign_key_column_types(
    schema: &Schema,
    fk: &ForeignKey,
    child: &BTreeTable,
    parent: &BTreeTable,
) -> Result<()> {
    // None when the primary key of a new table names a column that the table
    // does not have: a later check of the table reports that.
    let Some(referenced_columns) = crate::catalog::referenced_columns(fk, Some(parent))
        .into_iter()
        .map(|name| parent.get_column(name).map(|(_, column)| column))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(());
    };
    turso_core::turso_assert!(
        referenced_columns.len() == fk.child_columns.len(),
        "check_foreign_key_target refuses a key whose column counts differ"
    );
    for (child_column, referenced) in fk.child_columns.iter().zip(referenced_columns) {
        let (_, referencing) = child
            .get_column(child_column)
            .expect("core checks that the columns of a foreign key exist");
        let (Some(child_oid), Some(parent_oid)) = (
            column_oid(schema, referencing),
            column_oid(schema, referenced),
        ) else {
            return Err(crate::error::not_supported(
                "a foreign key without declared column types",
            ));
        };
        let catalog = SchemaTypes(schema);
        if key_comparison(&catalog, child_oid, parent_oid).is_some() {
            continue;
        }
        let table = turso_core::namespace::demangle_name(true, child.name.as_str()).1;
        let constraint = fk
            .constraint_name
            .clone()
            .unwrap_or_else(|| default_fk_constraint_name(table, &fk.child_columns));
        return Err(sqlstate_error(
            SQLSTATE_DATATYPE_MISMATCH,
            format!("foreign key constraint \"{constraint}\" cannot be implemented"),
            Some(format!(
                "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table are of incompatible types: {} and {}.",
                referencing.name,
                referenced.name,
                catalog.format_type_name(child_oid.into()),
                catalog.format_type_name(parent_oid.into()),
            )),
        ));
    }
    Ok(())
}

/// The comparison selected when the key was checked.
pub(crate) fn foreign_key_comparison(
    schema: &Schema,
    child: &Column,
    parent: &Column,
) -> ForeignKeyComparison {
    let (Some(child), Some(parent)) = (column_oid(schema, child), column_oid(schema, parent))
    else {
        return ForeignKeyComparison::StoredValues;
    };
    key_comparison(&SchemaTypes(schema), child, parent)
        .unwrap_or(ForeignKeyComparison::StoredValues)
}

/// How PostgreSQL compares the values of the referencing column with the
/// values of the referenced column, or None when it refuses the pair.
/// PostgreSQL takes the operator class of the unique index of the referenced
/// column (pg_opclass) and accepts the pair in two cases:
/// - The family of the class has `=` with the input type of the class on
///   the left and the base type of the referencing column on the right, and
///   `=` with that base type on both sides (pg_amop). PostgreSQL compares the
///   two values with that operator.
/// - Both columns cast implicitly to the input type of the class. PostgreSQL
///   casts the referencing value to that type, and compares with the `=` of
///   the class. A cast that changes no value, to the input type of the class
///   of the referencing type itself, compares the stored values: varchar
///   with text.
///
/// FIXME(pg-opclass): This code assumes that the index of the referenced
/// column has the default btree operator class of the column type. An index
/// that records its classes (pg_index.indclass) replaces this.
///
/// FIXME(pg-catalog): The cross-type `=` of the families of the catalog
/// compares two values that tursopg stores alike: the integers, float4 with
/// float8, name with text, and timestamp with timestamptz. Only date with
/// timestamp or timestamptz is stored differently, and converts (see
/// `foreign_key_conversion`). Index searches that compare two types through
/// the support functions of pg_amproc replace this.
fn key_comparison(catalog: &dyn Catalog, child: u32, parent: u32) -> Option<ForeignKeyComparison> {
    let child = i64::from(child);
    let parent = i64::from(parent);
    let referencing = get_base_type(catalog, child).expect("the child type is in pg_type");
    let referenced = get_base_type(catalog, parent).expect("the parent type is in pg_type");
    // A unique key of a type with no default btree class, such as json, can
    // exist in a table that an older version of tursopg stored. Nothing tells
    // how PostgreSQL compares it, so tursopg accepts the pair, as it did
    // before this check.
    let Some(class) = default_btree_class(catalog, referenced) else {
        return Some(ForeignKeyComparison::StoredValues);
    };
    let (family, input) = (class.opcfamily, i64::from(class.opcintype));

    if has_equality(family, input, referencing) && has_equality(family, referencing, referencing) {
        return Some(
            match crate::pg_type::foreign_key_conversion(referencing, referenced) {
                Some(conversion) => ForeignKeyComparison::Converted(conversion),
                None => ForeignKeyComparison::StoredValues,
            },
        );
    }

    // Polymorphic arguments must agree on the declared type. In
    // particular, a domain over an enum cannot stand for anyenum.
    if !can_coerce_type(
        catalog,
        &[parent, child],
        &[input, input],
        Coercion::Implicit,
    )
    .expect("both columns and the operator class have catalog types")
    {
        return None;
    }

    let referencing_class = default_btree_class(catalog, referencing);

    if referencing_class.is_some_and(|referencing_class| referencing_class.oid == class.oid) {
        return Some(ForeignKeyComparison::StoredValues);
    }

    // anyenum and anyarray cast only a value of the same type, whose class
    // is the class of the referenced column.
    turso_core::turso_assert!(
        input != ANYENUMOID && input != ANYARRAYOID,
        "a value cast to a pseudo-type has the class of the referenced column"
    );
    let to = PgType::by_oid(class.opcintype)
        .expect("the input type of an operator class has a pg_type row")
        .typname;

    Some(ForeignKeyComparison::CastChild { to })
}

/// Whether the btree operator family `family` has an equality operator with
/// the operand types `left` and `right` (get_opfamily_member in lsyscache.c).
fn has_equality(family: u32, left: i64, right: i64) -> bool {
    PG_AMOP.iter().any(|row| {
        row.amopfamily == family
            && i64::from(row.amoplefttype) == left
            && i64::from(row.amoprighttype) == right
            && row.amopstrategy == BT_EQUAL_STRATEGY
    })
}

/// BTEqualStrategyNumber of stratnum.h.
const BT_EQUAL_STRATEGY: i16 = 3;
