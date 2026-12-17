//! Stored pg_type rows. The schema caches the same rows that SQL sees
//! through the catalog overlay. The built-in rows live in the executable.

use std::collections::HashMap;
use std::sync::Arc;

use turso_core::schema::{type_key::TypeKey, Schema};
use turso_core::{
    CatalogApply, CmdContext, DomainDefinition, Insn, LimboError, NamespaceId, ProgramBuilder,
    Result, Value,
};
use turso_pg_catalog::{CatalogTable, Oid, PgType};

use crate::catalog::{pg_type_oid, role_oid};
use crate::catalog_table::catalog;
use crate::catalog_writer::{CatalogWriter, Duplicates, RowRegs};
use crate::resolve::{Catalog, PgCatalog, TypeRow};
use crate::schema_state::{change_schema_state, emit_catalog_apply, schema_state};

#[derive(Debug, Clone, Default)]
pub(crate) struct TypeCatalog {
    rows: HashMap<Oid, PgType<String>>,
    names: HashMap<TypeKey, Oid>,
}

impl turso_core::dialect::TypeCatalog for TypeCatalog {
    fn type_id(&self, name: &str) -> Option<turso_core::ast::TypeId> {
        let key = TypeKey::parse(name);
        if key.namespace().is_some() {
            let oid = *self.names.get(&key)?;
            return matches!(self.rows.get(&oid)?.typtype, 'd' | 'e')
                .then_some(turso_core::ast::TypeId(oid));
        }
        crate::typing_hook::declared_type(name).map(|ty| ty.id)
    }

    fn enum_io(
        &self,
        id: turso_core::ast::TypeId,
        values: Arc<[turso_core::types::EnumValue]>,
    ) -> (turso_core::ExternalFunc, turso_core::types::TextOutput) {
        crate::pg_type::enums::bind(&self.rows[&id.0].as_ref(), values)
    }
}

pub(crate) fn by_oid(schema: &Schema, oid: i64) -> Option<PgType<&str>> {
    let oid = Oid::try_from(oid).ok()?;
    if let Some(row) = PgType::by_oid(oid) {
        return Some(*row);
    }
    Some(schema_state(schema)?.types.rows.get(&oid)?.as_ref())
}

pub(crate) fn by_key<'a>(schema: &'a Schema, key: &TypeKey) -> Option<PgType<&'a str>> {
    let types = &schema_state(schema)?.types;
    Some(types.rows.get(types.names.get(key)?)?.as_ref())
}

pub(crate) fn declared<'a>(schema: &'a Schema, name: &str) -> Option<PgType<&'a str>> {
    let key = TypeKey::parse(name);
    if key.namespace().is_some() {
        by_key(schema, &key)
    } else {
        by_oid(schema, pg_type_oid(key.name())?)
    }
}

pub(crate) fn column_oid(schema: &Schema, column: &turso_core::schema::Column) -> Option<Oid> {
    let element = declared(schema, &column.ty_str)?;
    if column.is_array() {
        (element.typarray != 0).then_some(element.typarray)
    } else {
        Some(element.oid)
    }
}

/// Resolve OIDs in the schema that owns the columns. This lookup also
/// works when no connection has a search path, as during schema load.
pub(crate) struct SchemaTypes<'a>(pub(crate) &'a Schema);

#[turso_macros::delegate(to = PgCatalog)]
impl Catalog for SchemaTypes<'_> {
    fn pg_type(&self, oid: i64) -> Option<TypeRow> {
        TypeRow::from_pg_type(&by_oid(self.0, oid)?)
    }

    fn pg_type_oid(&self, name: &str) -> Option<i64> {
        declared(self.0, name).map(|row| i64::from(row.oid))
    }

    fn format_type_name(&self, oid: i64) -> String {
        if let Some(name) = crate::pg_type::type_format_name(oid, None) {
            return name;
        }
        let row = by_oid(self.0, oid).expect("a declared column has a type");
        if row.typelem != 0 {
            return format!("{}[]", self.format_type_name(i64::from(row.typelem)));
        }
        turso_pg_parser::quote_identifier(row.typname)
    }
}

pub(crate) fn key(row: &PgType<&str>) -> TypeKey {
    TypeKey::new(NamespaceId::new(row.typnamespace), row.typname)
}

pub(crate) fn schema_state_query(schema: &Schema) -> Option<String> {
    schema
        .has_table(NamespaceId::ROOT, PgType::NAME)
        .then(|| "SELECT * FROM pg_type".to_owned())
}

impl TypeCatalog {
    pub(crate) fn new(rows: &[Vec<Value>]) -> Result<Self> {
        let mut types = Self::default();
        for row in rows {
            types.insert(row)?;
        }
        for row in types.rows.values() {
            let valid = match row.typtype {
                'd' | 'e' | 'c' => types.rows.get(&row.typarray).is_some_and(|a| {
                    a.typelem == row.oid && a.typnamespace == row.typnamespace && a.typtype == 'b'
                }),
                'b' => types
                    .rows
                    .get(&row.typelem)
                    .is_some_and(|t| t.typarray == row.oid && t.typtype != 'b'),
                _ => false,
            };
            if !valid {
                return Err(LimboError::Corrupt(format!(
                    "pg_type has a broken array link for {}",
                    row.oid
                )));
            }
        }
        Ok(types)
    }

    fn insert(&mut self, values: &[Value]) -> Result<()> {
        let row = decode(values)?;
        if row.typtype == 'e' && crate::pg_type::enums::procedures(&row.as_ref()).is_none() {
            return Err(LimboError::Corrupt(format!(
                "invalid enum procedures for type {}",
                row.oid
            )));
        }
        if i64::from(row.oid) < crate::classes::FIRST_NORMAL_OBJECT_ID
            || self.names.insert(key(&row.as_ref()), row.oid).is_some()
            || self.rows.insert(row.oid, row).is_some()
        {
            return Err(LimboError::Corrupt(
                "invalid or duplicate pg_type key".into(),
            ));
        }
        Ok(())
    }
}

/// Both the schema loader and the DDL instruction read the columns in
/// PostgreSQL catalog order. The oid is the rowid of the stored table.
fn decode(values: &[Value]) -> Result<PgType<String>> {
    let invalid = || LimboError::Corrupt(format!("invalid pg_type row: {values:?}"));
    if values.len() != PgType::COLUMN_TYPES.len() || !matches!(values[31], Value::Null) {
        return Err(invalid());
    }
    let int = |i: usize| values[i].as_int().ok_or_else(invalid);
    let oid = |i| Oid::try_from(int(i)?).map_err(|_| invalid());
    let flag = |i| match int(i)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid()),
    };
    let byte = |i| u8::try_from(int(i)?).map(char::from).map_err(|_| invalid());
    let text = |i: usize| match &values[i] {
        Value::Null => Ok(None),
        Value::Text(s) => Ok(Some(s.as_str().to_owned())),
        _ => Err(invalid()),
    };
    Ok(PgType {
        oid: oid(0)?,
        typname: text(1)?.ok_or_else(invalid)?,
        typnamespace: oid(2)?,
        typowner: oid(3)?,
        typlen: int(4)?.try_into().map_err(|_| invalid())?,
        typbyval: flag(5)?,
        typtype: byte(6)?,
        typcategory: byte(7)?,
        typispreferred: flag(8)?,
        typisdefined: flag(9)?,
        typdelim: byte(10)?,
        typrelid: oid(11)?,
        typsubscript: oid(12)?,
        typelem: oid(13)?,
        typarray: oid(14)?,
        typinput: oid(15)?,
        typoutput: oid(16)?,
        typreceive: oid(17)?,
        typsend: oid(18)?,
        typmodin: oid(19)?,
        typmodout: oid(20)?,
        typanalyze: oid(21)?,
        typalign: byte(22)?,
        typstorage: byte(23)?,
        typnotnull: flag(24)?,
        typbasetype: oid(25)?,
        typtypmod: int(26)?.try_into().map_err(|_| invalid())?,
        typndims: int(27)?.try_into().map_err(|_| invalid())?,
        typcollation: oid(28)?,
        typdefaultbin: text(29)?,
        typdefault: text(30)?,
        typacl: None,
    })
}

/// Allocate the array and its element together. pg_enum needs the element
/// oid before it can write the labels of a new enum.
pub(crate) fn emit_create(
    program: &mut ProgramBuilder,
    ctx: &CmdContext<'_>,
    name: &str,
    domain: Option<DomainDefinition<'_>>,
) -> Result<usize> {
    emit_pair(program, ctx, &TypeKey::parse(name), domain, None)
}

pub(crate) fn emit_relation(
    program: &mut ProgramBuilder,
    ctx: &CmdContext<'_>,
    namespace: NamespaceId,
    name: &str,
    relation: usize,
) -> Result<()> {
    emit_pair(
        program,
        ctx,
        &TypeKey::new(namespace, name),
        None,
        Some(relation),
    )?;
    Ok(())
}

fn emit_pair(
    program: &mut ProgramBuilder,
    ctx: &CmdContext<'_>,
    key: &TypeKey,
    domain: Option<DomainDefinition<'_>>,
    relation: Option<usize>,
) -> Result<usize> {
    let namespace = key.namespace().expect("a user type has a namespace");
    let owner = role_oid(ctx.connection.current_role()) as Oid;
    check_type_name(ctx.schema, key)?;
    let array_name = array_name(ctx.schema, namespace, key.name());
    let default = domain.and_then(|d| d.default).map(ToString::to_string);
    let mut element = PgType {
        oid: 0,
        typname: key.name(),
        typnamespace: namespace.as_u32(),
        typowner: owner,
        typlen: 4,
        typbyval: true,
        typtype: 'e',
        typcategory: 'E',
        typispreferred: false,
        typisdefined: true,
        typdelim: ',',
        typrelid: 0,
        typsubscript: 0,
        typelem: 0,
        typarray: 0,
        typinput: 3506,
        typoutput: 3507,
        typreceive: 3532,
        typsend: 3533,
        typmodin: 0,
        typmodout: 0,
        typanalyze: 0,
        typalign: 'i',
        typstorage: 'p',
        typnotnull: false,
        typbasetype: 0,
        typtypmod: -1,
        typndims: 0,
        typcollation: 0,
        typdefaultbin: None,
        typdefault: None,
        typacl: None,
    };
    if relation.is_some() {
        let record = PgType::by_oid(2249).expect("record has a built-in row");
        element = PgType {
            typlen: -1,
            typbyval: false,
            typtype: 'c',
            typcategory: 'C',
            typinput: record.typinput,
            typoutput: record.typoutput,
            typreceive: record.typreceive,
            typsend: record.typsend,
            typalign: 'd',
            typstorage: 'x',
            ..element
        };
    } else if let Some(domain) = domain {
        let base = declared(ctx.schema, domain.base).ok_or_else(|| missing(domain.base))?;
        element = PgType {
            typlen: base.typlen,
            typbyval: base.typbyval,
            typtype: 'd',
            typcategory: base.typcategory,
            typdelim: base.typdelim,
            typinput: 2597,
            typoutput: base.typoutput,
            typreceive: 2598,
            typsend: base.typsend,
            typalign: base.typalign,
            typstorage: base.typstorage,
            typnotnull: domain.not_null,
            typbasetype: base.oid,
            typcollation: base.typcollation,
            typdefault: default.as_deref().or(base.typdefault),
            ..element
        };
    }
    // All arrays have the same access and I/O functions. Use the
    // catalog's int4[] row for those fields.
    let array = PgType {
        oid: 0,
        typname: array_name.as_str(),
        typnamespace: element.typnamespace,
        typowner: owner,
        typelem: 0,
        typalign: if element.typalign == 'd' { 'd' } else { 'i' },
        typcollation: element.typcollation,
        ..*PgType::by_oid(1007).expect("int4[] has a built-in row")
    };
    let writer = open_writer(program, ctx.schema)?;
    let array_regs = writer.alloc_row_with_oid(program, ctx)?;
    let element_regs = writer.alloc_row_with_oid(program, ctx)?;
    emit_row(
        program,
        &writer,
        element_regs,
        element,
        14,
        array_regs.rowid,
        relation,
    );
    emit_row(
        program,
        &writer,
        array_regs,
        array,
        13,
        element_regs.rowid,
        None,
    );
    Ok(element_regs.rowid)
}

fn array_name(schema: &Schema, namespace: NamespaceId, name: &str) -> String {
    let initial = format!("_{name}");
    let mut array_name =
        turso_pg_parser::translator::clip_to_identifier_length(&initial).to_owned();
    let mut suffix = 0;
    while by_key(schema, &TypeKey::new(namespace, &array_name)).is_some() || array_name == name {
        suffix += 1;
        array_name =
            turso_pg_parser::translator::make_object_name("", Some(name), &suffix.to_string());
    }
    array_name
}

fn open_writer(program: &mut ProgramBuilder, schema: &Schema) -> Result<CatalogWriter> {
    CatalogWriter::open(program, schema, catalog::<PgType>())?
        .ok_or_else(|| LimboError::Corrupt("the database has no pg_type".into()))
}

fn emit_row(
    program: &mut ProgramBuilder,
    writer: &CatalogWriter,
    row: RowRegs,
    ty: PgType<&str>,
    link: usize,
    other: usize,
    relation: Option<usize>,
) {
    program.emit_string8(ty.typname.to_string(), row.column(1));
    let fields = [
        ty.typnamespace as i64,
        ty.typowner as i64,
        ty.typlen as i64,
        ty.typbyval as i64,
        ty.typtype as i64,
        ty.typcategory as i64,
        ty.typispreferred as i64,
        ty.typisdefined as i64,
        ty.typdelim as i64,
        ty.typrelid as i64,
        ty.typsubscript as i64,
        ty.typelem as i64,
        ty.typarray as i64,
        ty.typinput as i64,
        ty.typoutput as i64,
        ty.typreceive as i64,
        ty.typsend as i64,
        ty.typmodin as i64,
        ty.typmodout as i64,
        ty.typanalyze as i64,
        ty.typalign as i64,
        ty.typstorage as i64,
        ty.typnotnull as i64,
        ty.typbasetype as i64,
        ty.typtypmod as i64,
        ty.typndims as i64,
        ty.typcollation as i64,
    ];
    for (i, value) in fields.into_iter().enumerate() {
        let dest = row.column(2 + i);
        if i + 2 == link {
            program.emit_insn(Insn::Copy {
                src_reg: other,
                dst_reg: dest,
                extra_amount: 0,
            });
        } else {
            program.emit_int(value, dest);
        }
    }
    if let Some(src_reg) = relation {
        program.emit_insn(Insn::Copy {
            src_reg,
            dst_reg: row.column(11),
            extra_amount: 0,
        });
    }
    if let Some(default) = ty.typdefault {
        program.emit_string8(default.to_string(), row.column(30));
    }
    writer.insert(program, &row);
    publish(program, row);
}

fn publish(program: &mut ProgramBuilder, row: RowRegs) {
    let regs = std::iter::once(row.rowid)
        .chain(row.column(1)..row.column(PgType::COLUMN_TYPES.len()))
        .collect();
    emit_catalog_apply(program, Change::Create, regs);
}

pub(crate) fn missing(name: &str) -> LimboError {
    LimboError::Corrupt(format!("no pg_type row for {name}"))
}

pub(crate) fn emit_drop(program: &mut ProgramBuilder, schema: &Schema, name: &str) -> Result<()> {
    let ty = by_key(schema, &TypeKey::parse(name)).ok_or_else(|| missing(name))?;
    drop_pair(program, schema, ty)
}

pub(crate) fn drop_pair(
    program: &mut ProgramBuilder,
    schema: &Schema,
    ty: PgType<&str>,
) -> Result<()> {
    if ty.typtype == 'e' {
        crate::enum_labels::emit_delete_enum_labels(program, schema, i64::from(ty.oid))?;
    }
    let writer = open_writer(program, schema)?;
    for oid in [ty.typarray, ty.oid] {
        let reg = program.alloc_register();
        program.emit_int(i64::from(oid), reg);
        let row = writer.seek_row(program, reg, format!("missing pg_type oid {oid}"));
        writer.delete(program, &row);
        emit_catalog_apply(program, Change::Drop(oid), vec![]);
    }
    Ok(())
}

#[derive(Debug)]
enum Change {
    Create,
    Drop(Oid),
}

impl CatalogApply for Change {
    fn apply(&self, schema: &mut Schema, values: &[Value]) -> Result<()> {
        change_schema_state(schema, |state| {
            let types = Arc::make_mut(&mut state.types);
            match *self {
                Self::Create => types.insert(values),
                Self::Drop(oid) => {
                    let row = types
                        .rows
                        .remove(&oid)
                        .ok_or_else(|| missing(&oid.to_string()))?;
                    types.names.remove(&key(&row.as_ref()));
                    Ok(())
                }
            }
        })?;
        if let Some(state) = schema_state(schema) {
            let types = state.types.clone();
            if let Self::Drop(oid) = *self {
                schema.remove_catalog_type(turso_core::ast::TypeId(oid));
            }
            schema.set_type_catalog(types);
        }
        Ok(())
    }
}

pub(crate) fn relation_type<'a>(
    schema: &'a Schema,
    class: &crate::classes::RelationClass,
) -> Option<PgType<&'a str>> {
    if class.oid < crate::classes::FIRST_NORMAL_OBJECT_ID {
        let oid = turso_pg_catalog::PgClass::by_oid(class.oid as Oid)?.reltype;
        return by_oid(schema, i64::from(oid));
    }
    let row = by_key(schema, &TypeKey::new(class.relnamespace, &class.relname))?;
    (i64::from(row.typrelid) == class.oid).then_some(row)
}

pub(crate) enum Alter<'a> {
    Rename(&'a str),
    Owner(i64),
}

/// A table's row type and its array keep their OIDs across a rename or
/// a change of owner. Update the same rows so existing references survive.
pub(crate) fn alter_relation(
    program: &mut ProgramBuilder,
    schema: &Schema,
    class: &crate::classes::RelationClass,
    alter: Alter<'_>,
) -> Result<()> {
    let Some(ty) = relation_type(schema, class) else {
        return Ok(());
    };
    if let Alter::Rename(name) = alter {
        check_type_name(schema, &TypeKey::new(class.relnamespace, name))?;
    }
    let writer = open_writer(program, schema)?;
    for oid in [ty.typarray, ty.oid] {
        let reg = program.alloc_register();
        program.emit_int(i64::from(oid), reg);
        let row = writer.seek_row(program, reg, format!("missing pg_type oid {oid}"));
        match alter {
            Alter::Rename(name) => {
                let new = if oid == ty.typarray {
                    array_name(schema, class.relnamespace, name)
                } else {
                    name.to_string()
                };
                writer.update(program, &row, &[1], Duplicates::Refuse, |program| {
                    program.emit_string8(new, row.column(1))
                });
            }
            Alter::Owner(owner) => {
                writer.update(program, &row, &[3], Duplicates::Refuse, |program| {
                    program.emit_int(owner, row.column(3))
                })
            }
        }
        emit_catalog_apply(program, Change::Drop(oid), vec![]);
        publish(program, row);
    }
    Ok(())
}

fn check_type_name(schema: &Schema, key: &TypeKey) -> Result<()> {
    if let Some(conflict) = by_key(schema, key) {
        if conflict.typelem == 0 {
            return Err(crate::error::sqlstate_error(
                turso_pg_parser::sqlstate::SQLSTATE_DUPLICATE_OBJECT,
                format!("type \"{}\" already exists", key.name()),
                None,
            ));
        }
        // FIXME(pg-catalog): PostgreSQL moves a conflicting generated
        // array name aside. This needs a catalog update on the array row.
        return Err(crate::error::not_supported(
            "renaming an existing array type".to_owned(),
        ));
    }
    Ok(())
}
