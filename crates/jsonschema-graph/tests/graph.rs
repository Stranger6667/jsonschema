use jsonschema_graph::{Edge, Keyword, NodeId, Position, SchemaGraph};
use referencing::{Draft, Registry};
use serde_json::{json, Map, Value};
use test_case::test_case;

const ROOT: &str = "json-schema:///root";
/// Definitions in the generated `$ref` chain.
const CHAIN_LENGTH: usize = 1000;
/// Stack of the thread that builds the graph: far below what one frame per hop would need.
const SMALL_STACK_SIZE: usize = 256 * 1024;

fn with_graph<T>(schema: &Value, draft: Draft, check: impl FnOnce(&SchemaGraph<'_>) -> T) -> T {
    let registry = Registry::new()
        .draft(draft)
        .add(ROOT, schema)
        .expect("the URI is valid")
        .prepare()
        .expect("the registry builds");
    let root = registry
        .resolver(referencing::uri::from_str(ROOT).expect("the URI is valid"))
        .lookup("")
        .expect("the root resolves");
    let graph = SchemaGraph::build(root).expect("the graph builds");
    check(&graph)
}

fn describe_position(position: Position<'_>) -> String {
    match position {
        Position::Instance => "instance".to_string(),
        Position::Member(name) => format!("member {name}"),
        Position::AnyMember => "any member".to_string(),
        Position::MemberName => "member name".to_string(),
        Position::Item(index) => format!("item {index}"),
        Position::AnyItem => "any item".to_string(),
    }
}

fn describe_edge(graph: &SchemaGraph<'_>, edge: &Edge<'_>) -> String {
    format!(
        "{:?} at {} -> {}",
        edge.keyword,
        describe_position(edge.position),
        graph.node(edge.target).pointer()
    )
}

fn edges_of(graph: &SchemaGraph<'_>, node: NodeId) -> Vec<String> {
    graph
        .edges(node)
        .iter()
        .map(|edge| describe_edge(graph, edge))
        .collect()
}

fn node_at(graph: &SchemaGraph<'_>, pointer: &str) -> NodeId {
    graph
        .nodes()
        .find(|&node| graph.node(node).pointer() == pointer)
        .unwrap_or_else(|| panic!("no node at {pointer}"))
}

#[test_case(&json!({"allOf": [{}, true]}), Draft::Draft202012, &["AllOf at instance -> /allOf/0", "AllOf at instance -> /allOf/1"]; "allOf")]
#[test_case(&json!({"anyOf": [{}], "oneOf": [{}], "not": {}}), Draft::Draft202012, &["AnyOf at instance -> /anyOf/0", "Not at instance -> /not", "OneOf at instance -> /oneOf/0"]; "anyOf, oneOf and not")]
#[test_case(&json!({"if": {}, "then": {}, "else": {}}), Draft::Draft202012, &["Else at instance -> /else", "If at instance -> /if", "Then at instance -> /then"]; "if then else")]
#[test_case(&json!({"then": {}, "else": {}}), Draft::Draft202012, &[]; "then and else without if")]
#[test_case(&json!({"if": {}, "then": {}}), Draft::Draft6, &[]; "if before draft 7")]
#[test_case(&json!({"properties": {"a/b": {}}, "patternProperties": {"^x": {}}, "additionalProperties": {}, "propertyNames": {}}), Draft::Draft202012, &["AdditionalProperties at any member -> /additionalProperties", "PatternProperties at any member -> /patternProperties/^x", "Properties at member a/b -> /properties/a~1b", "PropertyNames at member name -> /propertyNames"]; "object keywords")]
#[test_case(&json!({"prefixItems": [{}, {}], "items": {}, "contains": {}}), Draft::Draft202012, &["Contains at any item -> /contains", "Items at any item -> /items", "PrefixItems at item 0 -> /prefixItems/0", "PrefixItems at item 1 -> /prefixItems/1"]; "array keywords")]
#[test_case(&json!({"items": [{}], "additionalItems": {}}), Draft::Draft7, &["AdditionalItems at any item -> /additionalItems", "Items at item 0 -> /items/0"]; "items written as an array")]
#[test_case(&json!({"prefixItems": [{}]}), Draft::Draft201909, &[]; "prefixItems before 2020-12")]
#[test_case(&json!({"unevaluatedProperties": {}, "unevaluatedItems": {}}), Draft::Draft202012, &["UnevaluatedItems at any item -> /unevaluatedItems", "UnevaluatedProperties at any member -> /unevaluatedProperties"]; "unevaluated keywords")]
#[test_case(&json!({"dependencies": {"a": {}, "b": ["c"]}}), Draft::Draft7, &["Dependencies at instance -> /dependencies/a"]; "dependencies")]
#[test_case(&json!({"dependentSchemas": {"a": {}}}), Draft::Draft202012, &["DependentSchemas at instance -> /dependentSchemas/a"]; "dependentSchemas")]
#[test_case(&json!({"contains": {}, "propertyNames": {}}), Draft::Draft4, &[]; "draft 4 has neither contains nor propertyNames")]
#[test_case(&json!({"$defs": {"a": {}}, "contentSchema": {}, "minimum": 1}), Draft::Draft202012, &[]; "keywords that apply nothing")]
#[test_case(&json!({"dependencies": {"a": "b"}, "not": 1, "items": [null], "properties": {"p": "q"}}), Draft::Draft4, &[]; "values that are not schemas")]
#[test_case(&json!(42), Draft::Draft202012, &[]; "a root that is not a schema")]
fn root_edges(schema: &Value, draft: Draft, expected: &[&str]) {
    with_graph(schema, draft, |graph| {
        assert_eq!(edges_of(graph, graph.root()), expected);
    });
}

#[test_case(Draft::Draft202012, &["Ref at instance -> /$defs/a", "Properties at member p -> /properties/p"]; "beside other keywords")]
#[test_case(Draft::Draft7, &["Ref at instance -> /$defs/a"]; "drafts up to 7 ignore its siblings")]
fn reference_edges(draft: Draft, expected: &[&str]) {
    let schema = json!({
        "$defs": {"a": {}},
        "definitions": {"a": {}},
        "$ref": "#/$defs/a",
        "properties": {"p": {}}
    });
    with_graph(&schema, draft, |graph| {
        assert_eq!(edges_of(graph, graph.root()), expected);
    });
}

#[test]
fn every_name_of_one_schema_is_one_node() {
    let schema = json!({
        "$defs": {
            "inner": {"$id": "https://example.com/inner", "$anchor": "here", "type": "string"}
        },
        "allOf": [
            {"$ref": "#/$defs/inner"},
            {"$ref": "https://example.com/inner"},
            {"$ref": "https://example.com/inner#here"}
        ]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let inner = graph
            .nodes()
            .find(|&node| graph.node(node).resource().as_str() == "https://example.com/inner")
            .expect("the embedded resource is a node");
        let targets: Vec<NodeId> = graph
            .nodes()
            .flat_map(|node| graph.edges(node))
            .filter(|edge| edge.keyword == Keyword::Ref)
            .map(|edge| edge.target)
            .collect();
        assert_eq!(targets, [inner, inner, inner]);
        assert_eq!(graph.incoming()[inner.index()], 3);
        // Its pointer counts from the root of its own resource
        assert_eq!(graph.node(inner).pointer(), "");
    });
}

#[test]
fn definitions_no_keyword_applies_are_not_nodes() {
    let schema = json!({"$defs": {"unused": {"$ref": "#/$defs/missing"}}});
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(graph.nodes().count(), 1);
    });
}

#[test]
fn unresolvable_reference_fails() {
    let schema = json!({"$ref": "#/$defs/missing"});
    let registry = Registry::new()
        .add(ROOT, &schema)
        .expect("the URI is valid")
        .prepare()
        .expect("the registry builds");
    let root = registry
        .resolver(referencing::uri::from_str(ROOT).expect("the URI is valid"))
        .lookup("")
        .expect("the root resolves");
    assert!(SchemaGraph::build(root).is_err());
}

// `a` reaches `b` through its `next` member, and `b` reaches `a` through its first `allOf` branch;
// the root and `leaf` are on no cycle.
#[test]
fn components_follow_references() {
    let schema = json!({
        "$defs": {
            "a": {"properties": {"next": {"$ref": "#/$defs/b"}}},
            "b": {"allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/leaf"}]},
            "leaf": {"type": "string"},
            "self": {"not": {"$ref": "#/$defs/self"}}
        },
        "allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/self"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let components = graph.components();
        let component = |pointer| components.of(node_at(graph, pointer));
        let a = component("/$defs/a");
        assert_eq!(component("/$defs/b"), a);
        assert_eq!(component("/$defs/a/properties/next"), a);
        assert!(components.is_cyclic(a));
        let leaf = component("/$defs/leaf");
        assert!(!components.is_cyclic(leaf));
        assert!(components.is_cyclic(component("/$defs/self")));
        assert!(!components.is_cyclic(component("")));
        // A component comes after every component it reaches.
        assert!(leaf < a);
        assert!(a < component(""));
        assert_eq!(components.members(a).len(), 4);
    });
}

// `a` comes back to its own instance through `allOf`, and to a member through `properties`.
#[test]
fn components_over_some_edges() {
    let schema = json!({
        "$defs": {
            "a": {"allOf": [{"$ref": "#/$defs/a"}], "properties": {"p": {"$ref": "#/$defs/b"}}},
            "b": {"properties": {"q": {"$ref": "#/$defs/b"}}}
        },
        "$ref": "#/$defs/a"
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let components = graph.components_by(|edge| edge.position == Position::Instance);
        let component = |pointer| components.of(node_at(graph, pointer));
        assert!(components.is_cyclic(component("/$defs/a")));
        assert!(!components.is_cyclic(component("/$defs/b")));
        assert!(graph
            .components()
            .is_cyclic(graph.components().of(node_at(graph, "/$defs/b"))));
    });
}

fn chain() -> Value {
    let mut definitions = Map::new();
    for idx in 0..CHAIN_LENGTH {
        let next = if idx + 1 < CHAIN_LENGTH {
            json!({"$ref": format!("#/$defs/C{}", idx + 1)})
        } else {
            json!({"$ref": "#/$defs/C0"})
        };
        definitions.insert(format!("C{idx}"), json!({"properties": {"next": next}}));
    }
    json!({"$defs": definitions, "$ref": "#/$defs/C0"})
}

#[test]
fn long_reference_cycle_builds_on_small_stack() {
    let (nodes, members) = std::thread::Builder::new()
        .stack_size(SMALL_STACK_SIZE)
        .spawn(|| {
            with_graph(&chain(), Draft::Draft202012, |graph| {
                let components = graph.components();
                let first = components.of(node_at(graph, "/$defs/C0"));
                (graph.nodes().count(), components.members(first).len())
            })
        })
        .expect("the thread starts")
        .join()
        .expect("the thread finishes");
    // The root, then each definition and its `next` member.
    assert_eq!(nodes, 1 + 2 * CHAIN_LENGTH);
    assert_eq!(members, 2 * CHAIN_LENGTH);
}
