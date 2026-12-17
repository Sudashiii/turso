//! The functions of PostgreSQL's `pg_proc` that the frontend has.
//!
//! A function works in one of two ways. The resolver chooses the row of
//! `pg_proc` of each call, and the frontend runs the function named by the
//! `prosrc` of that row (`RESOLVED_SOURCES`). This is how every function
//! must work. The other way is a function that is found by its name, and
//! whose arguments are cast by rules of `function_choice.rs` that guess what
//! PostgreSQL would choose (`LEGACY_FUNCTIONS`). These functions are waiting
//! to be moved to the first way, and no function is added to them.
//!
//! Implement a new function under its pg_proc.prosrc and resolve it by name.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use turso_pg_catalog::{PgProc, PG_CAST, PG_PROC};

/// The functions visible through pg_proc. Cast functions must be visible
/// even when they have no independent SQL implementation.
pub(crate) static PROCS: LazyLock<Vec<&PgProc>> = LazyLock::new(|| {
    let casts: HashSet<_> = PG_CAST.iter().map(|row| row.castfunc).collect();
    PG_PROC
        .iter()
        .filter(|row| {
            casts.contains(&row.oid)
                || NATIVE_SOURCES.contains(&row.prosrc)
                || RESOLVED_SOURCES.contains(&implementation(row))
                || crate::proc_functions::proc_function(row.prosrc).is_some()
                || ENGINE_FUNCTIONS.contains(&row.proname)
        })
        .collect()
});

/// FIXME(pg-catalog): PostgreSQL implements date_part(text,date) and the
/// three interval additions as SQL bodies. Until the frontend executes
/// prosqlbody, use their native equivalents. The two timestamp subtraction
/// functions share prosrc but use separate native names in the frontend.
pub(crate) fn implementation(row: &PgProc) -> &'static str {
    match row.oid {
        1384 => "date_part_date",
        1188 | 2546 | 2548 | 2549 => row.proname,
        _ => row.prosrc,
    }
}

/// SQL names whose implementations are still selected by the engine.
const ENGINE_FUNCTIONS: &[&str] = &[
    "abbrev",
    "abs",
    "avg",
    "broadcast",
    "byteacat",
    "bytealike",
    "byteanlike",
    "cardinality",
    "count",
    "family",
    "format_type",
    "host",
    "hostmask",
    "inet_merge",
    "inet_same_family",
    "length",
    "lower",
    "masklen",
    "max",
    "min",
    "netmask",
    "network",
    "now",
    "pg_get_constraintdef",
    "pg_is_in_recovery",
    "pg_partition_ancestors",
    "quote_ident",
    "set_masklen",
    "stddev",
    "string_agg",
    "substr",
    "sum",
    "upper",
];

/// The `prosrc` of the functions that the frontend implements itself, where
/// the SQLite function of the same name differs from PostgreSQL's. The
/// others run the SQLite functions of core.
const NATIVE_SOURCES: &[&str] = &[
    "drandom",
    "text_concat",
    "text_concat_ws",
    "text_format",
    "text_format_nv",
    "array_to_text",
    "array_to_text_null",
];

/// The `prosrc` of the functions that the frontend implements under that
/// name, and that the resolver chooses the row of.
const RESOLVED_SOURCES: &[&str] = &[
    "timestamp_trunc",
    "timestamptz_trunc",
    "timestamptz_trunc_zone",
    "interval_trunc",
    "timestamptz_at_local",
    "timestamp_at_local",
    "timetz_at_local",
    "timestamp_zone",
    "timestamptz_zone",
    "timestamp_izone",
    "timestamptz_izone",
    "timetz_zone",
    "timetz_izone",
    "date_finite",
    "timestamp_finite",
    "interval_finite",
    "make_timestamp",
    "make_timestamptz",
    "make_timestamptz_at_timezone",
    "timestamptz_part",
    "interval_part",
    "timetz_part",
    "date_part_date",
    "time_part",
    "timestamp_part",
    "extract_date",
    "extract_time",
    "extract_timetz",
    "extract_timestamp",
    "extract_timestamptz",
    "extract_interval",
    "interval_um",
    "interval_pl",
    "interval_mi",
    "timestamptz_mi",
    "timestamptz_pl_interval",
    "timestamptz_mi_interval",
    "interval_div",
    "interval_mul",
    "mul_d_interval",
    "timestamp_mi",
    "timestamp_pl_interval",
    "timestamp_mi_interval",
    "date_pl_interval",
    "date_mi_interval",
    "interval_pl_date",
    "interval_pl_timestamp",
    "interval_pl_timestamptz",
    "float8_timestamptz",
    "to_timestamp",
    "interval_to_char",
    "timestamptz_to_char",
    "numeric_to_char",
    "int4_to_char",
    "int8_to_char",
    "float4_to_char",
    "float8_to_char",
    "timestamp_to_char",
    "has_schema_privilege_name_name",
    "has_schema_privilege_name_id",
    "has_schema_privilege_id_name",
    "has_schema_privilege_id_id",
    "has_schema_privilege_name",
    "has_schema_privilege_id",
    "pg_get_indexdef",
    "pg_get_indexdef_ext",
    "inetand",
    "inetmi",
    "inetmi_int8",
    "inetnot",
    "inetor",
    "inetpl",
    "network_overlap",
    "network_sub",
    "network_subeq",
    "network_sup",
    "network_supeq",
];

/// FIXME(pg-proc-only): Do not use this list. A function must not run by its
/// name: it runs the function of the `prosrc` of a row of `pg_proc`.
/// The functions that are found by their name and not by a row of `pg_proc`.
/// Registering a function that is not in this list, and is not resolved, fails.
/// Do not add a function: resolve it. Remove a function when it is resolved.
pub(crate) const LEGACY_FUNCTIONS: &[&str] = &[
    "acldefault",
    "age",
    "array_to_json",
    "array_to_string",
    "booleq",
    "boolne",
    "bpchar",
    "byteacat",
    "bytealike",
    "byteanlike",
    "cidr_abbrev",
    "cidr_set_masklen",
    "clock_timestamp",
    "concat",
    "concat_ws",
    "current_database",
    "current_schema",
    "current_schemas",
    "current_setting",
    "current_user",
    "format",
    "format_type",
    "gen_random_uuid",
    "inet_abbrev",
    "inet_merge",
    "inet_same_family",
    "inet_set_masklen",
    "inet_to_cidr",
    "int8_out_of_range",
    "int8pl_inet",
    "json_strip_nulls",
    "jsonb_contains",
    "jsonb_delete",
    "jsonb_exists",
    "jsonb_exists_all",
    "jsonb_exists_any",
    "jsonb_extract_path",
    "jsonb_extract_path_op",
    "jsonb_extract_path_text",
    "jsonb_extract_path_text_op",
    "jsonb_field",
    "jsonb_field_text",
    "like_escape",
    "network_broadcast",
    "network_family",
    "network_host",
    "network_hostmask",
    "network_masklen",
    "network_netmask",
    "network_network",
    "network_show",
    "now",
    "numeric",
    "pg_backend_pid",
    "pg_cast",
    "pg_encoding_to_char",
    "pg_function_is_visible",
    "pg_get_constraintdef",
    "pg_get_expr",
    "pg_get_function_arguments",
    "pg_get_function_result",
    "pg_get_statisticsobjdef_columns",
    "pg_get_triggerdef",
    "pg_get_userbyid",
    "pg_input_is_valid",
    "pg_is_in_recovery",
    "pg_limit_value",
    "pg_lock_access_share",
    "pg_relation_is_publishable",
    "pg_table_is_visible",
    "pg_type_is_visible",
    "quote_ident",
    "quote_literal",
    "random",
    "row_to_json",
    "session_user",
    "set_config",
    "similar_to_escape",
    "statement_timestamp",
    "textlike",
    "to_json",
    "to_jsonb",
    "transaction_timestamp",
    "varchar",
    "version",
    "~~*",
];

/// Whether a function of this name may be registered: it is resolved, or it is
/// one of the legacy functions.
pub(crate) fn may_register(name: &str) -> bool {
    RESOLVED_SOURCES.contains(&name) || is_resolved(name) || LEGACY_FUNCTIONS.contains(&name)
}

/// The `prosrc` of the resolved rows that the frontend does not implement.
pub(crate) const UNIMPLEMENTED_SOURCES: &[&str] = &[
    "timestamptz_at_local",
    "timestamp_at_local",
    "timetz_at_local",
    "timestamp_izone",
    "timestamptz_izone",
    "timetz_zone",
    "timetz_izone",
    "make_timestamptz_at_timezone",
    "time_part",
    "timetz_part",
    "extract_time",
    "extract_timetz",
    "to_timestamp",
];

/// The rows of `PROCS` by each key that the frontend looks them up by.
struct ProcIndex {
    by_name: HashMap<&'static str, Vec<&'static PgProc>>,
    by_source: HashMap<&'static str, Vec<&'static PgProc>>,
}

static INDEX: LazyLock<ProcIndex> = LazyLock::new(|| {
    let mut index = ProcIndex {
        by_name: HashMap::new(),
        by_source: HashMap::new(),
    };
    for &proc in PROCS.iter() {
        index.by_name.entry(proc.proname).or_default().push(proc);
        index
            .by_source
            .entry(implementation(proc))
            .or_default()
            .push(proc);
    }
    index
});

/// The rows of `PROCS` with the `proname` `name`, in the order of `PROCS`.
pub(crate) fn procs_named(name: &str) -> &'static [&'static PgProc] {
    INDEX.by_name.get(name).map_or(&[], Vec::as_slice)
}

/// The rows of `PROCS` with the `prosrc` `source`, in the order of `PROCS`.
fn procs_with_source(source: &str) -> &'static [&'static PgProc] {
    INDEX.by_source.get(source).map_or(&[], Vec::as_slice)
}

/// Whether `name` is the `prosrc` of a row of `PROCS` and not the `proname` of
/// any row of `pg_proc`, so that PostgreSQL has no function of that name.
pub(crate) fn is_internal_name(name: &str) -> bool {
    static NAMES: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| {
        turso_pg_catalog::PG_PROC
            .iter()
            .map(|row| row.proname)
            .collect()
    });
    !procs_with_source(name).is_empty() && !NAMES.contains(name)
}

/// Whether every row of `PROCS` named `name` has one of `RESOLVED_SOURCES`.
pub(crate) fn is_resolved(name: &str) -> bool {
    let rows = procs_named(name);
    !rows.is_empty()
        && rows.iter().all(|proc| {
            RESOLVED_SOURCES.contains(&implementation(proc))
                || crate::proc_functions::proc_function(proc.prosrc).is_some()
        })
}

/// Whether the function `name` has a row in `PROCS` whose implementation is a
/// native function of the frontend.
pub(crate) fn is_native(name: &str) -> bool {
    procs_named(&name.to_ascii_lowercase())
        .iter()
        .any(|proc| NATIVE_SOURCES.contains(&proc.prosrc))
}

pub(crate) const PG_CATALOG: turso_pg_catalog::Oid = turso_pg_catalog::PG_CATALOG_NAMESPACE;

/// Whether PostgreSQL has a built-in function `name` and declares each
/// function of that name STABLE or IMMUTABLE (pg_proc.provolatile), like
/// `now()` and `current_setting()`: two calls with the same arguments in one
/// statement return the same value. `random()` and `clock_timestamp()` are
/// VOLATILE.
// FIXME(pg-catalog): PostgreSQL's func_volatile reads the row of the one
// function that the call names, by its oid. The engine knows only the name
// here, so every function of the name has to be stable. The oid of the
// function in the call would replace the search by name.
pub(crate) fn is_stable(name: &str) -> bool {
    let mut functions = turso_pg_catalog::PG_PROC
        .iter()
        .filter(|function| function.pronamespace == PG_CATALOG && function.proname == name)
        .peekable();
    functions.peek().is_some() && functions.all(|function| function.provolatile != 'v')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rows_that_return_a_set_are_the_set_returning_functions_that_tursopg_runs() {
        use turso_pg_parser::table_functions::table_function;
        for proc in PROCS.iter() {
            assert_eq!(
                proc.proretset,
                table_function(proc.prosrc).is_some(),
                "{} returns a set, or has a table function, and not both",
                proc.prosrc
            );
        }
        for row in turso_pg_catalog::PG_PROC
            .iter()
            .filter(|row| row.proretset && table_function(row.prosrc).is_some())
        {
            assert!(
                PROCS.iter().any(|proc| proc.oid == row.oid),
                "PROCS has no row for {} with oid {}",
                row.proname,
                row.oid
            );
        }
    }

    #[test]
    fn every_native_source_is_the_source_of_a_row() {
        for source in NATIVE_SOURCES {
            assert!(
                PROCS.iter().any(|proc| implementation(proc) == *source),
                "no row has the source {source}"
            );
        }
    }

    #[test]
    fn a_resolved_function_has_every_row_that_pg_proc_has() {
        for source in RESOLVED_SOURCES {
            let name = PROCS
                .iter()
                .find(|proc| implementation(proc) == *source)
                .expect("a resolved source is the source of a row")
                .proname;
            for row in turso_pg_catalog::PG_PROC
                .iter()
                .filter(|row| row.proname == name && row.prokind == 'f')
            {
                assert!(
                    PROCS.iter().any(|proc| proc.oid == row.oid),
                    "PROCS has no row for {name} with oid {}",
                    row.oid
                );
            }
        }
    }

    #[test]
    fn the_source_of_a_resolved_function_is_an_internal_name_or_its_own_name() {
        for source in RESOLVED_SOURCES {
            let row = PROCS
                .iter()
                .find(|proc| implementation(proc) == *source)
                .expect("a resolved source is the source of a row");
            assert!(
                is_internal_name(source) || row.proname == *source,
                "{source} is the name of another function in pg_proc"
            );
        }
        assert!(!is_internal_name("isfinite"));
    }

    #[test]
    fn every_resolved_source_is_the_source_of_a_row() {
        for source in RESOLVED_SOURCES {
            assert!(
                PROCS.iter().any(|proc| implementation(proc) == *source),
                "no row has the source {source}"
            );
        }
    }

    #[test]
    fn the_rows_of_a_name_are_all_native_or_none_is() {
        for proc in PROCS.iter() {
            assert_eq!(
                is_native(proc.proname),
                NATIVE_SOURCES.contains(&proc.prosrc),
                "{} has rows that differ",
                proc.proname
            );
        }
    }

    #[test]
    fn a_legacy_function_is_not_resolved() {
        for name in LEGACY_FUNCTIONS {
            assert!(
                !is_resolved(name) && !RESOLVED_SOURCES.contains(name),
                "{name} is resolved: remove it from LEGACY_FUNCTIONS"
            );
        }
    }

    #[test]
    fn the_legacy_functions_are_sorted_and_listed_once() {
        assert!(LEGACY_FUNCTIONS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn only_resolved_and_legacy_functions_may_be_registered() {
        assert!(may_register("make_timestamp"));
        assert!(may_register("quote_ident"));
        assert!(!may_register("a_function_that_is_new"));
    }
}
