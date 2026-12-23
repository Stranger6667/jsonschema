//! Every official suite subschema at other places in other documents, through every reader.
#![cfg(target_os = "linux")]

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex},
};

use jsonschema::{
    canonical, Draft, Registry, RegistryBuilder, Retrieve, Uri, ValidationOptions, Validator,
};
use jsonschema_graph::SchemaGraph;
use referencing::uri;
use serde_json::{json, Map, Value};
use suite_schemas::{
    declare, depends_on_place, with_formats, Dialect, Documents, DRAFT_202012, DRAFT_7, SUITE,
};
use test_case::test_case;
use testsuite::{
    loader::{load_files, validate_formats},
    Case,
};

mod locations;
mod suite_schemas;

const ROOT: &str = "http://places.test/root.json";
const DOCUMENT: &str = "http://places.test/other/document.json";
const DOCUMENT_ID: &str = "http://places.test/identified/document.json";
/// The outcome of a reader that panics.
const PANIC: &str = "panic";
const NO_VALIDATION: &str = "http://places.test/no-validation";

/// Where the subschema is and how the root schema names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// A branch of the root schema, without a reference.
    Inline,
    Definition,
    /// A definition whose name needs encoding.
    EncodedName,
    /// Below a keyword that holds no subschemas.
    UnknownKeyword,
    /// In an object that has an identifier but is not a schema.
    NotInSchema,
    /// It is the other document.
    Document,
    DocumentDefinition,
    DocumentUnknownKeyword,
    /// The other document has an identifier unlike its address.
    IdentifiedDocument,
}

impl Place {
    fn is_external(self) -> bool {
        matches!(
            self,
            Place::Document
                | Place::DocumentDefinition
                | Place::DocumentUnknownKeyword
                | Place::IdentifiedDocument
        )
    }

    fn is_below_unknown_keyword(self) -> bool {
        matches!(
            self,
            Place::UnknownKeyword | Place::NotInSchema | Place::DocumentUnknownKeyword
        )
    }
}

const PLACES: &[Place] = &[
    Place::Inline,
    Place::Definition,
    Place::EncodedName,
    Place::UnknownKeyword,
    Place::NotInSchema,
    Place::Document,
    Place::DocumentDefinition,
    Place::DocumentUnknownKeyword,
    Place::IdentifiedDocument,
];

/// What the subschema declares, and whether the reference uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Name {
    Pointer,
    /// The subschema has a relative identifier, and the reference is a pointer.
    PointerToIdentifier,
    Identifier,
    Anchor,
    DynamicAnchor,
}

const NAMES: &[Name] = &[
    Name::Pointer,
    Name::PointerToIdentifier,
    Name::Identifier,
    Name::Anchor,
    Name::DynamicAnchor,
];

/// The meta-schema of the documents around the subschema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Around {
    SameDraft,
    OtherDraft,
    /// The same draft without its validation vocabulary.
    NoValidation,
}

/// Where the documents come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Retriever,
    Registry,
}

/// Answers with a schema that rejects everything for an unknown address, and keeps the address.
#[derive(Clone)]
struct Recorder {
    documents: Arc<BTreeMap<String, Value>>,
    unknown: Arc<Mutex<BTreeSet<String>>>,
}

impl Retrieve for Recorder {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        if let Some(document) = self.documents.get(uri.as_str()) {
            return Ok(document.clone());
        }
        self.unknown
            .lock()
            .expect("no panic while recording")
            .insert(uri.to_string());
        Ok(json!({"not": {}}))
    }
}

/// A suite subschema and what it accepts on its own.
struct Subject<'a> {
    case: &'a Case,
    schema: Value,
    draft: Draft,
    expected: Vec<bool>,
    /// A place inside another resource changes what its references name.
    needs_resource: bool,
}

struct Moved {
    /// The subschema as it is written at the new place.
    schema: Value,
    root: Value,
    documents: BTreeMap<String, Value>,
    /// The document that holds the subschema.
    address: &'static str,
    pointer: String,
    /// `None` when the subschema is part of the root schema.
    reference: Option<String>,
    /// The base URI of the subschema.
    base_uri: String,
}

fn no_validation(draft: Draft) -> Option<Value> {
    let (uri, vocabularies): (_, &[&str]) = match draft {
        Draft::Draft201909 => (
            "https://json-schema.org/draft/2019-09/schema",
            &[
                "https://json-schema.org/draft/2019-09/vocab/core",
                "https://json-schema.org/draft/2019-09/vocab/applicator",
            ],
        ),
        Draft::Draft202012 => (
            DRAFT_202012,
            &[
                "https://json-schema.org/draft/2020-12/vocab/core",
                "https://json-schema.org/draft/2020-12/vocab/applicator",
                "https://json-schema.org/draft/2020-12/vocab/unevaluated",
            ],
        ),
        _ => return None,
    };
    let vocabularies: Map<String, Value> = vocabularies
        .iter()
        .map(|vocabulary| ((*vocabulary).to_string(), json!(true)))
        .collect();
    Some(json!({"$schema": uri, "$id": NO_VALIDATION, "$vocabulary": vocabularies}))
}

/// The subschema at `place`. `None` when it cannot be written there.
fn move_to(dialect: &Dialect, subject: &Subject<'_>, step: Move) -> Option<Moved> {
    let Move {
        place,
        name,
        around,
        beside,
        source,
    } = step;
    let mut documents: BTreeMap<String, Value> = subject
        .case
        .external_schemas
        .iter()
        .map(|(uri, document)| (uri.clone(), declare(document.clone(), dialect.uri)))
        .collect();
    let (around_uri, around_id, definitions) = match around {
        Around::SameDraft => (dialect.uri, dialect.id, dialect.definitions),
        Around::OtherDraft if dialect.draft == Draft::Draft7 => (DRAFT_202012, "$id", "$defs"),
        Around::OtherDraft => (DRAFT_7, "$id", "definitions"),
        Around::NoValidation => {
            documents.insert(NO_VALIDATION.to_string(), no_validation(dialect.draft)?);
            (NO_VALIDATION, dialect.id, dialect.definitions)
        }
    };
    let ignores_siblings =
        |schema: &Value| dialect.ignores_siblings() && schema.get("$ref").is_some();
    let mut schema = subject.schema.clone();
    if beside {
        if subject.needs_resource {
            return None;
        }
        schema = json!({"allOf": [schema, {"$ref": "beside.json"}]});
    }
    if around != Around::SameDraft {
        if !schema.is_object() || ignores_siblings(&schema) {
            return None;
        }
        schema = declare(schema, dialect.uri);
    }
    let own_identifier = schema
        .get(dialect.id)
        .and_then(Value::as_str)
        .map(str::to_string);
    if name != Name::Pointer {
        if !schema.is_object() || own_identifier.is_some() || ignores_siblings(&schema) {
            return None;
        }
        let (keyword, value) = match name {
            Name::Pointer => unreachable!("nothing to declare"),
            Name::PointerToIdentifier | Name::Identifier => (dialect.id, "nested/moved.json"),
            Name::Anchor if dialect.ignores_siblings() => (dialect.id, "#moved"),
            Name::Anchor => ("$anchor", "moved"),
            Name::DynamicAnchor if dialect.draft == Draft::Draft202012 => {
                ("$dynamicAnchor", "moved")
            }
            Name::DynamicAnchor => return None,
        };
        schema[keyword] = json!(value);
        if keyword == dialect.id && around_id != dialect.id {
            schema[around_id] = json!(value);
        }
    }
    let has_resource = own_identifier.is_some()
        || place == Place::Document
        || matches!(name, Name::PointerToIdentifier | Name::Identifier);
    if subject.needs_resource && !has_resource {
        return None;
    }

    // Identifiers and `$schema` below a keyword that holds no subschemas have no meaning
    if place.is_below_unknown_keyword()
        && (name != Name::Pointer || around != Around::SameDraft || subject.needs_resource)
    {
        return None;
    }
    // A retriever does not know the identifiers inside its documents
    if place.is_external() && name == Name::Identifier && source == Source::Retriever {
        return None;
    }
    // Without a `$schema` the document is in the default draft
    if place == Place::Document && !schema.is_object() {
        return None;
    }
    let holding = |keyword: &str, key: &str, base: Value| {
        let mut document = base;
        document[keyword][key] = schema.clone();
        document
    };
    let around_document = json!({"$schema": around_uri});
    let (container, key, encoded) = match place {
        Place::Definition | Place::DocumentDefinition | Place::IdentifiedDocument => {
            (definitions, "moved", "moved")
        }
        Place::EncodedName => (definitions, "a b/c~d%25{e}", "a%20b~1c~0d%2525%7Be%7D"),
        _ => ("components", "moved", "moved"),
    };
    let by_pointer = format!("#/{container}/{encoded}");
    let pointer = format!("/{container}/{}", key.replace('~', "~0").replace('/', "~1"));
    let (address, document_uri, pointer) = match place {
        Place::Inline => (ROOT, ROOT, "/allOf/0".to_string()),
        Place::Definition | Place::EncodedName | Place::UnknownKeyword | Place::NotInSchema => {
            (ROOT, ROOT, pointer)
        }
        Place::Document => (DOCUMENT, DOCUMENT, String::new()),
        Place::DocumentDefinition | Place::DocumentUnknownKeyword => (DOCUMENT, DOCUMENT, pointer),
        Place::IdentifiedDocument => (DOCUMENT, DOCUMENT_ID, pointer),
    };
    let resolve = |base: &str, reference: &str| {
        let resolved =
            uri::resolve_against(&uri::from_str(base).expect("valid URI").borrow(), reference);
        resolved.expect("valid reference").to_string()
    };
    let document_base = if place == Place::Document {
        DOCUMENT
    } else {
        document_uri
    };
    let base_uri = match (name, &own_identifier) {
        (Name::PointerToIdentifier | Name::Identifier, _) => {
            resolve(document_base, "nested/moved.json")
        }
        (_, Some(own)) if !own.starts_with('#') => resolve(document_base, own),
        _ => document_base.to_string(),
    };
    let reference = match name {
        _ if place == Place::Inline => String::new(),
        Name::Identifier => base_uri.clone(),
        Name::Anchor | Name::DynamicAnchor => {
            format!("{}#moved", if place.is_external() { address } else { "" })
        }
        _ if place == Place::Document => DOCUMENT.to_string(),
        _ => format!(
            "{}{by_pointer}",
            if place.is_external() { address } else { "" }
        ),
    };
    if place == Place::Inline && !matches!(name, Name::Pointer | Name::PointerToIdentifier) {
        return None;
    }
    let mut root = json!({"$schema": around_uri, "allOf": [{"$ref": reference}]});
    match place {
        Place::Inline => root["allOf"][0] = schema.clone(),
        Place::Definition | Place::EncodedName | Place::UnknownKeyword => {
            root = holding(container, key, root);
        }
        Place::NotInSchema => {
            root = holding(container, key, root);
            root[container][around_id] = json!("elsewhere/");
        }
        Place::Document => {
            documents.insert(DOCUMENT.to_string(), declare(schema.clone(), dialect.uri));
        }
        Place::DocumentDefinition | Place::DocumentUnknownKeyword => {
            documents.insert(
                DOCUMENT.to_string(),
                holding(container, key, around_document),
            );
        }
        Place::IdentifiedDocument => {
            let mut document = holding(container, key, around_document);
            document[around_id] = json!(DOCUMENT_ID);
            documents.insert(DOCUMENT.to_string(), document);
        }
    }
    if beside {
        documents.insert(
            resolve(&base_uri, "beside.json"),
            json!({"$schema": dialect.uri}),
        );
    }
    Some(Moved {
        schema: match place {
            Place::Document => documents[DOCUMENT].clone(),
            _ => schema,
        },
        reference: (place != Place::Inline).then_some(reference),
        root,
        documents,
        address,
        pointer,
        base_uri,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reader {
    Build,
    /// Paths and locations of the errors and output units of the built validator.
    Locations,
    BuildAt,
    Map,
    /// The entry of the subschema in the map.
    MapEntry,
    MetaSchema,
    Canonicalize,
    CanonicalizeAt,
    Resolver,
    Graph,
}

impl Reader {
    /// The other readers have every document in a registry.
    fn uses_retriever(self) -> bool {
        matches!(
            self,
            Reader::Build | Reader::BuildAt | Reader::Map | Reader::MapEntry
        )
    }
}

/// One way to move a subschema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Move {
    place: Place,
    name: Name,
    around: Around,
    /// Whether a relative reference is beside the subschema.
    beside: bool,
    source: Source,
}

fn moves() -> Vec<Move> {
    let mut moves = Vec::new();
    for &place in PLACES {
        for &name in NAMES {
            for around in [Around::SameDraft, Around::OtherDraft, Around::NoValidation] {
                for beside in [false, true] {
                    for source in [Source::Retriever, Source::Registry] {
                        // Only the meta-schema comes from elsewhere
                        if source == Source::Retriever && !place.is_external() && !beside {
                            continue;
                        }
                        moves.push(Move {
                            place,
                            name,
                            around,
                            beside,
                            source,
                        });
                    }
                }
            }
        }
    }
    moves
}

fn answers(case: &Case, validator: &Validator) -> Vec<bool> {
    case.tests
        .iter()
        .map(|test| validator.is_valid(&test.data))
        .collect()
}

struct Readers<'a> {
    subject: &'a Subject<'a>,
    moved: &'a Moved,
    /// Answers for every document and keeps other addresses.
    recorder: Recorder,
    /// The documents, when they do not come from the retriever.
    registry: Option<&'a Registry<'a>>,
    /// The documents and the root schema.
    whole: &'a Registry<'a>,
}

type Outcome = Result<(), String>;

impl Readers<'_> {
    fn options(&self) -> ValidationOptions<'_> {
        let options = with_formats(self.subject.case, jsonschema::options())
            .with_retriever(self.recorder.clone())
            .with_base_uri(ROOT);
        match self.registry {
            Some(registry) => options.with_registry(registry),
            None => options,
        }
    }

    fn compare(&self, validator: &Validator) -> Outcome {
        let actual = answers(self.subject.case, validator);
        if actual == self.subject.expected {
            Ok(())
        } else {
            Err(format!("{actual:?} instead of {:?}", self.subject.expected))
        }
    }

    fn compare_draft(&self, draft: Draft) -> Outcome {
        if draft == self.subject.draft {
            Ok(())
        } else {
            Err(format!("read in {draft:?}"))
        }
    }

    fn build(&self) -> Result<Validator, String> {
        self.options()
            .build(&self.moved.root)
            .map_err(|error| error.to_string())
    }

    fn locations(&self) -> Outcome {
        // `build` reports its own failures
        let Ok(validator) = self.build() else {
            return Ok(());
        };
        for test in &self.subject.case.tests {
            let problems = locations::check(self.whole, ROOT, &validator, &test.data);
            let unexpected = locations::unexpected(&problems);
            if !unexpected.is_empty() {
                return Err(format!("{unexpected} for {}", test.data));
            }
        }
        Ok(())
    }

    fn canonicalize(&self, pointer: Option<&str>) -> Outcome {
        let options = canonical::options()
            .with_registry(self.whole)
            .with_retriever(self.recorder.clone())
            .with_base_uri(ROOT);
        let options = match validate_formats(self.subject.case) {
            Some(yes) => options.should_validate_formats(yes),
            None => options,
        };
        let canonical = options
            .prepare(&self.moved.root)
            .and_then(|document| match pointer {
                Some(pointer) => document.canonicalize_at(pointer),
                None => document.canonicalize(),
            })
            .map_err(|error| error.to_string())?;
        let schema = canonical.to_json_schema();
        let mut options = self.options();
        if schema.get("$schema").is_none() {
            options = options.with_draft(canonical.draft());
        }
        options
            .build(&schema)
            .map_err(|error| error.to_string())
            .and_then(|validator| self.compare(&validator))
            .map_err(|error| format!("{error} in {schema}"))
    }

    /// `None` when the reader has nothing to read.
    fn read(&self, reader: Reader) -> Option<Outcome> {
        let Moved {
            root,
            address,
            pointer,
            base_uri,
            reference,
            ..
        } = self.moved;
        let in_root = *address == ROOT;
        let is_same_place = |found: &Value, draft: Draft, base: &str| {
            *found == self.moved.schema && draft == self.subject.draft && base == base_uri
        };
        let resolver = || self.whole.resolver(uri::from_str(ROOT).expect("valid URI"));
        Some(match reader {
            Reader::Build => self.build().and_then(|validator| self.compare(&validator)),
            Reader::Locations => self.locations(),
            Reader::BuildAt => {
                let mut documents = self.moved.documents.clone();
                documents.insert(ROOT.to_string(), root.clone());
                self.options()
                    .with_retriever(Recorder {
                        documents: Arc::new(documents),
                        unknown: Arc::clone(&self.recorder.unknown),
                    })
                    .build_at(address, pointer)
                    .map_err(|error| error.to_string())
                    .and_then(|validator| {
                        self.compare_draft(validator.draft())?;
                        self.compare(&validator)
                    })
            }
            Reader::Map => self
                .options()
                .build_map(root)
                .map_err(|error| error.to_string())
                .and_then(|map| self.compare(map.get("#").ok_or("no root entry")?)),
            Reader::MapEntry => {
                if !in_root {
                    return None;
                }
                // `Map` reports its own failures
                let map = self.options().build_map(root).ok()?;
                let validator = map.get(&format!("#{pointer}"))?;
                self.compare_draft(validator.draft())
                    .and_then(|()| self.compare(validator))
            }
            Reader::MetaSchema => jsonschema::meta::options()
                .with_registry(self.whole)
                .validate(root)
                .map_err(|error| error.to_string()),
            Reader::Canonicalize => self.canonicalize(None),
            Reader::CanonicalizeAt => {
                if !in_root {
                    return None;
                }
                self.canonicalize(Some(pointer))
            }
            Reader::Resolver => {
                let reference = reference.as_deref()?;
                resolver()
                    .lookup(reference)
                    .map_err(|error| error.to_string())
                    .and_then(|found| {
                        let (contents, resolver, draft) = found.into_inner();
                        let base = resolver.base_uri();
                        if is_same_place(contents, draft, base.as_str()) {
                            Ok(())
                        } else {
                            Err(format!("read in {draft:?} at {base}"))
                        }
                    })
            }
            Reader::Graph => resolver()
                .lookup("")
                .and_then(SchemaGraph::build)
                .map_err(|error| error.to_string())
                .and_then(|graph| {
                    let is_found = graph.nodes().map(|node| graph.node(node)).any(|node| {
                        is_same_place(node.contents(), node.draft(), node.resource().as_str())
                    });
                    is_found
                        .then_some(())
                        .ok_or_else(|| format!("no node in {base_uri}"))
                }),
        })
    }
}

const READERS: &[Reader] = &[
    Reader::Build,
    Reader::Locations,
    Reader::BuildAt,
    Reader::Map,
    Reader::MapEntry,
    Reader::MetaSchema,
    Reader::Canonicalize,
    Reader::CanonicalizeAt,
    Reader::Resolver,
    Reader::Graph,
];

/// The outcome of every reader that reads `moved`.
fn read_all(subject: &Subject<'_>, moved: &Moved, step: Move) -> Vec<(Reader, Outcome)> {
    let unknown = Arc::default();
    let recorder = Recorder {
        documents: Arc::new(moved.documents.clone()),
        unknown: Arc::clone(&unknown),
    };
    let documents = Registry::new()
        .retriever(recorder.clone())
        .extend(&moved.documents)
        .and_then(RegistryBuilder::prepare)
        .expect("the documents hold every target");
    let whole = documents
        .add(ROOT, &moved.root)
        .and_then(RegistryBuilder::prepare)
        .expect("the documents hold every target");
    let readers = Readers {
        subject,
        moved,
        recorder,
        registry: (step.source == Source::Registry).then_some(&documents),
        whole: &whole,
    };
    unknown.lock().expect("no panic while recording").clear();
    let mut outcomes = Vec::new();
    for &reader in READERS {
        if step.source == Source::Retriever && !reader.uses_retriever() {
            continue;
        }
        // The draft around changes what is read, not where it is
        if reader == Reader::Locations && step.around != Around::SameDraft {
            continue;
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| readers.read(reader)))
            .unwrap_or_else(|_| Some(Err(PANIC.to_string())));
        let unknown = std::mem::take(&mut *unknown.lock().expect("no panic while recording"));
        let Some(outcome) = outcome else { continue };
        let outcome = outcome.and_then(|()| {
            if unknown.is_empty() {
                Ok(())
            } else {
                Err(format!("requests for {unknown:?}"))
            }
        });
        outcomes.push((reader, outcome));
    }
    outcomes
}

/// The subschemas that have a keyword no earlier one with a similar outcome has.
fn subjects<'a>(dialect: &Dialect, cases: impl Iterator<Item = &'a Case>) -> Vec<Subject<'a>> {
    let mut seen = BTreeSet::new();
    let mut subjects = Vec::new();
    for case in cases {
        for pointer in dialect.subschemas(&case.schema) {
            let schema = case
                .schema
                .pointer(&pointer)
                .expect("pointer is into the schema");
            let needs_resource = depends_on_place(schema);
            // Only the whole schema keeps the meaning of its references
            if needs_resource && !pointer.is_empty() {
                continue;
            }
            let documents = Documents(case.external_schemas.clone().into_iter().collect());
            let mut options = with_formats(case, jsonschema::options()).with_retriever(documents);
            if schema.get("$schema").is_none() {
                options = options.with_draft(dialect.draft);
            }
            // A subschema whose references lead out of it does not build
            let Ok(validator) = options.build(schema) else {
                continue;
            };
            let expected = answers(case, &validator);
            let keywords = match schema {
                Value::Object(object) => object.keys().map(String::as_str).collect(),
                Value::Bool(true) => vec!["true"],
                _ => vec!["false"],
            };
            let accepts_and_rejects = expected.contains(&true) && expected.contains(&false);
            let mut is_new = false;
            for keyword in keywords {
                is_new |= seen.insert((keyword, accepts_and_rejects, needs_resource));
            }
            if !is_new {
                continue;
            }
            subjects.push(Subject {
                case,
                schema: schema.clone(),
                draft: validator.draft(),
                expected,
                needs_resource,
            });
        }
    }
    subjects
}

#[test_case(Draft::Draft4; "draft 4")]
#[test_case(Draft::Draft6; "draft 6")]
#[test_case(Draft::Draft7; "draft 7")]
#[test_case(Draft::Draft201909; "draft 2019-09")]
#[test_case(Draft::Draft202012; "draft 2020-12")]
fn moved_suite_subschemas_are_read_the_same(draft: Draft) {
    let dialect = Dialect::new(draft);
    let files = load_files(SUITE, dialect.name).expect("suite loads");
    // What validators answer for these depends on `arbitrary-precision`
    let cases = files
        .iter()
        .filter(|file| !file.relative.contains("bignum"))
        .flat_map(|file| &file.cases);
    let subjects = subjects(&dialect, cases);
    let moves = moves();
    // The base URI does not depend on the subschema beside the reference
    let with_reference = subjects.iter().position(|subject| !subject.needs_resource);
    let mut failures = Vec::new();
    for (index, subject) in subjects.iter().enumerate() {
        for &step in &moves {
            if step.beside && Some(index) != with_reference {
                continue;
            }
            let Some(moved) = move_to(&dialect, subject, step) else {
                continue;
            };
            for (reader, outcome) in read_all(subject, &moved, step) {
                let Err(error) = outcome else { continue };
                failures.push(format!(
                    "{reader:?}, {step:?}: {}\n  schema: {}\n  documents: {}\n  {error}",
                    subject.case.description,
                    moved.root,
                    json!(moved.documents),
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures, the first ones:\n{}",
        failures.len(),
        failures
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
