use crate::{
    compiler,
    keywords::{helpers::invalid_value, minmax, KeywordResult},
    Json,
};
use jsonschema_graph::keyword_value;
use serde_json::{Map, Value};

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> KeywordResult<'a, F> {
    let exclusive = ctx
        .built_in_keyword(parent, "exclusiveMaximum")
        .map(keyword_value::boolean)
        .transpose()
        .map_err(|error| invalid_value(ctx, "exclusiveMaximum", error))?;
    if exclusive == Some(true) {
        minmax::compile_exclusive_maximum(ctx, parent, schema)
    } else {
        minmax::compile_maximum(ctx, parent, schema)
    }
}
