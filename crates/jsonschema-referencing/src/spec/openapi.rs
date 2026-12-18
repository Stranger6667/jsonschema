//! Where an Open API document holds its Schema Objects.

use std::collections::VecDeque;

use serde_json::Value;

use crate::{draft::Draft, path::write_escaped_str, resource::unescape_segment};

/// An Open API object that holds Schema Objects, directly or not.
#[derive(Debug, Clone, Copy)]
enum Object {
    Components,
    PathItem,
    Operation,
    Callback,
    Parameter,
    RequestBody,
    Response,
    MediaType,
    Encoding,
    Schema,
}

/// How a field of an Open API object holds other objects.
#[derive(Debug, Clone, Copy)]
enum Field {
    One(Object),
    /// Every item of an array.
    Each(Object),
    /// Every member of an object.
    Named(Object),
    /// Every member of an object that may also hold specification extensions.
    NamedOrExtension(Object),
}

const OPERATIONS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

impl Object {
    fn field(self, name: &str) -> Option<Field> {
        Some(match (self, name) {
            (Object::Components, "schemas") => Field::Named(Object::Schema),
            (Object::Components, "parameters" | "headers")
            | (Object::Response | Object::Encoding, "headers") => Field::Named(Object::Parameter),
            (Object::Components, "requestBodies") => Field::Named(Object::RequestBody),
            (Object::Components, "responses") => Field::Named(Object::Response),
            (Object::Components, "mediaTypes")
            | (Object::Parameter | Object::RequestBody | Object::Response, "content") => {
                Field::Named(Object::MediaType)
            }
            (Object::Components, "pathItems") => Field::Named(Object::PathItem),
            (Object::Components | Object::Operation, "callbacks") => Field::Named(Object::Callback),
            (Object::PathItem | Object::Operation, "parameters") => Field::Each(Object::Parameter),
            (Object::PathItem, "additionalOperations") => Field::Named(Object::Operation),
            (Object::PathItem, name) if OPERATIONS.contains(&name) => Field::One(Object::Operation),
            (Object::Operation, "requestBody") => Field::One(Object::RequestBody),
            (Object::Operation, "responses") => Field::NamedOrExtension(Object::Response),
            (Object::Callback, name) if !is_extension(name) => Field::One(Object::PathItem),
            (Object::Parameter, "schema") | (Object::MediaType, "schema" | "itemSchema") => {
                Field::One(Object::Schema)
            }
            (Object::MediaType | Object::Encoding, "encoding") => Field::Named(Object::Encoding),
            (Object::MediaType | Object::Encoding, "prefixEncoding") => {
                Field::Each(Object::Encoding)
            }
            (Object::MediaType | Object::Encoding, "itemEncoding") => Field::One(Object::Encoding),
            _ => return None,
        })
    }
}

fn is_extension(name: &str) -> bool {
    name.starts_with("x-")
}

/// What the field `name` of an Open API document holds, when Schema Objects are reachable through
/// it.
fn document_field(name: &str) -> Option<Field> {
    match name {
        "components" => Some(Field::One(Object::Components)),
        "paths" => Some(Field::NamedOrExtension(Object::PathItem)),
        "webhooks" => Some(Field::Named(Object::PathItem)),
        _ => None,
    }
}

/// The Schema Object a JSON Pointer into an Open API document passes through.
#[derive(Debug)]
pub(crate) struct EnteredSchemaObject<'a, 'p> {
    pub(crate) contents: &'a Value,
    /// The pointer inside the Schema Object, without the leading `/`. `None` at its root.
    pub(crate) rest: Option<&'p str>,
}

/// Where a JSON Pointer is in an Open API document.
#[derive(Debug, Clone, Copy)]
enum Position {
    Document,
    /// In what a field holds.
    Held(Field),
}

/// Follow `pointer`, percent-decoded and without the leading `/`, to the first Schema Object on its
/// way.
pub(crate) fn enter_schema_object<'a, 'p>(
    document: &'a Value,
    pointer: &'p str,
) -> Option<EnteredSchemaObject<'a, 'p>> {
    let mut position = Position::Document;
    let mut contents = document;
    let mut rest = Some(pointer);
    loop {
        if let Position::Held(Field::One(Object::Schema)) = position {
            // A pointer goes on only into a schema.
            return (rest.is_none() || contents.is_object() || contents.is_boolean())
                .then_some(EnteredSchemaObject { contents, rest });
        }
        let (segment, after) = match rest?.split_once('/') {
            Some((segment, after)) => (segment, Some(after)),
            None => (rest?, None),
        };
        rest = after;
        let name = unescape_segment(segment);
        let field = match position {
            Position::Document => document_field(&name)?,
            Position::Held(Field::One(object)) => object.field(&name)?,
            Position::Held(Field::Each(object)) => {
                // Read as the pointer walk reads an index, which takes `00` and `+0` too.
                contents = contents.as_array()?.get(name.parse::<usize>().ok()?)?;
                position = Position::Held(Field::One(object));
                continue;
            }
            Position::Held(Field::NamedOrExtension(_)) if is_extension(&name) => return None,
            Position::Held(Field::Named(object) | Field::NamedOrExtension(object)) => {
                contents = contents.as_object()?.get(&*name)?;
                position = Position::Held(Field::One(object));
                continue;
            }
        };
        contents = contents.as_object()?.get(&*name)?;
        position = Position::Held(field);
    }
}

/// The URI an Open API document assigns to itself, which is also its base URI. Open API has the
/// field from 3.2 on.
pub(crate) fn self_uri(document: &Value) -> Option<&str> {
    let self_uri = document.get("$self")?.as_str()?;
    let (major, rest) = document.get("openapi")?.as_str()?.split_once('.')?;
    let minor = rest.split_once('.').map_or(rest, |(minor, _)| minor);
    let version = (major.parse::<u64>().ok()?, minor.parse::<u64>().ok()?);
    (version >= (3, 2)).then(|| self_uri.trim_end_matches('#'))
}

/// A Schema Object that is a JSON object, with its JSON Pointer in the document.
#[derive(Debug)]
pub(crate) struct SchemaObject<'a> {
    pub(crate) pointer: String,
    pub(crate) contents: &'a Value,
}

/// An Open API object still to look into.
#[derive(Debug)]
struct Pending<'a> {
    object: Object,
    contents: &'a Value,
    pointer: String,
}

/// Schema Objects of an Open API document, those nearer its root first, without the schemas nested
/// in them.
pub(crate) fn schema_objects(document: &Value) -> Vec<SchemaObject<'_>> {
    let mut schemas = Vec::new();
    let mut pending = VecDeque::new();
    for (name, pointer) in [
        ("components", "/components"),
        ("paths", "/paths"),
        ("webhooks", "/webhooks"),
    ] {
        if let (Some(field), Some(value)) = (document_field(name), document.get(name)) {
            enqueue(field, value, pointer.to_owned(), &mut pending);
        }
    }
    while let Some(Pending {
        object,
        contents,
        pointer,
    }) = pending.pop_front()
    {
        if let Object::Schema = object {
            schemas.push(SchemaObject { pointer, contents });
            continue;
        }
        for (name, value) in contents.as_object().into_iter().flatten() {
            if let Some(field) = object.field(name) {
                let mut pointer = child_pointer(&pointer, name.len());
                write_escaped_str(&mut pointer, name);
                enqueue(field, value, pointer, &mut pending);
            }
        }
    }
    schemas
}

fn enqueue<'a>(
    field: Field,
    value: &'a Value,
    pointer: String,
    pending: &mut VecDeque<Pending<'a>>,
) {
    match (field, value) {
        (Field::One(object), Value::Object(_)) => pending.push_back(Pending {
            object,
            contents: value,
            pointer,
        }),
        (Field::Each(object), Value::Array(items)) => {
            for (index, contents) in items.iter().enumerate() {
                if contents.is_object() {
                    let mut digits = itoa::Buffer::new();
                    let index = digits.format(index);
                    let mut pointer = child_pointer(&pointer, index.len());
                    pointer.push_str(index);
                    pending.push_back(Pending {
                        object,
                        contents,
                        pointer,
                    });
                }
            }
        }
        (Field::Named(object) | Field::NamedOrExtension(object), Value::Object(members)) => {
            let has_extensions = matches!(field, Field::NamedOrExtension(_));
            for (name, contents) in members {
                if contents.is_object() && !(has_extensions && is_extension(name)) {
                    let mut pointer = child_pointer(&pointer, name.len());
                    write_escaped_str(&mut pointer, name);
                    pending.push_back(Pending {
                        object,
                        contents,
                        pointer,
                    });
                }
            }
        }
        _ => {}
    }
}

/// `parent` with a `/`, and room for a token of `token_length` bytes.
fn child_pointer(parent: &str, token_length: usize) -> String {
    let mut pointer = String::with_capacity(parent.len() + 1 + token_length);
    pointer.push_str(parent);
    pointer.push('/');
    pointer
}

/// The draft of Schema Objects that declare none, from the document's `jsonSchemaDialect`.
pub(crate) fn default_draft(document: &Value) -> Draft {
    dialect_draft(Draft::default(), document.get("jsonSchemaDialect"))
}

/// The draft of a Schema Object in a document whose Schema Objects default to `default`.
pub(crate) fn schema_draft(default: Draft, schema: &Value) -> Draft {
    dialect_draft(default, schema.get("$schema"))
}

/// The draft a dialect URI names. A dialect of its own extends `default`.
fn dialect_draft(default: Draft, dialect: Option<&Value>) -> Draft {
    match dialect.and_then(Value::as_str).map(Draft::from_schema_uri) {
        None | Some(Draft::Unknown) => default,
        Some(known) => known,
    }
}
