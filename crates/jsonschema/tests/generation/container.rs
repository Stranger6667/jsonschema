use std::collections::HashSet;

use hegel::generators as gs;
use jsonschema::{
    canonical::{
        ArrayView, CanonicalSchema, Containment, ContainsView, Distinctness, ObjectView,
        ObjectViolationView, Satisfiability,
    },
    Draft,
};
use serde_json::{json, Value};

use super::{
    fraction::Fraction, pool::arbitrary_scalar, size_maximum, size_minimum, Sampler, MAX_ATTEMPTS,
    MAX_SIZE,
};

// What `uniqueItems` counts as one value: numbers compare by value across their forms.
fn uniqueness_key(value: &Value) -> String {
    match value {
        Value::Number(number) => match Fraction::from_number(number) {
            Some(fraction) => format!("{}/{}", fraction.numerator, fraction.denominator),
            None => value.to_string(),
        },
        _ => value.to_string(),
    }
}

fn node_validator(schema: &CanonicalSchema) -> Option<jsonschema::Validator> {
    jsonschema::options()
        .with_draft(schema.draft())
        .build(&schema.to_json_schema())
        .ok()
}

// The validator's own ECMA engine decides which names a pattern matches.
fn pattern_matcher(draft: Draft, pattern: &str) -> Option<jsonschema::Validator> {
    jsonschema::options()
        .with_draft(draft)
        .build(&json!({"type": "string", "pattern": pattern}))
        .ok()
}

struct ContainsRequirement<'a> {
    schema: &'a CanonicalSchema,
    need: u64,
}

// An element added for `contains` must also pass `items`.
fn contains_element(
    requirement: &CanonicalSchema,
    items: Option<&CanonicalSchema>,
) -> CanonicalSchema {
    match items {
        Some(tail) => match requirement.intersect(tail) {
            Ok(joint) => joint,
            Err(_) => requirement.clone(),
        },
        None => requirement.clone(),
    }
}

fn plan_contains(contains: &[ContainsView]) -> Option<Vec<ContainsRequirement<'_>>> {
    let mut requirements = Vec::new();
    for entry in contains {
        let need = entry
            .min_contains
            .as_ref()
            .map_or(1, |bound| bound.as_u64().unwrap_or(u64::MAX));
        let cap = size_maximum(entry.max_contains.as_ref());
        if need > cap || need > MAX_SIZE {
            return None;
        }
        requirements.push(ContainsRequirement {
            schema: &entry.schema,
            need,
        });
    }
    Some(requirements)
}

/// Narrow prefix positions toward each `contains` schema where it covers them or their intersection
/// is satisfiable; what remains comes back as element schemas to append.
fn place_contains_matches(
    requirements: &[ContainsRequirement<'_>],
    prefix: &mut [CanonicalSchema],
    items: Option<&CanonicalSchema>,
) -> Vec<CanonicalSchema> {
    let mut appends = Vec::new();
    for requirement in requirements {
        let mut missing = requirement.need;
        // Prefix positions the `contains` schema already covers count as matches.
        for entry in prefix.iter() {
            if missing > 0 && matches!(requirement.schema.covers(entry), Ok(Containment::Yes)) {
                missing -= 1;
            }
        }
        // Narrowing a further prefix position toward the `contains` schema spends no appended slot.
        for entry in prefix.iter_mut() {
            if missing == 0 {
                break;
            }
            if matches!(requirement.schema.covers(entry), Ok(Containment::Yes)) {
                continue;
            }
            if let Ok(narrowed) = entry.intersect(requirement.schema) {
                if narrowed.satisfiability() != Satisfiability::No {
                    *entry = narrowed;
                    missing -= 1;
                }
            }
        }
        for _ in 0..missing {
            appends.push(contains_element(requirement.schema, items));
        }
    }
    appends
}

pub(crate) fn draw_array(sampler: &Sampler<'_>, view: ArrayView) -> Option<Value> {
    let ArrayView {
        min_items,
        max_items,
        distinctness,
        prefix_items,
        items,
        contains,
    } = view;
    let minimum = size_minimum(min_items.as_ref());
    if minimum > MAX_SIZE {
        return None;
    }
    let maximum = size_maximum(max_items.as_ref());
    if maximum < minimum {
        return None;
    }
    let capped_maximum = usize::try_from(maximum.min(MAX_SIZE + 4)).expect("capped maximum fits");
    // `prefixItems` accepts arrays shorter than the prefix, so the prefix stops at `maxItems`.
    let mut prefix: Vec<CanonicalSchema> = prefix_items.into_iter().take(capped_maximum).collect();
    let requirements = plan_contains(&contains)?;
    let mut appends = place_contains_matches(&requirements, &mut prefix, items.as_ref());
    let mut drawn = Vec::new();
    let mut truncated = false;
    for entry in &prefix {
        // An undrawable position truncates the array there rather than declining it.
        if let Some(value) = sampler.descend(entry) {
            drawn.push(value);
        } else {
            truncated = true;
            break;
        }
    }
    if truncated {
        // The counts above assumed the whole prefix; behind a truncation every `contains` schema
        // appends its full count.
        appends.clear();
        for requirement in &requirements {
            for _ in 0..requirement.need {
                appends.push(contains_element(requirement.schema, items.as_ref()));
            }
        }
    }
    if drawn.len() + appends.len() > capped_maximum {
        return None;
    }
    for element in &appends {
        drawn.push(sampler.descend(element)?);
    }
    // Filler drawn from `items` and the negation of each `contains` with `maxContains`, where
    // satisfiable, cannot raise those counts.
    let narrowed_items = items.as_ref().and_then(|tail| {
        let mut narrowed = tail.clone();
        for requirement in contains
            .iter()
            .filter(|requirement| requirement.max_contains.is_some())
        {
            narrowed = requirement
                .schema
                .negate()
                .ok()
                .and_then(|negation| narrowed.intersect(&negation).ok())?;
        }
        (narrowed.satisfiability() != Satisfiability::No).then_some(narrowed)
    });
    let fill = || -> Option<Value> {
        match (&narrowed_items, &items) {
            (Some(narrowed_items), _) => sampler.descend(narrowed_items),
            (None, Some(tail)) => sampler.descend(tail),
            (None, None) => Some(sampler.tc.draw(arbitrary_scalar())),
        }
    };
    while (drawn.len() as u64) < minimum {
        drawn.push(fill()?);
    }
    match distinctness {
        Distinctness::AllDistinct => {
            let mut seen = HashSet::new();
            drawn.retain(|item| seen.insert(uniqueness_key(item)));
            // Deduplication can fall below the minimum; a few fresh draws may climb back.
            for _ in 0..4 {
                if drawn.len() as u64 >= minimum {
                    break;
                }
                let fresh = fill()?;
                if seen.insert(uniqueness_key(&fresh)) {
                    drawn.push(fresh);
                }
            }
            if (drawn.len() as u64) < minimum {
                return None;
            }
        }
        Distinctness::SomeRepeated => {
            if drawn.len() < 2 {
                return None;
            }
            let first = drawn[0].clone();
            if drawn.len() < capped_maximum {
                drawn.push(first);
            } else {
                // No room to append, so the last position holds the repeat.
                let last = drawn.len() - 1;
                drawn[last] = first;
            }
        }
        Distinctness::Unconstrained => {}
    }
    Some(Value::Array(drawn))
}

struct ObjectDraw<'a> {
    sampler: &'a Sampler<'a>,
    draft: Draft,
    view: &'a ObjectView,
    // Pattern schemas paired with the validator deciding which names they match.
    pattern_matchers: Vec<(jsonschema::Validator, &'a CanonicalSchema)>,
}

impl ObjectDraw<'_> {
    /// The schemas a key's value must match: its named schema and every matching pattern schema.
    fn value_for(&self, key: &str) -> Option<Value> {
        let mut parts: Vec<&CanonicalSchema> = Vec::new();
        if let Some(entry) = self.view.properties.get(key) {
            parts.push(entry);
        }
        for (matcher, entry) in &self.pattern_matchers {
            if matcher.is_valid(&Value::String(key.to_owned())) {
                parts.push(entry);
            }
        }
        match parts.as_slice() {
            [] => match &self.view.additional_properties {
                Some(additional) => self.sampler.descend(additional),
                None => Some(self.sampler.tc.draw(arbitrary_scalar())),
            },
            [only] => self.sampler.descend(only),
            [first, rest @ ..] => {
                let mut joint = (*first).clone();
                for part in rest {
                    joint = joint.intersect(part).ok()?;
                }
                self.sampler.descend(&joint)
            }
        }
    }

    /// A fresh key name satisfying `propertyNames`, or `None` when this attempt has none.
    fn drawn_name(&self) -> Option<String> {
        match &self.view.property_names {
            Some(names) => match self.sampler.descend(names) {
                Some(Value::String(name)) => Some(name),
                _ => None,
            },
            None => Some(self.sampler.tc.draw(gs::text().max_size(5))),
        }
    }

    fn inject_name_violation(
        &self,
        object: &mut serde_json::Map<String, Value>,
        name_schema: &CanonicalSchema,
    ) -> Option<()> {
        let refuses = node_validator(name_schema)?;
        for _ in 0..MAX_ATTEMPTS {
            let Some(name) = self.drawn_name() else {
                continue;
            };
            if object.contains_key(&name) || refuses.is_valid(&Value::String(name.clone())) {
                continue;
            }
            let Some(value) = self.value_for(&name) else {
                continue;
            };
            object.insert(name, value);
            return Some(());
        }
        None
    }

    fn inject_undeclared_violation(
        &self,
        object: &mut serde_json::Map<String, Value>,
        names: &[String],
        patterns: &[String],
        additional: &CanonicalSchema,
    ) -> Option<()> {
        let matchers: Vec<jsonschema::Validator> = patterns
            .iter()
            .filter_map(|pattern| pattern_matcher(self.draft, pattern))
            .collect();
        if matchers.len() != patterns.len() {
            return None;
        }
        let negation = additional.negate().ok();
        let rejects = node_validator(additional)?;
        for _ in 0..MAX_ATTEMPTS {
            let name = self.sampler.tc.draw(gs::text().max_size(5));
            if object.contains_key(&name)
                || names.contains(&name)
                || matchers
                    .iter()
                    .any(|matcher| matcher.is_valid(&Value::String(name.clone())))
            {
                continue;
            }
            let value = if let Some(negation) = &negation {
                self.sampler.descend(negation)
            } else {
                let candidate = self.sampler.tc.draw(arbitrary_scalar());
                (!rejects.is_valid(&candidate)).then_some(candidate)
            };
            let Some(value) = value else {
                continue;
            };
            object.insert(name, value);
            return Some(());
        }
        None
    }

    fn inject_pattern_violation(
        &self,
        object: &mut serde_json::Map<String, Value>,
        pattern: &str,
        schema: &CanonicalSchema,
    ) -> Option<()> {
        let names = jsonschema::canonical::options()
            .with_draft(self.draft)
            .canonicalize(&json!({"type": "string", "pattern": pattern}))
            .ok()?;
        let negation = schema.negate().ok();
        let rejects = node_validator(schema)?;
        for _ in 0..MAX_ATTEMPTS {
            let Some(Value::String(name)) = self.sampler.descend(&names) else {
                continue;
            };
            if object.contains_key(&name) {
                continue;
            }
            let value = if let Some(negation) = &negation {
                self.sampler.descend(negation)
            } else {
                let candidate = self.sampler.tc.draw(arbitrary_scalar());
                (!rejects.is_valid(&candidate)).then_some(candidate)
            };
            let Some(value) = value else {
                continue;
            };
            object.insert(name, value);
            return Some(());
        }
        None
    }
}

pub(crate) fn draw_object(sampler: &Sampler<'_>, draft: Draft, view: &ObjectView) -> Option<Value> {
    let minimum = size_minimum(view.min_properties.as_ref());
    if minimum > MAX_SIZE {
        return None;
    }
    let maximum = size_maximum(view.max_properties.as_ref());
    let injected = view.violations.len() as u64;
    if maximum < minimum || view.required.len() as u64 + injected > maximum {
        return None;
    }
    // Violation entries land last, each with a key of its own, so the base draw keeps
    // that much of the maximum free.
    let budget = maximum - injected;
    let pattern_matchers: Vec<(jsonschema::Validator, &CanonicalSchema)> = view
        .pattern_properties
        .iter()
        .filter_map(|(pattern, entry)| {
            pattern_matcher(draft, pattern).map(|matcher| (matcher, entry))
        })
        .collect();
    let draw = ObjectDraw {
        sampler,
        draft,
        view,
        pattern_matchers,
    };
    let mut object = serde_json::Map::new();
    for key in &view.required {
        let value = draw.value_for(key)?;
        object.insert(key.clone(), value);
    }
    for key in view.properties.keys() {
        if object.len() as u64 >= budget {
            break;
        }
        if !object.contains_key(key) && sampler.tc.draw(gs::booleans()) {
            // An optional entry whose value cannot be drawn is left out.
            if let Some(value) = draw.value_for(key) {
                object.insert(key.clone(), value);
            }
        }
    }
    for pattern in view.pattern_properties.keys().take(2) {
        if object.len() as u64 >= budget {
            break;
        }
        if regex::Regex::new(pattern).is_err() {
            continue;
        }
        if sampler.tc.draw(gs::booleans()) {
            let key = sampler.tc.draw(gs::from_regex(pattern));
            if !object.contains_key(&key) {
                if let Some(value) = draw.value_for(&key) {
                    object.insert(key, value);
                }
            }
        }
    }
    // Keys past the named ones, drawn from `propertyNames` where present.
    for _ in 0..2 {
        if object.len() as u64 >= budget {
            break;
        }
        if !sampler.tc.draw(gs::booleans()) {
            continue;
        }
        let Some(name) = draw.drawn_name() else {
            continue;
        };
        if object.contains_key(&name) {
            continue;
        }
        if let Some(value) = draw.value_for(&name) {
            object.insert(name, value);
        }
    }
    // Keys filling `minProperties` come from `propertyNames` where present; a closed name set can
    // run out, and the attempts cap turns that into a decline.
    let fill_target = minimum.saturating_sub(injected).min(budget);
    for _ in 0..MAX_ATTEMPTS {
        if object.len() as u64 >= fill_target {
            break;
        }
        let name = match &view.property_names {
            Some(_) => match draw.drawn_name() {
                Some(name) => name,
                None => continue,
            },
            None => format!("k{}", object.len()),
        };
        if object.contains_key(&name) {
            continue;
        }
        let Some(value) = draw.value_for(&name) else {
            continue;
        };
        object.insert(name, value);
    }
    if (object.len() as u64) < fill_target {
        return None;
    }
    for violation in &view.violations {
        match violation {
            ObjectViolationView::NameFails(name_schema) => {
                draw.inject_name_violation(&mut object, name_schema)?;
            }
            ObjectViolationView::UndeclaredValueFails {
                names,
                patterns,
                additional,
            } => {
                draw.inject_undeclared_violation(&mut object, names, patterns, additional)?;
            }
            ObjectViolationView::PatternValueFails { pattern, schema } => {
                draw.inject_pattern_violation(&mut object, pattern, schema)?;
            }
        }
    }
    if (object.len() as u64) < minimum {
        return None;
    }
    Some(Value::Object(object))
}
