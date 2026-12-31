use super::super::{
    compile_schema, errors::invalid_keyword_value_expression, CompileContext, CompiledExpr,
};
use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> CompiledExpr {
    let schemas = match keyword_value::array("allOf", value) {
        Ok(schemas) => schemas,
        Err(error) => return invalid_keyword_value_expression(error),
    };
    let mut compiled = Vec::with_capacity(schemas.len());
    for (idx, schema) in schemas.iter().enumerate() {
        let expr = ctx.with_schema_path_segment("allOf", |ctx| {
            ctx.with_schema_path_index(idx, |ctx| compile_schema(ctx, schema))
        });
        compiled.push(expr);
    }
    CompiledExpr::combine_and(compiled)
}
