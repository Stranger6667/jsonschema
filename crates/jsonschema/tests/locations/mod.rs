// Resolves every location that errors and output units report, on its own.

use std::{collections::BTreeSet, fmt};

use jsonschema::{
    error::ValidationErrorKind,
    output::Annotations,
    paths::{Location, LocationSegment},
    Draft, Evaluation, OutputUnit, Registry, ValidationError, Validator,
};
use referencing::{uri, Resolved, Resolver};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ProblemKind {
    /// The error has no absolute location.
    NoAbsoluteLocation,
    /// The location leads nowhere, or its base URI is of another resource.
    WrongLocation,
    /// The path leads nowhere, or not to the absolute location.
    WrongPath,
    /// The list form of a path names something else than its text form.
    WrongListForm,
    /// The instance path is not where the keywords of the evaluation path apply.
    WrongInstance,
    /// The location is of another keyword than the reported one.
    WrongKeyword,
    /// `validate` returns an error that `iter_errors` does not have.
    NotInIterErrors,
    /// `iter_errors` has an error without a failed unit, or the other way around.
    OnlyInOneOutput,
    /// A keyword that applies to the instance has no unit.
    NoUnit,
    NoAnnotation,
    WrongAnnotation,
    /// An annotation has a name more than once.
    RepeatedName,
}

pub(crate) struct Problem {
    pub(crate) kind: ProblemKind,
    pub(crate) keyword: String,
    pub(crate) schema_location: String,
    pub(crate) message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} of `{}` at `{}`: {}",
            self.kind, self.keyword, self.schema_location, self.message
        )
    }
}

pub(crate) fn one_per_line(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where a path leads, and the list form it should have.
struct Reached<T> {
    place: T,
    segments: Vec<LocationSegment<'static>>,
}

/// A schema, with what its references resolve against.
#[derive(Clone)]
struct Place<'r> {
    value: &'r Value,
    resolver: Resolver<'r>,
    draft: Draft,
}

impl Place<'_> {
    /// The place one token further, behind the reference when the token is one.
    fn step(&self, token: &str) -> Result<Self, String> {
        let next = child(self.value, token)?;
        let resolved = match (token, next) {
            ("$ref", Value::String(reference)) => self.resolver.lookup(reference),
            ("$dynamicRef", Value::String(reference)) => {
                self.resolver.lookup_dynamic_ref(reference)
            }
            ("$recursiveRef", Value::String(_)) => self.resolver.lookup_recursive_ref(),
            _ => {
                let draft = self.draft.detect(next);
                let resolver = self
                    .resolver
                    .descend_into(draft.create_resource_ref(next))
                    .map_err(|error| error.to_string())?;
                return Ok(Place {
                    value: next,
                    resolver,
                    draft,
                });
            }
        }
        .map_err(|error| error.to_string())?;
        let (value, resolver, draft) = resolved.into_inner();
        Ok(Place {
            value,
            resolver,
            draft,
        })
    }
}

fn child<'v>(value: &'v Value, token: &str) -> Result<&'v Value, String> {
    match value {
        Value::Object(object) => object.get(token),
        Value::Array(items) => token.parse().ok().and_then(|index: usize| items.get(index)),
        _ => None,
    }
    .ok_or_else(|| format!("nothing at `{token}`"))
}

/// The entry of the list form that selects `token` in `value`.
fn segment(value: &Value, token: String) -> LocationSegment<'static> {
    match (value, token.parse()) {
        (Value::Array(_), Ok(index)) => LocationSegment::Index(index),
        _ => LocationSegment::Property(token.into()),
    }
}

fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn tokens(path: &str) -> impl Iterator<Item = String> + '_ {
    path.split('/').skip(1).map(unescape)
}

fn last_token(location: &str) -> String {
    location
        .rsplit('/')
        .next()
        .map(unescape)
        .unwrap_or_default()
}

fn follow<'v>(document: &'v Value, path: &str) -> Result<Reached<&'v Value>, String> {
    let mut place = document;
    let mut segments = Vec::new();
    for token in tokens(path) {
        let next = child(place, &token)?;
        segments.push(segment(place, token));
        place = next;
    }
    Ok(Reached { place, segments })
}

/// Whether an error of `keyword` belongs at a location that ends in `token`.
fn is_reported_at(keyword: &str, token: &str, value: &Value) -> bool {
    match keyword {
        "falseSchema" => value == &json!(false),
        "required" => matches!(token, "required" | "dependentRequired" | "dependencies"),
        _ => keyword == token,
    }
}

/// Whether the regex engine did not finish, which any keyword reports whose outcome is then unknown.
fn is_unfinished_match(message: &impl fmt::Display) -> bool {
    message.to_string().starts_with("Error executing regex")
}

/// Whether a unit whose location ends in `token` reports an error of `keyword`.
fn is_reported_in_unit(keyword: &str, token: &str, value: &Value) -> bool {
    is_reported_at(keyword, token, value) || token == "contains" && limits_contains(keyword)
}

/// Whether the keyword limits how many items `contains` matches, so its error is in that unit.
fn limits_contains(keyword: &str) -> bool {
    matches!(keyword, "minContains" | "maxContains")
}

/// The evaluation path of the unit that has `error`.
fn unit_path(error: &ValidationError<'_>) -> String {
    let path = error.evaluation_path().as_str();
    match path.rsplit_once('/') {
        Some((parent, _)) if limits_contains(error.kind().keyword()) => {
            format!("{parent}/contains")
        }
        _ => path.to_owned(),
    }
}

/// The error a `propertyNames` error wraps, at any depth.
fn innermost<'e, 'i>(error: &'e ValidationError<'i>) -> &'e ValidationError<'i> {
    match error.kind() {
        ValidationErrorKind::PropertyNames { error } => innermost(error),
        _ => error,
    }
}

/// Whether the keywords along an evaluation path apply to the value at `instance_path`.
///
/// `arrays`: for each token of the evaluation path, whether it is the index of an array.
fn applies_to(evaluation_path: &Location, arrays: &[bool], instance_path: &Location) -> bool {
    let mut path = tokens(evaluation_path.as_str()).zip(arrays).peekable();
    let mut instance = tokens(instance_path.as_str());
    while let Some((keyword, _)) = path.next() {
        let is_per_item = path.peek().is_some_and(|(_, is_index)| **is_index);
        match &*keyword {
            "properties" => {
                if path
                    .next()
                    .is_some_and(|(name, _)| instance.next() != Some(name))
                {
                    return false;
                }
            }
            "prefixItems" | "items" if is_per_item => {
                if path.next().map(|(index, _)| index) != instance.next() {
                    return false;
                }
            }
            "patternProperties" => {
                if path.next().is_some() && instance.next().is_none() {
                    return false;
                }
            }
            "additionalProperties"
            | "unevaluatedProperties"
            | "items"
            | "additionalItems"
            | "unevaluatedItems"
            | "contains" => {
                // The keyword itself applies to the whole object or array.
                if instance.next().is_none() && path.peek().is_some() {
                    return false;
                }
            }
            "allOf" | "anyOf" | "oneOf" | "dependentSchemas" | "dependencies" => {
                path.next();
            }
            _ => {}
        }
    }
    instance.next().is_none()
}

fn is_same_error(left: &ValidationError<'_>, right: &ValidationError<'_>) -> bool {
    left.to_string() == right.to_string()
        && left.schema_path() == right.schema_path()
        && left.evaluation_path() == right.evaluation_path()
        && left.absolute_keyword_location() == right.absolute_keyword_location()
        && left.instance_path() == right.instance_path()
        && format!("{:?}", left.kind()) == format!("{:?}", right.kind())
}

/// Every problem in what `validator`, built from the schema at `base_uri`, reports for `instance`.
pub(crate) fn check<'r>(
    registry: &'r Registry<'r>,
    base_uri: &str,
    validator: &Validator,
    instance: &'r Value,
) -> Vec<Problem> {
    let (value, resolver, draft) = registry
        .resolver(uri::from_str(base_uri).expect("valid base URI"))
        .lookup("#")
        .expect("the schema is in the registry")
        .into_inner();
    let mut checker = Checker {
        registry,
        root: Place {
            value,
            resolver,
            draft,
        },
        instance,
        is_undecided: false,
        problems: Vec::new(),
    };
    let errors: Vec<_> = validator.iter_errors(instance).collect();
    checker.is_undecided = errors.iter().any(is_unfinished_match);
    for error in &errors {
        checker.check_error(error);
    }
    if let Err(first) = validator.validate(instance) {
        if !errors.iter().any(|error| is_same_error(error, &first)) {
            checker.report(
                ProblemKind::NotInIterErrors,
                first.kind().keyword(),
                first.schema_path().as_str(),
                format!("{first:?}"),
            );
        }
    }
    let evaluation = validator.evaluate(instance);
    let mut failed = Vec::new();
    checker.check_schema_unit(evaluation.root(), true, &mut failed);
    checker.compare_errors(&errors, &failed);
    checker.check_iter_annotations(&evaluation);
    checker.problems
}

/// The locations of `unit` and the units below it that have an annotation. A failing schema has
/// none.
fn annotated<'u>(unit: OutputUnit<'u>, locations: &mut Vec<(&'u str, &'u Location)>) {
    if unit.valid() {
        if unit.annotations().is_some() {
            locations.push((unit.schema_location(), unit.instance_location()));
        }
        for child in unit.children() {
            annotated(child, locations);
        }
    }
}

struct Checker<'r> {
    registry: &'r Registry<'r>,
    root: Place<'r>,
    instance: &'r Value,
    /// The instance's validity depends on an unfinished match, so its evaluation has errors alone.
    is_undecided: bool,
    problems: Vec<Problem>,
}

impl<'r> Checker<'r> {
    fn report(
        &mut self,
        kind: ProblemKind,
        keyword: &str,
        schema_location: &str,
        message: impl Into<String>,
    ) {
        self.problems.push(Problem {
            kind,
            keyword: keyword.to_owned(),
            schema_location: schema_location.to_owned(),
            message: message.into(),
        });
    }

    /// What an absolute location, which has to be a valid URI, resolves to.
    fn lookup(&self, location: &str) -> Result<Resolved<'r>, String> {
        let location = uri::from_str(location).map_err(|error| error.to_string())?;
        self.registry
            .resolver(location.strip_fragment().to_owned())
            .lookup(location.as_str())
            .map_err(|error| error.to_string())
    }

    /// The place at an absolute location, whose base URI is of the innermost resource there.
    fn at(&self, location: &str) -> Result<Place<'r>, String> {
        let (base_uri, _) = location
            .split_once('#')
            .ok_or_else(|| "no fragment".to_owned())?;
        let (value, resolver, draft) = self.lookup(location)?.into_inner();
        let innermost = resolver.base_uri();
        if innermost.as_str().trim_end_matches('#') == base_uri {
            Ok(Place {
                value,
                resolver,
                draft,
            })
        } else {
            Err(format!("the place is in {innermost}"))
        }
    }

    /// The value of the keyword at an absolute location, whose base URI is of the innermost
    /// resource that has the keyword. A subschema there may be a resource of its own.
    fn keyword_at(&self, location: &str) -> Result<&'r Value, String> {
        let (parent, _) = location
            .rsplit_once('/')
            .filter(|(parent, _)| parent.contains('#'))
            .ok_or_else(|| "no keyword".to_owned())?;
        self.at(parent)?;
        self.lookup(location).map(|resolved| resolved.contents())
    }

    /// The schema at a location that an output unit or an error with `evaluation_path` reports.
    fn schema_at(&self, location: &str, evaluation_path: &Location) -> Result<Place<'r>, String> {
        if location.contains('#') {
            self.at(location)
        } else {
            self.without_base_uri(location, evaluation_path.as_str(), evaluation_path)
        }
    }

    /// The value of the keyword at such a location.
    fn keyword_value(
        &self,
        location: &str,
        evaluation_path: &Location,
    ) -> Result<&'r Value, String> {
        if location.contains('#') {
            return self.keyword_at(location);
        }
        let parent = |path: &str| path.rsplit_once('/').map(|(parent, _)| parent.to_owned());
        let (Some(schema), Some(evaluated)) = (parent(location), parent(evaluation_path.as_str()))
        else {
            return Err("no keyword".to_owned());
        };
        let place = self.without_base_uri(&schema, &evaluated, evaluation_path)?;
        child(place.value, &last_token(location))
    }

    /// The schema that `evaluated` leads to. Only one under `json-schema:///` has a location
    /// without a base URI, which counts from the resource that the last reference names.
    fn without_base_uri(
        &self,
        location: &str,
        evaluated: &str,
        evaluation_path: &Location,
    ) -> Result<Place<'r>, String> {
        let place =
            tokens(evaluated).try_fold(self.root.clone(), |place, token| place.step(&token))?;
        let base_uri = place.resolver.base_uri();
        if base_uri.scheme().as_str() != "json-schema" {
            return Err(format!("no base URI in {base_uri}"));
        }
        let reached = follow(self.entered_resource(evaluation_path)?, location)?;
        if std::ptr::eq(reached.place, place.value) {
            Ok(place)
        } else {
            Err(format!("`{location}` leads to another place"))
        }
    }

    /// Where an evaluation path leads from the root schema.
    fn evaluated(&self, path: &Location) -> Result<Reached<&'r Value>, String> {
        let mut place = self.root.clone();
        let mut segments = Vec::new();
        for token in tokens(path.as_str()) {
            let next = place.step(&token)?;
            segments.push(segment(place.value, token));
            place = next;
        }
        Ok(Reached {
            place: place.value,
            segments,
        })
    }

    /// The resource that the last reference on an evaluation path names, which schema paths count
    /// from. The root schema without a reference.
    fn entered_resource(&self, path: &Location) -> Result<&'r Value, String> {
        let mut place = self.root.clone();
        let mut resource = self.root.value;
        for token in tokens(path.as_str()) {
            let next = place.step(&token)?;
            let reference = child(place.value, &token)?.as_str();
            let named = match (&*token, reference) {
                ("$ref", Some(reference)) => {
                    let (uri, fragment) = reference.split_once('#').unwrap_or((reference, ""));
                    if fragment.is_empty() || fragment.starts_with('/') {
                        Some(place.resolver.lookup(&format!("{uri}#")))
                    } else {
                        Some(next.resolver.lookup("#"))
                    }
                }
                ("$dynamicRef" | "$recursiveRef", Some(_)) => Some(next.resolver.lookup("#")),
                _ => None,
            };
            if let Some(named) = named {
                resource = named.map_err(|error| error.to_string())?.contents();
            }
            place = next;
        }
        Ok(resource)
    }

    /// `expected`: the value the path has to lead to; any for `None`.
    fn check_path(
        &mut self,
        keyword: &str,
        schema_location: &str,
        path: &Location,
        reached: Result<Reached<&Value>, String>,
        expected: Option<&Value>,
    ) {
        let reached = match reached {
            Ok(reached) => reached,
            Err(message) => {
                let message = format!("`{path}`: {message}");
                self.report(ProblemKind::WrongPath, keyword, schema_location, message);
                return;
            }
        };
        if expected.is_some_and(|expected| !std::ptr::eq(expected, reached.place)) {
            let message = format!("`{path}` leads to another place");
            self.report(ProblemKind::WrongPath, keyword, schema_location, message);
        }
        let segments: Vec<_> = path.segments().collect();
        if segments != reached.segments {
            let message = format!("`{path}` is listed as {segments:?}");
            self.report(
                ProblemKind::WrongListForm,
                keyword,
                schema_location,
                message,
            );
        }
    }

    fn check_instance(
        &mut self,
        keyword: &str,
        schema_location: &str,
        evaluation_path: &Location,
        instance_path: &Location,
    ) {
        let Ok(evaluated) = self.evaluated(evaluation_path) else {
            return;
        };
        let arrays: Vec<_> = evaluated
            .segments
            .iter()
            .map(|segment| matches!(segment, LocationSegment::Index(_)))
            .collect();
        if !applies_to(evaluation_path, &arrays, instance_path) {
            self.report(
                ProblemKind::WrongInstance,
                keyword,
                schema_location,
                format!("`{evaluation_path}` does not apply to `{instance_path}`"),
            );
        }
    }

    /// Checks an error and the errors of the `anyOf` or `oneOf` branches it holds.
    fn check_error(&mut self, error: &ValidationError<'_>) {
        if let ValidationErrorKind::AnyOf { context }
        | ValidationErrorKind::OneOfNotValid { context }
        | ValidationErrorKind::OneOfMultipleValid { context } = error.kind()
        {
            for error in context.iter().flatten() {
                self.check_error(error);
            }
        }
        let keyword = error.kind().keyword();
        let schema_path = error.schema_path();
        self.check_instance(
            keyword,
            schema_path.as_str(),
            error.evaluation_path(),
            error.instance_path(),
        );
        let evaluation_path = error.evaluation_path();
        let absolute = error.absolute_keyword_location();
        let location = absolute.map_or(schema_path.as_str(), |uri| uri.as_str());
        let found = if schema_path.is_empty() {
            self.schema_at(location, evaluation_path)
                .map(|place| place.value)
        } else {
            self.keyword_value(location, evaluation_path)
        };
        let value = match found {
            Ok(value) => value,
            Err(message) => {
                let kind = if absolute.is_some() {
                    ProblemKind::WrongLocation
                } else {
                    ProblemKind::NoAbsoluteLocation
                };
                self.report(kind, keyword, location, message);
                return;
            }
        };
        let reached = self
            .entered_resource(evaluation_path)
            .and_then(|resource| follow(resource, schema_path.as_str()));
        self.check_path(keyword, location, schema_path, reached, Some(value));
        let reached = self.evaluated(evaluation_path);
        self.check_path(keyword, location, evaluation_path, reached, Some(value));
        let instance_path = error.instance_path();
        let reached = follow(self.instance, instance_path.as_str());
        self.check_path(keyword, location, instance_path, reached, None);
        let token = last_token(schema_path.as_str());
        let reported = innermost(error).kind().keyword();
        if !is_reported_at(reported, &token, value) && !is_unfinished_match(error) {
            let message = format!("`{reported}` is reported at `{token}`");
            self.report(ProblemKind::WrongKeyword, keyword, location, message);
        }
    }

    fn check_unit(&mut self, unit: OutputUnit<'_>, found: Result<&'r Value, String>) {
        let location = unit.schema_location();
        let evaluation_path = unit.evaluation_path();
        let keyword = last_token(evaluation_path.as_str());
        self.check_instance(
            &keyword,
            location,
            evaluation_path,
            unit.instance_location(),
        );
        let value = match found {
            Ok(value) => value,
            Err(message) => {
                self.report(ProblemKind::WrongLocation, &keyword, location, message);
                return;
            }
        };
        let reached = self.evaluated(evaluation_path);
        self.check_path(&keyword, location, evaluation_path, reached, Some(value));
        let reached = follow(self.instance, unit.instance_location().as_str());
        self.check_path(&keyword, location, unit.instance_location(), reached, None);
        let token = last_token(location);
        for error in unit.errors() {
            if !is_reported_in_unit(error.keyword(), &token, value) && !is_unfinished_match(error) {
                let message = format!("`{}` is reported at `{token}`", error.keyword());
                self.report(
                    ProblemKind::WrongKeyword,
                    error.keyword(),
                    location,
                    message,
                );
            }
        }
    }

    /// `is_required`: whether the instance is invalid when this schema rejects its part of it.
    /// Units that make the instance invalid go to `failed`.
    fn check_schema_unit<'u>(
        &mut self,
        unit: OutputUnit<'u>,
        is_required: bool,
        failed: &mut Vec<OutputUnit<'u>>,
    ) {
        let place = self.schema_at(unit.schema_location(), unit.evaluation_path());
        let found = place
            .as_ref()
            .map(|place| place.value)
            .map_err(Clone::clone);
        self.check_unit(unit, found);
        let is_required = is_required && !unit.valid();
        if is_required {
            failed.push(unit);
        }
        let children: Vec<_> = unit.children().collect();
        for child in &children {
            let keyword = last_token(child.evaluation_path().as_str());
            if matches!(&*keyword, "$ref" | "$dynamicRef" | "$recursiveRef") {
                self.check_schema_unit(*child, is_required, failed);
            } else {
                self.check_keyword_unit(*child, &keyword, is_required, failed);
            }
        }
        if let Ok(place) = place {
            self.check_annotations(unit, &place, &children);
        }
    }

    fn check_keyword_unit<'u>(
        &mut self,
        unit: OutputUnit<'u>,
        keyword: &str,
        is_required: bool,
        failed: &mut Vec<OutputUnit<'u>>,
    ) {
        let found = self.keyword_value(unit.schema_location(), unit.evaluation_path());
        self.check_unit(unit, found);
        let is_required = is_required && !unit.valid();
        if is_required {
            failed.push(unit);
        }
        // An error of the keyword itself stands for those of its subschemas.
        let requires_subschemas = unit.errors().is_empty()
            && !matches!(keyword, "anyOf" | "oneOf" | "not" | "if" | "contains")
            || keyword == "dependencies";
        for child in unit.children() {
            self.check_schema_unit(child, is_required && requires_subschemas, failed);
        }
    }

    /// `iter_errors` and `evaluate` report the same errors at the same places.
    fn compare_errors(&mut self, errors: &[ValidationError<'_>], failed: &[OutputUnit<'_>]) {
        let is_at = |unit: &OutputUnit<'_>, error: &ValidationError<'_>| {
            unit.evaluation_path().as_str() == unit_path(error)
                && unit.instance_location() == error.instance_path()
        };
        for error in errors {
            if !failed.iter().any(|unit| is_at(unit, error)) {
                let location = error
                    .absolute_keyword_location()
                    .map_or_else(String::new, ToString::to_string);
                self.report(
                    ProblemKind::OnlyInOneOutput,
                    error.kind().keyword(),
                    &location,
                    format!("no unit: {error}"),
                );
            }
        }
        for unit in failed {
            for description in unit.errors() {
                // The error of a keyword with the subschema `false` is of the keyword itself.
                if description.keyword() == "falseSchema"
                    && matches!(
                        &*last_token(unit.evaluation_path().as_str()),
                        "additionalProperties"
                            | "additionalItems"
                            | "unevaluatedProperties"
                            | "unevaluatedItems"
                    )
                {
                    continue;
                }
                let has_error = errors
                    .iter()
                    .any(|error| is_at(unit, error) && error.to_string() == description.message());
                if !has_error {
                    self.report(
                        ProblemKind::OnlyInOneOutput,
                        description.keyword(),
                        unit.schema_location(),
                        format!("no error: {}", description.message()),
                    );
                }
            }
        }
    }

    /// `iter_annotations` has the annotations of the units.
    fn check_iter_annotations(&mut self, evaluation: &Evaluation) {
        let mut expected = Vec::new();
        annotated(evaluation.root(), &mut expected);
        let actual: Vec<_> = evaluation
            .iter_annotations()
            .map(|entry| (entry.schema_location, entry.instance_location))
            .collect();
        if actual != expected {
            self.report(
                ProblemKind::WrongAnnotation,
                "",
                "",
                format!("`iter_annotations` has {actual:?} instead of {expected:?}"),
            );
        }
    }

    /// Keywords that apply subschemas have a unit, whose annotation names what they apply to.
    fn check_annotations(
        &mut self,
        unit: OutputUnit<'_>,
        place: &Place<'_>,
        children: &[OutputUnit<'_>],
    ) {
        let (Some(schema), Ok(instance)) = (
            place.value.as_object(),
            follow(self.instance, unit.instance_location().as_str()),
        ) else {
            return;
        };
        if place.draft < Draft::Draft201909 && schema.contains_key("$ref") {
            return;
        }
        for (keyword, value) in schema {
            let child = children.iter().find(|child| {
                child
                    .evaluation_path()
                    .as_str()
                    .strip_prefix(unit.evaluation_path().as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
                    == Some(keyword)
            });
            let Some(expected) = Self::expected_annotation(
                keyword,
                value,
                schema,
                place.draft,
                instance.place,
                children,
            ) else {
                continue;
            };
            let Some(child) = child else {
                if !self.is_undecided {
                    self.report(
                        ProblemKind::NoUnit,
                        keyword,
                        unit.schema_location(),
                        value.to_string(),
                    );
                }
                continue;
            };
            if !child.valid() {
                continue;
            }
            let actual = child.annotations().map(Annotations::value);
            if let Some(kind) = expected.problem(actual) {
                self.report(
                    kind,
                    keyword,
                    child.schema_location(),
                    format!("{actual:?} instead of {expected:?}"),
                );
            }
        }
    }

    /// The annotation of a keyword that applies to `instance` and accepts it, so `false` applied to
    /// nothing. `None` for a keyword that does not apply subschemas to it.
    fn expected_annotation(
        keyword: &str,
        value: &Value,
        schema: &Map<String, Value>,
        draft: Draft,
        instance: &Value,
        units: &[OutputUnit<'_>],
    ) -> Option<Annotation> {
        match (keyword, instance) {
            ("if", _) if draft >= Draft::Draft7 => Some(Annotation::Any),
            ("properties", Value::Object(object)) => Some(Annotation::names(
                object.keys().filter(|name| value.get(name).is_some()),
            )),
            ("patternProperties", Value::Object(object)) => Some(Annotation::names(
                object.keys().filter(|name| matches_any(value, name)),
            )),
            ("additionalProperties", Value::Object(object)) => {
                let is_declared = |name: &str| {
                    ["properties", "patternProperties"].iter().any(|keyword| {
                        schema.get(*keyword).is_some_and(|value| match *keyword {
                            "properties" => value.get(name).is_some(),
                            _ => matches_any(value, name),
                        })
                    })
                };
                Some(Annotation::names(
                    object.keys().filter(|name| !is_declared(name)),
                ))
            }
            ("unevaluatedProperties", Value::Object(object)) if draft >= Draft::Draft201909 => {
                let Some(beside) = accepting_beside(units, keyword) else {
                    return Some(Annotation::Any);
                };
                let mut evaluated = BTreeSet::new();
                evaluated_names(&beside, &mut evaluated);
                Some(Annotation::names(object.keys().filter(|name| {
                    *value != json!(false) && !evaluated.contains(*name)
                })))
            }
            ("prefixItems", Value::Array(items)) if draft >= Draft::Draft202012 => {
                Some(Annotation::prefix(value, items.len()))
            }
            ("items", Value::Array(items)) if value.is_array() && draft < Draft::Draft202012 => {
                Some(Annotation::prefix(value, items.len()))
            }
            ("items", Value::Array(items)) => {
                let prefix = schema
                    .get("prefixItems")
                    .filter(|_| draft >= Draft::Draft202012)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                Some(Annotation::rest(items.len() > prefix))
            }
            ("additionalItems", Value::Array(items)) if draft < Draft::Draft202012 => {
                let prefix = schema.get("items").and_then(Value::as_array)?;
                Some(Annotation::rest(items.len() > prefix.len()))
            }
            ("contains", Value::Array(items)) if draft >= Draft::Draft202012 => {
                let subschema = units
                    .iter()
                    .find(|unit| last_token(unit.evaluation_path().as_str()) == "contains");
                let matched: Vec<usize> = (0..items.len())
                    .filter(|index| {
                        subschema.is_some_and(|unit| {
                            unit.children().any(|child| {
                                child.valid()
                                    && last_token(child.instance_location().as_str())
                                        == index.to_string()
                            })
                        })
                    })
                    .collect();
                Some(Annotation::Exactly(json!(matched)))
            }
            ("unevaluatedItems", Value::Array(items)) if draft >= Draft::Draft201909 => {
                let Some(beside) = accepting_beside(units, keyword) else {
                    return Some(Annotation::Any);
                };
                let mut evaluated = BTreeSet::new();
                evaluated_items(&beside, items.len(), draft, &mut evaluated);
                Some(Annotation::rest(
                    *value != json!(false) && evaluated.len() < items.len(),
                ))
            }
            _ => None,
        }
    }
}

/// The units of the keywords beside `keyword`. `None` if one of them fails, as the schema then drops
/// its annotations.
fn accepting_beside<'u>(units: &[OutputUnit<'u>], keyword: &str) -> Option<Vec<OutputUnit<'u>>> {
    units
        .iter()
        .filter(|unit| last_token(unit.evaluation_path().as_str()) != keyword)
        .map(|unit| unit.valid().then_some(*unit))
        .collect()
}

/// The names in the annotations of `units` and of the units in place below them.
fn evaluated_names(units: &[OutputUnit<'_>], names: &mut BTreeSet<String>) {
    for unit in units.iter().filter(|unit| unit.valid()) {
        let keyword = last_token(unit.evaluation_path().as_str());
        match &*keyword {
            "properties"
            | "patternProperties"
            | "additionalProperties"
            | "unevaluatedProperties" => names.extend(
                unit.annotations()
                    .and_then(|found| found.value().as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            ),
            "not" | "propertyNames" => {}
            _ => evaluated_names(&in_place(*unit), names),
        }
    }
}

/// The items in the annotations of `units` and of the units in place below them.
fn evaluated_items(
    units: &[OutputUnit<'_>],
    count: usize,
    draft: Draft,
    evaluated: &mut BTreeSet<usize>,
) {
    for unit in units.iter().filter(|unit| unit.valid()) {
        let keyword = last_token(unit.evaluation_path().as_str());
        match &*keyword {
            "contains" if draft < Draft::Draft202012 => {}
            "prefixItems" | "items" | "additionalItems" | "contains" | "unevaluatedItems" => {
                match unit.annotations().map(Annotations::value) {
                    Some(Value::Bool(true)) => evaluated.extend(0..count),
                    Some(Value::Number(last)) => {
                        let last = last.as_u64().and_then(|last| usize::try_from(last).ok());
                        evaluated.extend((0..count).filter(|index| Some(*index) <= last));
                    }
                    Some(Value::Array(indexes)) => {
                        evaluated
                            .extend((0..count).filter(|index| indexes.contains(&json!(index))));
                    }
                    _ => {}
                }
            }
            "not" => {}
            _ => evaluated_items(&in_place(*unit), count, draft, evaluated),
        }
    }
}

/// Units of the schemas that apply to the same instance as the valid `unit`.
fn in_place(unit: OutputUnit<'_>) -> Vec<OutputUnit<'_>> {
    unit.children()
        .filter(|child| child.instance_location() == unit.instance_location())
        .collect()
}

fn matches_any(patterns: &Value, name: &str) -> bool {
    patterns
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .any(|pattern| {
            jsonschema::validator_for(&json!({"pattern": pattern}))
                .expect("valid pattern")
                .is_valid(&json!(name))
        })
}

#[derive(Debug)]
enum Annotation {
    /// Not checked.
    Any,
    /// The names in any order. A keyword that applies to none may have no annotation.
    Names(BTreeSet<String>),
    Exactly(Value),
    /// The keyword applies to no item: no annotation or `false`.
    NotApplied,
}

impl Annotation {
    fn names<'n>(names: impl Iterator<Item = &'n String>) -> Self {
        Annotation::Names(names.cloned().collect())
    }

    /// Of a keyword with one subschema per item.
    fn prefix(subschemas: &Value, count: usize) -> Self {
        let subschemas = subschemas.as_array().map_or(0, Vec::len);
        match subschemas.checked_sub(1) {
            Some(_) if count == 0 => Annotation::NotApplied,
            Some(last) if subschemas < count => Annotation::Exactly(json!(last)),
            Some(_) => Annotation::Exactly(json!(true)),
            None => Annotation::NotApplied,
        }
    }

    /// Of a keyword with one subschema for the items that are left.
    fn rest(is_applied: bool) -> Self {
        if is_applied {
            Annotation::Exactly(json!(true))
        } else {
            Annotation::NotApplied
        }
    }

    fn problem(&self, actual: Option<&Value>) -> Option<ProblemKind> {
        let is_expected = match (self, actual) {
            (Annotation::Any, _) => true,
            (Annotation::Names(names), None) => names.is_empty(),
            (Annotation::Names(names), Some(Value::Array(actual))) => {
                let found: Option<BTreeSet<String>> = actual
                    .iter()
                    .map(|name| name.as_str().map(str::to_owned))
                    .collect();
                if found.as_ref() == Some(names) && actual.len() > names.len() {
                    return Some(ProblemKind::RepeatedName);
                }
                found.as_ref() == Some(names)
            }
            (Annotation::Names(_), Some(_)) => false,
            (Annotation::Exactly(expected), actual) => actual == Some(expected),
            (Annotation::NotApplied, actual) => matches!(actual, None | Some(Value::Bool(false))),
        };
        match actual {
            _ if is_expected => None,
            None => Some(ProblemKind::NoAnnotation),
            Some(_) => Some(ProblemKind::WrongAnnotation),
        }
    }
}
