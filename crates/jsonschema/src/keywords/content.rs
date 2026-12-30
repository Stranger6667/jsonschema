//! Validators for `contentMediaType`, `contentEncoding`, and `contentSchema` keywords.
use crate::{
    compiler,
    content_encoding::{ContentEncodingCheckType, ContentEncodingConverterType},
    content_media_type::ContentMediaTypeCheckType,
    error::ValidationError,
    evaluation::{Annotations, ChildList, ErrorDescription, InstancePosition},
    keywords::{
        helpers::{annotate, evaluate_annotated, keyword_type_error, unit_over, SchemaSite},
        BuiltinKeyword, CompilationResult, CompiledKeyword, KeywordResult, NoValidator,
    },
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    types::JsonType,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, LazyInstance, Node,
};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Validator for `contentMediaType` keyword.
pub(crate) struct ContentMediaTypeValidator {
    media_type: String,
    annotation: Annotations,
    func: ContentMediaTypeCheckType,
    location: KeywordLocation,
}

impl ContentMediaTypeValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        media_type: &str,
        func: ContentMediaTypeCheckType,
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        Ok(Box::new(ContentMediaTypeValidator {
            media_type: media_type.to_string(),
            annotation: Annotations::new(Value::from(media_type)),
            func,
            location,
        }))
    }
}

impl<F: Json> Validate<F> for ContentMediaTypeValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            (self.func)(&item)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if (self.func)(&item) {
                Ok(())
            } else {
                let loc: &Location = &self.location;
                Err(ValidationError::content_media_type(
                    loc.clone(),
                    crate::paths::capture_evaluation_path(tracker, loc),
                    location.into(),
                    instance.lazy_value(),
                    &self.media_type,
                ))
            }
        } else {
            Ok(())
        }
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if instance.is_string() {
            evaluate_annotated::<F>(self, instance, ctx, &self.annotation)
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

/// Validator for `contentEncoding` keyword.
pub(crate) struct ContentEncodingValidator {
    encoding: String,
    annotation: Annotations,
    func: ContentEncodingCheckType,
    location: KeywordLocation,
}

impl ContentEncodingValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        encoding: &str,
        func: ContentEncodingCheckType,
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        Ok(Box::new(ContentEncodingValidator {
            encoding: encoding.to_string(),
            annotation: Annotations::new(Value::from(encoding)),
            func,
            location,
        }))
    }
}

impl<F: Json> Validate<F> for ContentEncodingValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            (self.func)(&item)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if (self.func)(&item) {
                Ok(())
            } else {
                let loc: &Location = &self.location;
                Err(ValidationError::content_encoding(
                    loc.clone(),
                    crate::paths::capture_evaluation_path(tracker, loc),
                    location.into(),
                    instance.lazy_value(),
                    &self.encoding,
                ))
            }
        } else {
            Ok(())
        }
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if instance.is_string() {
            evaluate_annotated::<F>(self, instance, ctx, &self.annotation)
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

/// Combined validator for both `contentEncoding` and `contentMediaType` keywords.
pub(crate) struct ContentMediaTypeAndEncodingValidator {
    media_type: String,
    encoding: String,
    func: ContentMediaTypeCheckType,
    converter: ContentEncodingConverterType,
    encoding_site: SchemaSite,
    encoding_annotation: Annotations,
    media_type_site: SchemaSite,
    media_type_annotation: Annotations,
}

impl ContentMediaTypeAndEncodingValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        media_type: &'a str,
        encoding: &'a str,
        func: ContentMediaTypeCheckType,
        converter: ContentEncodingConverterType,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(ContentMediaTypeAndEncodingValidator {
            media_type: media_type.to_string(),
            encoding: encoding.to_string(),
            func,
            converter,
            encoding_site: SchemaSite::new(
                ctx,
                ctx.keyword_location(BuiltinKeyword::ContentEncoding),
            ),
            encoding_annotation: Annotations::new(Value::from(encoding)),
            media_type_site: SchemaSite::new(
                ctx,
                ctx.keyword_location(BuiltinKeyword::ContentMediaType),
            ),
            media_type_annotation: Annotations::new(Value::from(media_type)),
        }))
    }
}

/// Decode the input value & check media type
impl<F: Json> Validate<F> for ContentMediaTypeAndEncodingValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            match (self.converter)(&item) {
                Ok(None) | Err(_) => false,
                Ok(Some(converted)) => (self.func)(&converted),
            }
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            match (self.converter)(&item) {
                Ok(None) => {
                    let site = &self.encoding_site;
                    Err(ValidationError::content_encoding(
                        site.location.clone(),
                        crate::paths::capture_evaluation_path(tracker, &site.location),
                        location.into(),
                        instance.lazy_value(),
                        &self.encoding,
                    )
                    .with_absolute_keyword_location(site.absolute_location().cloned()))
                }
                Ok(Some(converted)) => {
                    if (self.func)(&converted) {
                        Ok(())
                    } else {
                        let media_type_location: &Location = &self.media_type_site.location;
                        Err(ValidationError::content_media_type(
                            media_type_location.clone(),
                            crate::paths::capture_evaluation_path(tracker, media_type_location),
                            location.into(),
                            instance.lazy_value(),
                            &self.media_type,
                        ))
                    }
                }
                Err(e) => {
                    let site = &self.encoding_site;
                    Err(ValidationError::new(
                        instance.lazy_value(),
                        e.into_parts().kind,
                        location.into(),
                        site.location.clone(),
                        crate::paths::capture_evaluation_path(tracker, &site.location),
                    )
                    .with_absolute_keyword_location(site.absolute_location().cloned()))
                }
            }
        } else {
            Ok(())
        }
    }

    fn evaluate_units(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        let error = Validate::<F>::validate(self, instance, location, tracker, ctx).err();
        let decodes = error
            .as_ref()
            .is_none_or(|error| *error.schema_path() != *self.encoding_site.location);
        let failed = error.is_some();
        let mut errors: Vec<_> = error
            .iter()
            .map(ErrorDescription::from_validation_error)
            .collect();
        let is_string = instance.is_string();
        let node = unit_over(
            &self.encoding_site,
            if decodes {
                Vec::new()
            } else {
                std::mem::take(&mut errors)
            },
            is_string.then(|| self.encoding_annotation.clone()),
            ChildList::default(),
            instance_location,
            tracker,
            ctx,
        );
        children.push(ctx.arena(), node);
        // The media type describes the decoded content.
        if decodes {
            let node = unit_over(
                &self.media_type_site,
                errors,
                is_string.then(|| self.media_type_annotation.clone()),
                ChildList::default(),
                instance_location,
                tracker,
                ctx,
            );
            children.push(ctx.arena(), node);
        }
        failed
    }
}

#[inline]
pub(crate) fn compile_media_type<'a, F: Json>(
    ctx: &compiler::Context<F>,
    schema: &'a Map<String, Value>,
    subschema: &'a Value,
) -> KeywordResult<'a, F> {
    if let Value::String(media_type) = subschema {
        let Some(func) = ctx.get_content_media_type_check(media_type.as_str()) else {
            return Ok(annotate(JsonType::String, subschema));
        };
        if let Some(content_encoding) = ctx.built_in_keyword(schema, "contentEncoding") {
            if let Value::String(content_encoding) = content_encoding {
                let Some(converter) = ctx.get_content_encoding_convert(content_encoding) else {
                    return Ok(annotate(JsonType::String, subschema));
                };
                ContentMediaTypeAndEncodingValidator::compile(
                    ctx,
                    media_type,
                    content_encoding,
                    func,
                    converter,
                )
                .map(CompiledKeyword::Combined)
            } else {
                let location = ctx.location().join("contentEncoding");
                Err(ValidationError::single_type_error(
                    location.clone(),
                    location,
                    Location::new(),
                    LazyInstance::Ready(Cow::Borrowed(content_encoding)),
                    JsonType::String,
                ))
            }
        } else {
            ContentMediaTypeValidator::compile(
                media_type,
                func,
                ctx.keyword_location(BuiltinKeyword::ContentMediaType),
            )
            .map(CompiledKeyword::Check)
        }
    } else {
        let location = ctx.location().join("contentMediaType");
        Err(ValidationError::single_type_error(
            location.clone(),
            location,
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(subschema)),
            JsonType::String,
        ))
    }
}

#[inline]
pub(crate) fn compile_content_encoding<'a, F: Json>(
    ctx: &compiler::Context<F>,
    schema: &'a Map<String, Value>,
    subschema: &'a Value,
) -> KeywordResult<'a, F> {
    // `compile_media_type` rejects a non-string `contentMediaType` and checks the encoding together
    // with a supported media type.
    if ctx
        .built_in_keyword(schema, "contentMediaType")
        .is_some_and(|media_type| {
            media_type
                .as_str()
                .is_none_or(|media_type| ctx.get_content_media_type_check(media_type).is_some())
        })
    {
        let is_unknown = subschema
            .as_str()
            .is_some_and(|encoding| ctx.get_content_encoding_check(encoding).is_none());
        return Ok(if is_unknown {
            annotate(JsonType::String, subschema)
        } else {
            NoValidator::CheckedBySibling.into()
        });
    }
    if let Value::String(content_encoding) = subschema {
        let Some(func) = ctx.get_content_encoding_check(content_encoding) else {
            return Ok(annotate(JsonType::String, subschema));
        };
        ContentEncodingValidator::compile(
            content_encoding,
            func,
            ctx.keyword_location(BuiltinKeyword::ContentEncoding),
        )
        .map(CompiledKeyword::Check)
    } else {
        let location = ctx.location().join("contentEncoding");
        Err(ValidationError::single_type_error(
            location.clone(),
            location,
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(subschema)),
            JsonType::String,
        ))
    }
}

/// A content keyword that Draft 2019-09 and later only collect as an annotation.
fn compile_annotation<'a, F: Json>(
    ctx: &compiler::Context<F>,
    keyword: BuiltinKeyword,
    value: &'a Value,
) -> KeywordResult<'a, F> {
    if value.is_string() {
        Ok(annotate(JsonType::String, value))
    } else {
        Err(keyword_type_error(
            ctx,
            keyword.as_str(),
            value,
            JsonType::String,
        ))
    }
}

pub(crate) fn compile_media_type_annotation<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    media_type: &'a Value,
) -> KeywordResult<'a, F> {
    compile_annotation(ctx, BuiltinKeyword::ContentMediaType, media_type)
}

pub(crate) fn compile_content_encoding_annotation<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    encoding: &'a Value,
) -> KeywordResult<'a, F> {
    compile_annotation(ctx, BuiltinKeyword::ContentEncoding, encoding)
}

/// `contentSchema`, which describes content of the type in `contentMediaType` only.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn compile_content_schema_annotation<'a, F: Json>(
    _: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    subschema: &'a Value,
) -> KeywordResult<'a, F> {
    Ok(if parent.contains_key("contentMediaType") {
        annotate(JsonType::String, subschema)
    } else {
        NoValidator::Ignored.into()
    })
}

#[cfg(test)]
mod tests {
    use referencing::Draft;
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!({"contentEncoding": "base64"}), &json!("asd"), "/contentEncoding")]
    #[test_case(&json!({"contentMediaType": "application/json"}), &json!("asd"), "/contentMediaType")]
    #[test_case(&json!({"contentMediaType": "application/json", "contentEncoding": "base64"}), &json!("ezp9Cg=="), "/contentMediaType")]
    #[test_case(&json!({"contentMediaType": "application/json", "contentEncoding": "base64"}), &json!("{}"), "/contentEncoding")]
    #[test_case(&json!({"contentMediaType": "text/x-unknown", "contentEncoding": "base64"}), &json!("not base64!"), "/contentEncoding")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        let validator = crate::options()
            .with_draft(Draft::Draft7)
            .build(schema)
            .expect("Invalid schema");
        let locations: Vec<String> = validator
            .iter_errors(instance)
            .map(|error| error.schema_path().as_str().to_owned())
            .collect();
        assert_eq!(locations, [expected]);
    }

    // Content that does not decode has no unit for its media type
    #[test_case(&json!("e30="), &[("contentEncoding", None), ("contentMediaType", None)]; "valid")]
    #[test_case(&json!("!!!"), &[("contentEncoding", Some("\"!!!\" is not compliant with \"base64\" content encoding"))]; "not base64")]
    #[test_case(&json!("//4="), &[("contentEncoding", Some("invalid utf-8 sequence of 1 bytes from index 0"))]; "not UTF-8")]
    #[test_case(&json!("ezp9Cg=="), &[("contentEncoding", None), ("contentMediaType", Some("\"ezp9Cg==\" is not compliant with \"application/json\" media type"))]; "not JSON")]
    #[test_case(&json!(1), &[("contentEncoding", None), ("contentMediaType", None)]; "not a string")]
    fn encoding_beside_media_type_outputs(instance: &Value, expected: &[(&str, Option<&str>)]) {
        let schema = json!({"contentEncoding": "base64", "contentMediaType": "application/json"});
        let validator = crate::options()
            .with_draft(Draft::Draft7)
            .build(&schema)
            .expect("Invalid schema");
        let units: Vec<Value> = expected
            .iter()
            .map(|(keyword, error)| {
                let mut unit = json!({
                    "valid": error.is_none(),
                    "evaluationPath": format!("/{keyword}"),
                    "schemaLocation": format!("/{keyword}"),
                    "instanceLocation": "",
                });
                if let Some(error) = error {
                    unit["errors"] = json!({ *keyword: error });
                }
                if instance.is_string() {
                    let annotations = if error.is_none() {
                        "annotations"
                    } else {
                        "droppedAnnotations"
                    };
                    unit[annotations] = schema[keyword].clone();
                }
                unit
            })
            .collect();
        let output = serde_json::to_value(validator.evaluate(instance).hierarchical())
            .expect("hierarchical output");
        assert_eq!(output["details"], json!(units));
    }

    #[test]
    fn invalid_utf8_after_base64_decode_has_content_encoding_location() {
        let schema = json!({
            "properties": {
                "data": {
                    "contentMediaType": "application/json",
                    "contentEncoding": "base64"
                }
            }
        });
        // "//4=" decodes to 0xFF 0xFE, which is not valid UTF-8
        let instance = json!({"data": "//4="});
        let validator = crate::options()
            .with_draft(Draft::Draft7)
            .build(&schema)
            .expect("Invalid schema");
        let error = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(error.instance_path().as_str(), "/data");
        assert_eq!(
            error.schema_path().as_str(),
            "/properties/data/contentEncoding"
        );
        assert_eq!(error.instance().as_ref(), &json!("//4="));
        assert!(
            matches!(
                error.kind(),
                crate::error::ValidationErrorKind::FromUtf8 { .. }
            ),
            "expected FromUtf8, got {:?}",
            error.kind()
        );
    }

    #[test_case(crate::options(), &json!({"contentEncoding": "rot13"}), &json!("x"); "unknown encoding")]
    #[test_case(crate::options(), &json!({"contentEncoding": "rot13", "contentMediaType": "application/json"}), &json!("{"); "unknown encoding with media type")]
    #[test_case(crate::options(), &json!({"contentMediaType": "text/x-unknown"}), &json!("{"); "unknown media type")]
    #[test_case(crate::options().without_content_media_type_support("application/json"), &json!({"contentMediaType": "application/json"}), &json!("{"); "media type support removed")]
    #[test_case(crate::options().without_content_media_type_support("application/json"), &json!({"contentMediaType": "application/json", "contentEncoding": "base64"}), &json!("ew=="); "media type support removed with encoding")]
    #[test_case(crate::options().without_content_encoding_support("base64"), &json!({"contentEncoding": "base64"}), &json!("not base64!"); "encoding support removed")]
    #[test_case(crate::options().without_content_encoding_support("base64"), &json!({"contentEncoding": "base64", "contentMediaType": "application/json"}), &json!("not base64!"); "encoding support removed with media type")]
    fn unchecked(options: crate::ValidationOptions, schema: &Value, instance: &Value) {
        let validator = options
            .with_draft(Draft::Draft7)
            .build(schema)
            .expect("Invalid schema");
        crate::tests_util::is_valid_with(&validator, instance);
    }

    // Draft 4 and 6 do not define the content keywords
    #[test_case(Draft::Draft4, &json!({"contentEncoding": "base64"}), &json!("not base64!"))]
    #[test_case(Draft::Draft4, &json!({"contentMediaType": "application/json"}), &json!("{"))]
    #[test_case(Draft::Draft6, &json!({"contentEncoding": "base64"}), &json!("not base64!"))]
    #[test_case(Draft::Draft6, &json!({"contentMediaType": "application/json"}), &json!("{"))]
    #[test_case(Draft::Draft6, &json!({"contentEncoding": "base64", "contentMediaType": "application/json"}), &json!("ezp9Cg=="))]
    #[test_case(Draft::Draft6, &json!({"contentEncoding": 5, "contentMediaType": 6}), &json!("{"))]
    fn undefined(draft: Draft, schema: &Value, instance: &Value) {
        let validator = crate::options()
            .with_draft(draft)
            .build(schema)
            .expect("Invalid schema");
        crate::tests_util::is_valid_with(&validator, instance);
    }

    #[test_case(&json!({"contentEncoding": "base64"}), &json!("not base64!"))]
    #[test_case(&json!({"contentMediaType": "application/json"}), &json!("{"))]
    fn asserted_in_draft7(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .with_draft(Draft::Draft7)
            .build(schema)
            .expect("Invalid schema");
        crate::tests_util::is_not_valid_with(&validator, instance);
    }

    #[test_case(&json!({"contentMediaType": 5}), "/contentMediaType"; "media type")]
    #[test_case(&json!({"contentMediaType": 5, "contentEncoding": 6}), "/contentMediaType"; "media type with malformed encoding")]
    #[test_case(&json!({"contentMediaType": "application/json", "contentEncoding": 5}), "/contentEncoding"; "encoding with media type")]
    #[test_case(&json!({"contentMediaType": "text/x-unknown", "contentEncoding": 5}), "/contentEncoding"; "encoding with unknown media type")]
    #[test_case(&json!({"contentEncoding": 5}), "/contentEncoding"; "encoding")]
    fn malformed(schema: &Value, location: &str) {
        crate::tests_util::assert_compile_error_with(
            &crate::options().with_draft(Draft::Draft7),
            schema,
            "5 is not of type \"string\"",
            location,
        );
    }
}
