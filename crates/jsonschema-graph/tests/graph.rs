use jsonschema_graph::{
    AppliedEdge, Edge, EdgeKind, ExclusiveEdges, Keyword, MemoNode, MergedEdges, NodeId, Position,
    RepeatedEdges, SameInstanceCycle, SchemaGraph, SharedInstances,
};
use referencing::{Draft, Registry};
use serde_json::{json, Map, Value};
use test_case::test_case;

const ROOT: &str = "json-schema:///root";
const ONLY_APPLICATOR: &str = "json-schema:///meta/only-applicator";
const ONLY_CORE: &str = "json-schema:///meta/only-core";
/// Definitions in the generated `$ref` chain.
const CHAIN_LENGTH: usize = 1000;
/// Stack of the thread that builds the graph: far below what one frame per hop would need.
const SMALL_STACK_SIZE: usize = 256 * 1024;

fn with_graph<T>(schema: &Value, draft: Draft, check: impl FnOnce(&SchemaGraph<'_>) -> T) -> T {
    let registry = Registry::new()
        .draft(draft)
        .add(ROOT, schema)
        .expect("the URI is valid")
        .add(
            ONLY_APPLICATOR,
            meta_schema(ONLY_APPLICATOR, &["core", "applicator"]),
        )
        .expect("the URI is valid")
        .add(ONLY_CORE, meta_schema(ONLY_CORE, &["core"]))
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

fn meta_schema(uri: &str, vocabularies: &[&str]) -> Value {
    let vocabularies: Map<String, Value> = vocabularies
        .iter()
        .map(|name| {
            let vocabulary = format!("https://json-schema.org/draft/2020-12/vocab/{name}");
            (vocabulary, json!(true))
        })
        .collect();
    json!({"$id": uri, "$schema": "https://json-schema.org/draft/2020-12/schema", "$vocabulary": vocabularies})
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
#[test_case(&json!({"$id": "directory/", "$defs": {"a": {}}, "$ref": "#/$defs/a"}), Draft::Draft202012, &["Ref at instance -> /$defs/a"]; "a root with a relative $id")]
fn root_edges(schema: &Value, draft: Draft, expected: &[&str]) {
    with_graph(schema, draft, |graph| {
        assert_eq!(edges_of(graph, graph.root()), expected);
    });
}

#[test_case(ONLY_CORE, &[]; "without applicators")]
#[test_case(ONLY_APPLICATOR, &["Not at instance -> /allOf/0/not"]; "with applicators")]
fn edges_follow_the_vocabularies_a_subschema_declares(declared: &str, expected: &[&str]) {
    let schema = json!({"$schema": ONLY_APPLICATOR, "allOf": [{"$schema": declared, "not": {}}]});
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(edges_of(graph, node_at(graph, "/allOf/0")), expected);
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

// `components` is not a keyword, so the `$id` below it starts no resource.
#[test]
fn target_whose_id_does_not_count() {
    let schema = json!({
        "$ref": "#/components/a",
        "components": {"a": {"$id": "https://example.com/a", "not": {}}}
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let nodes: Vec<(&str, &str)> = graph
            .nodes()
            .map(|node| {
                let node = graph.node(node);
                (node.resource().as_str(), node.pointer())
            })
            .collect();
        assert_eq!(
            nodes,
            [
                (ROOT, ""),
                (ROOT, "/components/a"),
                (ROOT, "/components/a/not")
            ]
        );
    });
}

// Both branches carry one `$id`: each is the root of its own resource all the same.
#[test]
fn embedded_resources_sharing_a_uri() {
    let schema = json!({
        "allOf": [
            {"$id": "https://example.com/a", "minLength": 1},
            {"$id": "https://example.com/a", "maxLength": 3}
        ]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let pointers: Vec<&str> = graph
            .nodes()
            .map(|node| graph.node(node).pointer())
            .collect();
        assert_eq!(pointers, ["", "", ""]);
    });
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

fn memo_point_pointers(
    graph: &SchemaGraph<'_>,
    exclusive: impl FnMut(NodeId) -> Vec<ExclusiveEdges>,
) -> Vec<String> {
    graph
        .memo_points(exclusive)
        .into_iter()
        .map(|node| graph.node(node).pointer().to_string())
        .collect()
}

// The root applies `p` twice, and `p` applies `{split}` once more, where `x` is reached along two
// paths: that pair runs once per run of `p`, so the work on `x` multiplies. `x` applies `y` twice,
// so keeping its results saves more than one run.
#[test_case(&json!({"allOf": [{"$ref": "#/$defs/x"}, {"$ref": "#/$defs/x"}]}), &["/$defs/x"]; "allOf branches")]
#[test_case(&json!({"anyOf": [{"$ref": "#/$defs/x"}], "not": {"$ref": "#/$defs/x"}}), &["/$defs/x"]; "anyOf and not")]
#[test_case(&json!({"$ref": "#/$defs/x", "allOf": [{"$ref": "#/$defs/x"}]}), &["/$defs/x"]; "ref beside allOf")]
#[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x"}}, "patternProperties": {"^a": {"$ref": "#/$defs/x"}}}), &["/$defs/x"]; "property and pattern")]
#[test_case(&json!({"items": {"$ref": "#/$defs/x"}, "contains": {"$ref": "#/$defs/x"}}), &["/$defs/x"]; "items and contains")]
#[test_case(&json!({"allOf": [{"properties": {"a": {"$ref": "#/$defs/x"}}}, {"properties": {"a": {"$ref": "#/$defs/x"}}}]}), &["/$defs/x"]; "one member through two branches")]
#[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x"}, "b": {"$ref": "#/$defs/x"}}}), &[]; "different members")]
#[test_case(&json!({"if": true, "then": {"$ref": "#/$defs/x"}, "else": {"$ref": "#/$defs/x"}}), &[]; "then and else")]
#[test_case(&json!({"anyOf": [{"type": "string", "allOf": [{"$ref": "#/$defs/x"}]}, {"type": "object", "allOf": [{"$ref": "#/$defs/x"}]}]}), &[]; "branches of disjoint types")]
#[test_case(&json!({"anyOf": [{"$ref": "#/$defs/x", "type": "string"}, {"$ref": "#/$defs/x", "type": "object"}]}), &[]; "references beside disjoint types")]
#[test_case(&json!({"anyOf": [{"type": "number", "allOf": [{"$ref": "#/$defs/x"}]}, {"type": "integer", "allOf": [{"$ref": "#/$defs/x"}]}]}), &["/$defs/x"]; "branches of number and integer")]
#[test_case(&json!({"allOf": [{"$ref": "#/$defs/x"}]}), &[]; "one path")]
fn memo_points(split: &Value, expected: &[&str]) {
    let schema = json!({
        "$defs": {"x": shared_target(), "y": {"required": ["a"]}, "p": split},
        "allOf": [{"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(memo_point_pointers(graph, |_| Vec::new()), expected);
    });
}

fn shared_target() -> Value {
    json!({"type": "object", "allOf": [{"$ref": "#/$defs/y"}, {"$ref": "#/$defs/y"}]})
}

// `p` applies its first branch in place and through a reference, and nothing keeps the result of
// the run in place, so the one reference to `x` in that branch runs twice. `nested` is reached the
// same way from inside `outer`.
#[test]
fn memo_points_below_a_branch_that_is_also_referenced() {
    let schema = json!({
        "$defs": {
            "x": shared_target(),
            "y": {"required": ["a"]},
            "p": {"allOf": [{"allOf": [{"$ref": "#/$defs/x"}]}, {"$ref": "#/$defs/p/allOf/0"}]},
            "nested": {"allOf": [
                {"$ref": "#/$defs/outer"},
                {"$ref": "#/$defs/outer/not"},
                {"$ref": "#/$defs/outer/not/not"}
            ]},
            "outer": {"not": {"not": {"type": "string"}}}
        },
        "allOf": [{"$ref": "#/$defs/nested"}, {"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(
            memo_point_pointers(graph, |_| Vec::new()),
            ["/$defs/p/allOf/0", "/$defs/x"]
        );
    });
}

// `x` is reached along two paths on each run of `p`, but applies nothing: running it again costs
// no more than looking up its result.
#[test]
fn memo_points_skip_a_target_that_leads_nowhere() {
    let schema = json!({
        "$defs": {
            "x": {"type": "object"},
            "p": {"allOf": [{"$ref": "#/$defs/x"}, {"$ref": "#/$defs/x"}]}
        },
        "allOf": [{"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(
            memo_point_pointers(graph, |_| Vec::new()),
            Vec::<String>::new()
        );
    });
}

// The root reaches `x` along two paths: it runs twice, and nothing below multiplies that.
#[test]
fn memo_points_skip_a_target_reached_twice_only_from_the_root() {
    let schema = json!({
        "$defs": {"x": {"properties": {"next": {"$ref": "#/$defs/x"}}}},
        "allOf": [{"$ref": "#/$defs/x"}, {"$ref": "#/$defs/x"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(
            memo_point_pointers(graph, |_| Vec::new()),
            Vec::<String>::new()
        );
    });
}

// The root applies several members of one cycle to its instance; no two of them lead back to the
// root on one value, so the cycle runs once per instance.
#[test_case(
    &json!({"a": {"properties": {"x": {"$ref": "#"}}}, "b": {"items": {"$ref": "#"}}}),
    &json!([{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]);
    "through different keywords"
)]
#[test_case(
    &json!({"a": {"type": "object", "properties": {"x": {"$ref": "#"}}}, "b": {"items": {"$ref": "#"}}}),
    &json!([{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}, {"type": "string", "allOf": [{"$ref": "#/$defs/a"}]}]);
    "with a member shared by branches of disjoint types"
)]
fn memo_points_skip_members_of_a_cycle_on_one_instance(definitions: &Value, branches: &Value) {
    let schema = json!({"$defs": definitions, "allOf": branches});
    with_graph(&schema, Draft::Draft202012, |graph| {
        assert_eq!(
            memo_point_pointers(graph, |_| Vec::new()),
            Vec::<String>::new()
        );
    });
}

fn one_of_positions(graph: &SchemaGraph<'_>, node: NodeId) -> Vec<usize> {
    graph
        .edges(node)
        .iter()
        .enumerate()
        .filter(|(_, edge)| edge.keyword == Keyword::OneOf)
        .map(|(position, _)| position)
        .collect()
}

// The two `oneOf` branches of `p` are copies of `branch`; `p` runs twice on one instance.
#[test_case(&json!({"allOf": [{"$ref": "#/$defs/x"}]}), SharedInstances::All, &["/$defs/x"]; "together on every value")]
#[test_case(&json!({"allOf": [{"$ref": "#/$defs/x"}]}), SharedInstances::NonObjects, &["/$defs/x"]; "same value, together on non-objects")]
#[test_case(&json!({"items": {"$ref": "#/$defs/x"}}), SharedInstances::NonObjects, &["/$defs/x"]; "item, together on non-objects")]
#[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x"}}}), SharedInstances::NonObjects, &[]; "member, together on non-objects")]
#[test_case(&json!({"allOf": [{"$ref": "#/$defs/x"}]}), SharedInstances::None, &[]; "never together")]
fn memo_points_where_branches_run_together(
    branch: &Value,
    shared: SharedInstances,
    expected: &[&str],
) {
    let schema = json!({
        "$defs": {"x": shared_target(), "y": {"required": ["a"]}, "p": {"oneOf": [branch, branch]}},
        "allOf": [{"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        // The `oneOf` edges run together only on `shared`
        let exclusive = |node| {
            let positions = one_of_positions(graph, node);
            vec![ExclusiveEdges {
                positions,
                lists: Vec::new(),
                apart: shared,
            }]
        };
        assert_eq!(memo_point_pointers(graph, exclusive), expected);
    });
}

// As above with the branches never together apart from the lists, which name them by branch;
// `p` also applies `beside` first, so its `oneOf` edges come after that edge.
#[test_case(&json!({"$ref": "#/$defs/y"}), &[&[0, 1]], &["/$defs/x"]; "one list holds both")]
#[test_case(&json!({"$ref": "#/$defs/y"}), &[&[0], &[1]], &[]; "each in its own list")]
#[test_case(&json!({"type": "object", "allOf": [{"$ref": "#/$defs/x"}]}), &[&[0], &[1]], &["/$defs/x"]; "each beside a schema of its type")]
#[test_case(&json!({"type": "string", "allOf": [{"$ref": "#/$defs/x"}]}), &[&[0], &[1]], &[]; "each beside a schema of another type")]
fn memo_points_where_lists_hold_branches(beside: &Value, lists: &[&[usize]], expected: &[&str]) {
    let branch = json!({"type": "object", "allOf": [{"$ref": "#/$defs/x"}]});
    let schema = json!({
        "$defs": {
            "x": shared_target(),
            "y": {"required": ["a"]},
            "p": {"allOf": [beside], "oneOf": [branch, branch]}
        },
        "allOf": [{"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let exclusive = |node| {
            let positions = one_of_positions(graph, node);
            if positions.is_empty() {
                return Vec::new();
            }
            let lists = lists
                .iter()
                .map(|branches| branches.iter().map(|&branch| positions[branch]).collect())
                .collect();
            vec![ExclusiveEdges {
                positions,
                lists,
                apart: SharedInstances::None,
            }]
        };
        assert_eq!(memo_point_pointers(graph, exclusive), expected);
    });
}

// An object is either `a` or `b`, so each `next` runs one of them and `node` never repeats; `x`
// repeats beside it.
#[test]
fn memo_points_beside_a_cycle_through_exclusive_branches() {
    let split = json!({"allOf": [{"$ref": "#/$defs/x"}, {"$ref": "#/$defs/x"}]});
    let schema = json!({
        "$defs": {
            "x": shared_target(),
            "y": {"required": ["a"]},
            "p": split,
            "node": {"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]},
            "a": {"properties": {"next": {"$ref": "#/$defs/node"}}},
            "b": {"properties": {"next": {"$ref": "#/$defs/node"}}}
        },
        "allOf": [{"$ref": "#/$defs/p"}, {"$ref": "#/$defs/p"}, {"$ref": "#/$defs/node"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let exclusive = |node| {
            vec![ExclusiveEdges {
                positions: one_of_positions(graph, node),
                lists: Vec::new(),
                apart: SharedInstances::NonObjects,
            }]
        };
        assert_eq!(memo_point_pointers(graph, exclusive), ["/$defs/x"]);
    });
}

// `node` applies itself to its `next` member through two `allOf` branches, so one validation
// walks each nested `next` once per path to it.
#[test]
fn memo_points_on_a_cycle() {
    let schema = json!({
        "$defs": {
            "node": {"allOf": [
                {"properties": {"next": {"$ref": "#/$defs/node"}}},
                {"properties": {"next": {"$ref": "#/$defs/node"}}}
            ]},
            "list": {"properties": {"next": {"$ref": "#/$defs/list"}}}
        },
        "anyOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/list"}]
    });
    with_graph(&schema, Draft::Draft202012, |graph| {
        let points = memo_point_pointers(graph, |_| Vec::new());
        assert_eq!(points, vec!["/$defs/node".to_string()]);
    });
}

// `edges` name the subschemas they connect by number. One holding only a reference is merged into
// the edges leading to it, so it is on no cycle itself.
#[test_case(&[(0, 1, Keyword::Ref), (1, 2, Keyword::AllOf)], &[], &[SameInstanceCycle::None; 3]; "no cycle")]
#[test_case(
    &[(0, 1, Keyword::Ref), (1, 1, Keyword::Ref)], &[],
    &[SameInstanceCycle::None, SameInstanceCycle::SingleTarget];
    "target referring to itself"
)]
#[test_case(
    &[(0, 1, Keyword::Ref), (1, 2, Keyword::AnyOf), (2, 1, Keyword::Ref), (2, 3, Keyword::AllOf)], &[],
    &[SameInstanceCycle::None, SameInstanceCycle::SingleTarget, SameInstanceCycle::SingleTarget, SameInstanceCycle::None];
    "target referring to itself below anyOf"
)]
#[test_case(
    &[(0, 1, Keyword::Ref), (1, 2, Keyword::Ref), (2, 1, Keyword::Ref), (2, 3, Keyword::Not)], &[],
    &[SameInstanceCycle::None, SameInstanceCycle::Positive, SameInstanceCycle::Positive, SameInstanceCycle::None];
    "two targets, with not beside the cycle"
)]
#[test_case(
    &[(0, 1, Keyword::Ref), (1, 2, Keyword::Not), (2, 1, Keyword::Ref)], &[],
    &[SameInstanceCycle::None, SameInstanceCycle::Inverting, SameInstanceCycle::None];
    "through not"
)]
#[test_case(&[(0, 1, Keyword::OneOf), (1, 0, Keyword::Ref)], &[], &[SameInstanceCycle::Inverting, SameInstanceCycle::None]; "through oneOf")]
#[test_case(&[(0, 1, Keyword::If), (1, 0, Keyword::Ref)], &[], &[SameInstanceCycle::Inverting, SameInstanceCycle::None]; "through if")]
#[test_case(&[(0, 1, Keyword::Then), (1, 0, Keyword::Ref)], &[], &[SameInstanceCycle::SingleTarget, SameInstanceCycle::None]; "through then")]
#[test_case(&[(0, 1, Keyword::AllOf), (1, 0, Keyword::Ref)], &[0], &[SameInstanceCycle::Inverting, SameInstanceCycle::None]; "with an uncertain keyword")]
fn same_instance_cycles(
    edges: &[(u32, u32, Keyword)],
    unknown: &[u32],
    expected: &[SameInstanceCycle],
) {
    let edges: Vec<AppliedEdge> = edges
        .iter()
        .map(|&(from, to, keyword)| AppliedEdge {
            from: MemoNode::new(from),
            to: MemoNode::new(to),
            kind: EdgeKind::new(keyword, Position::Instance),
        })
        .collect();
    let unknown: Vec<MemoNode> = unknown.iter().copied().map(MemoNode::new).collect();
    assert_eq!(
        MergedEdges::new(expected.len(), &edges, RepeatedEdges::Merged)
            .same_instance_cycles(&unknown)
            .of,
        expected
    );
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
