//! The btree operator classes of pg_opclass that PostgreSQL gives the key
//! columns of an index.

use crate::resolve::{
    get_element_type, is_preferred_type, type_category, CastMethod, Catalog, TypeKind, ANYARRAYOID,
    ANYENUMOID, INVALID_OID,
};
use turso_pg_catalog::{PgOpclass, PG_OPCLASS};
use turso_pg_typing::Coercion;

/// The default btree operator class of the type with the oid `ty`, or None
/// when PostgreSQL has no such class. `ty` has no domain at the top, and
/// its kind comes from pg_type. As in GetDefaultOpClass
/// (indexcmds.c), a class for exactly `ty` wins. Else the result is the one
/// class whose input type `ty` is binary coercible to, and a class for a
/// preferred type of the category of `ty` wins over the others.
pub(crate) fn default_btree_class(catalog: &dyn Catalog, ty: i64) -> Option<&'static PgOpclass> {
    let defaults = PG_OPCLASS
        .iter()
        .filter(|class| class.opcmethod == BTREE && class.opcdefault);
    if let Some(exact) = defaults
        .clone()
        .find(|class| i64::from(class.opcintype) == ty)
    {
        return Some(exact);
    }
    let category = type_category(catalog, ty).expect("a key type has a pg_type row");
    let compatible =
        defaults.filter(|class| is_binary_coercible(catalog, ty, i64::from(class.opcintype)));
    let mut preferred = compatible
        .clone()
        .filter(|class| {
            is_preferred_type(catalog, category, i64::from(class.opcintype))
                .expect("an operator class has an input type")
        })
        .peekable();
    if preferred.peek().is_some() {
        return only(preferred);
    }
    only(compatible)
}

/// The one item of `items`, or None when it has none or more than one.
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// Whether a value of the type `ty` is a value of the type `target` without a
/// conversion (IsBinaryCoercible in parse_coerce.c). `ty` has no domain at
/// the top.
fn is_binary_coercible(catalog: &dyn Catalog, ty: i64, target: i64) -> bool {
    ty == target
        // PostgreSQL's type_is_array, which is also true for int2vector.
        || (target == ANYARRAYOID && get_element_type(catalog, ty) != INVALID_OID)
        || (target == ANYENUMOID && catalog.pg_type(ty).is_some_and(|row| row.kind == TypeKind::Enum))
        || catalog.pg_cast(ty, target).is_some_and(|cast| {
            cast.method == CastMethod::Binary && cast.context == Coercion::Implicit
        })
}

/// The oid of the pg_am row of btree.
const BTREE: u32 = 403;
