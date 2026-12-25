use crate::{
    compiler,
    keywords::{helpers::keyword_type_error, minmax, CompilationResult},
    types::JsonType,
    Json,
};
use serde_json::{Map, Value};

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match ctx.built_in_keyword(parent, "exclusiveMaximum") {
        Some(Value::Bool(true)) => minmax::compile_exclusive_maximum(ctx, parent, schema),
        Some(Value::Bool(false)) | None => minmax::compile_maximum(ctx, parent, schema),
        Some(value) => Some(Err(keyword_type_error(
            ctx,
            "exclusiveMaximum",
            value,
            JsonType::Boolean,
        ))),
    }
}
