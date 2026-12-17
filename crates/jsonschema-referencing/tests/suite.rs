#![allow(clippy::needless_pass_by_value)]
use jsonschema_value::{Json, JsonText, Mixed, MixedNode, Node};
use referencing::{DocumentNode, Draft, Registry};
use referencing_testsuite::{suite, Test};

#[suite(
    path = "crates/jsonschema-referencing/tests/suite",
    drafts = [
        "json-schema-draft-04",
        "json-schema-draft-06",
        "json-schema-draft-07",
        "json-schema-draft-2019-09",
        "json-schema-draft-2020-12",
    ],
    xfail = [
        // `fluent-uri` does not normalize 80 port
        "json-schema-draft-04::rfc3986_normalization_on_insertion::test_5",
        "json-schema-draft-04::rfc3986_normalization_on_insertion::test_11",
        "json-schema-draft-04::rfc3986_normalization_on_retrieval::test_5",
        "json-schema-draft-04::rfc3986_normalization_on_retrieval::test_11",
        "json-schema-draft-06::rfc3986_normalization_on_insertion::test_5",
        "json-schema-draft-06::rfc3986_normalization_on_insertion::test_11",
        "json-schema-draft-06::rfc3986_normalization_on_retrieval::test_5",
        "json-schema-draft-06::rfc3986_normalization_on_retrieval::test_11",
        "json-schema-draft-07::rfc3986_normalization_on_insertion::test_5",
        "json-schema-draft-07::rfc3986_normalization_on_insertion::test_11",
        "json-schema-draft-07::rfc3986_normalization_on_retrieval::test_5",
        "json-schema-draft-07::rfc3986_normalization_on_retrieval::test_11",
        "json-schema-draft-2019-09::rfc3986_normalization_on_insertion::test_5",
        "json-schema-draft-2019-09::rfc3986_normalization_on_insertion::test_11",
        "json-schema-draft-2019-09::rfc3986_normalization_on_retrieval::test_5",
        "json-schema-draft-2019-09::rfc3986_normalization_on_retrieval::test_11",
        "json-schema-draft-2020-12::rfc3986_normalization_on_insertion::test_5",
        "json-schema-draft-2020-12::rfc3986_normalization_on_insertion::test_11",
        "json-schema-draft-2020-12::rfc3986_normalization_on_retrieval::test_5",
        "json-schema-draft-2020-12::rfc3986_normalization_on_retrieval::test_11",
    ]
)]
fn test_suite(draft: &'static str, test: Test) {
    let draft = match draft {
        "json-schema-draft-04" => Draft::Draft4,
        "json-schema-draft-06" => Draft::Draft6,
        "json-schema-draft-07" => Draft::Draft7,
        "json-schema-draft-2019-09" => Draft::Draft201909,
        "json-schema-draft-2020-12" => Draft::Draft202012,
        _ => panic!("Unknown draft"),
    };

    // Borrowed `&Value` entries take the builder's draft
    let mut registry = Registry::new().draft(draft);
    for (uri, content) in &test.registry {
        registry = registry
            .add(uri.as_str(), content)
            .expect("Invalid registry input");
    }
    run_assertions(&registry.prepare().expect("Invalid registry"), &test);

    // Owned path: explicit Resource with draft
    let mut registry = Registry::new().draft(draft);
    for (uri, content) in &test.registry {
        registry = registry
            .add(uri.as_str(), draft.create_resource(content.clone()))
            .expect("Invalid registry input");
    }
    run_assertions(&registry.prepare().expect("Invalid registry"), &test);

    // Every document read in place, as JSON text
    let texts: Vec<String> = test
        .registry
        .values()
        .map(|content| serde_json::to_string(content).expect("Serializable"))
        .collect();
    let documents: Vec<_> = texts
        .iter()
        .map(|text| JsonText::parse(text.as_bytes()).expect("Valid JSON"))
        .collect();
    let registry = Registry::new()
        .draft(draft)
        .prepare_with::<Mixed<JsonText>>(
            test.registry
                .keys()
                .zip(&documents)
                .map(|(uri, document)| (uri.as_str(), MixedNode::Native(document.root()))),
        )
        .expect("Invalid registry");
    run_assertions(&registry, &test);
}

fn run_assertions<N: DocumentNode>(registry: &Registry<'_, N>, test: &Test)
where
    for<'r> <N::Json as Json>::Node<'r>: Node<'r, N::Json>,
{
    let resolver = registry.resolver(
        referencing::uri::from_str(test.base_uri.unwrap_or_default()).expect("Invalid base URI"),
    );
    if test.error.is_some() {
        assert!(resolver.lookup(test.reference).is_err());
    } else {
        let mut resolved = resolver.lookup(test.reference).expect("Invalid reference");
        assert_eq!(
            resolved.contents().to_value().as_ref(),
            test.target.as_ref().expect("Should be present")
        );
        let mut then = test.then.as_deref();
        while let Some(then_) = then {
            resolved = resolved
                .resolver()
                .lookup(then_.reference)
                .expect("Invalid reference");
            assert_eq!(
                resolved.contents().to_value().as_ref(),
                then_.target.as_ref().expect("Should be present")
            );
            then = then_.then.as_deref();
        }
    }
}
