use jsonschema_graph::keyword_value::InvalidKeywordValue;
use jsonschema_value::types::JsonType;
use quote::quote;
use serde_json::Value;

use super::CompiledExpr;

pub(super) fn invalid_regex_expression(keyword: &str, pattern: &str) -> CompiledExpr {
    let message = format!("Invalid `{keyword}` regular expression: {pattern}");
    invalid_schema_expression(&message)
}

pub(super) fn invalid_schema_expression(message: &str) -> CompiledExpr {
    CompiledExpr::from_error(quote! {{
        compile_error!(#message);
        false
    }})
}

/// The compile error for a value its keyword does not take, worded as the runtime words it.
pub(super) fn invalid_keyword_value_expression(error: InvalidKeywordValue<'_>) -> CompiledExpr {
    match error {
        InvalidKeywordValue::Type { value, expected } => {
            let expected: Vec<_> = expected.iter().map(JsonType::as_str).collect();
            invalid_schema_type_expression(value, &expected)
        }
        InvalidKeywordValue::UnknownTypeName(_) => invalid_schema_expression("Unexpected type"),
        InvalidKeywordValue::UnknownListedTypeName(value) => invalid_schema_expression(&format!(
            r#"{value} is not one of "array", "boolean" or 5 other candidates"#
        )),
        InvalidKeywordValue::EmptyArray(value) => {
            invalid_schema_expression(&format!("{value} has less than 1 item"))
        }
        InvalidKeywordValue::BelowZero(value) => {
            invalid_schema_expression(&format!("{value} is less than the minimum of 0"))
        }
        InvalidKeywordValue::ZeroOrBelow(value) => invalid_schema_expression(&format!(
            "{value} is less than or equal to the minimum of 0"
        )),
    }
}

pub(super) fn invalid_schema_type_expression(
    value: &Value,
    expected_types: &[&str],
) -> CompiledExpr {
    let value_repr = value.to_string();
    let message = if let &[ty] = expected_types {
        format!(r#"{value_repr} is not of type "{ty}""#)
    } else {
        let expected = expected_types
            .iter()
            .map(|ty| format!(r#""{ty}""#))
            .collect::<Vec<_>>()
            .join(", ");
        format!(r"{value_repr} is not of types {expected}")
    };
    invalid_schema_expression(&message)
}
