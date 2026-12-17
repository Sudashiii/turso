use super::{codec, TypeCodec};
use turso_core::ast::FunctionId;
use turso_core::dialect::ScalarFuncContext;
use turso_core::native_ext::{FunctionArity, ScalarCall, ScalarFunction};
use turso_core::types::IOResultOr;
use turso_core::{ExternalFunc, IOResult, OpenOptions, Register, Result, Value};
use turso_pg_catalog::{PgProc, PG_TYPE};

/// Only the internal call for untyped operands takes one argument.
/// It has no type modifier and is not exposed by SQL name.
pub(crate) fn register_input_functions(mut options: OpenOptions) -> OpenOptions {
    for row in &PG_TYPE {
        let Some(ty) = codec(row) else { continue };
        let proc = PgProc::by_oid(row.typinput).expect("a supported type has an input function");
        let function = ExternalFunc::new_native_scalar(
            proc.proname.to_owned(),
            FunctionArity::Exact(1),
            proc.provolatile == 'i',
            Input(ty),
        )
        .expect("type input takes one argument");
        options = options.extension_function_by_id(FunctionId(row.typinput), function);
    }
    options
}

#[derive(Clone, Copy, Debug)]
struct Input(&'static dyn TypeCodec);

impl ScalarFunction for Input {
    type Call = Self;

    fn create_call(&self) -> Result<Self::Call> {
        Ok(*self)
    }
}

impl ScalarCall for Input {
    type Output = Value;

    fn step(&mut self, context: &ScalarFuncContext<'_>, args: &[Register]) -> IOResultOr<Value> {
        let value = match args[0].get_value() {
            Value::Text(text) => {
                let read = self.0.input().expect("a supported type has input");
                read(Some(context.connection), text.as_str())?
            }
            // A parameter can already hold a stored value or NULL.
            value => value.clone(),
        };
        Ok(IOResult::Done(value))
    }
}
