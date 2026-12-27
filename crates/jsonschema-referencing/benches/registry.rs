use codspeed_criterion_compat::{
    criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion,
};
use referencing::{Draft, OpenApi, Registry, SPECIFICATIONS};
use serde_json::{json, Value};

static DRAFT4: &[u8] = include_bytes!("../../benchmark/data/subresources/draft4.json");
static DRAFT6: &[u8] = include_bytes!("../../benchmark/data/subresources/draft6.json");
static DRAFT7: &[u8] = include_bytes!("../../benchmark/data/subresources/draft7.json");
static DRAFT201909: &[u8] = include_bytes!("../../benchmark/data/subresources/draft201909.json");
static DRAFT202012: &[u8] = include_bytes!("../../benchmark/data/subresources/draft202012.json");

fn bench_subresources(c: &mut Criterion) {
    let drafts = [
        (Draft::Draft4, DRAFT4, "draft 4"),
        (Draft::Draft6, DRAFT6, "draft 6"),
        (Draft::Draft7, DRAFT7, "draft 7"),
        (Draft::Draft201909, DRAFT201909, "draft 2019-09"),
        (Draft::Draft202012, DRAFT202012, "draft 2020-12"),
    ];

    let mut group = c.benchmark_group("registry");

    for (draft, data, name) in &drafts {
        let schema = benchmark::read_json(data);

        group.bench_with_input(
            BenchmarkId::new("prepare_borrowed", name),
            &schema,
            |b, schema| {
                b.iter_batched(
                    || draft.create_resource_ref(schema),
                    |resource| {
                        Registry::new()
                            .add("http://example.com/schema.json", resource)
                            .expect("Invalid registry input")
                            .prepare()
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        // Owned cases force the registry to store persistent pointers for discovered entries.
        group.bench_with_input(
            BenchmarkId::new("prepare_owned", name),
            &schema,
            |b, schema| {
                b.iter_batched(
                    || draft.create_resource(schema.clone()),
                    |resource| {
                        Registry::new()
                            .add("http://example.com/schema.json", resource)
                            .expect("Invalid registry input")
                            .prepare()
                    },
                    BatchSize::SmallInput,
                );
            },
        );
    }
    let drafts = [
        (Draft::Draft4, benchmark::GEOJSON, "GeoJSON"),
        (Draft::Draft4, benchmark::SWAGGER, "Swagger"),
        (Draft::Draft4, benchmark::OPEN_API, "Open API"),
        (Draft::Draft4, benchmark::CITM_SCHEMA, "CITM"),
        (Draft::Draft7, benchmark::FAST_SCHEMA, "Fast"),
    ];

    for (draft, data, name) in &drafts {
        let schema = benchmark::read_json(data);

        group.bench_with_input(
            BenchmarkId::new("prepare_borrowed_with_specifications", name),
            &schema,
            |b, schema| {
                b.iter_batched(
                    || (draft.create_resource_ref(schema), &*SPECIFICATIONS),
                    |(resource, registry)| {
                        registry
                            .add("http://example.com/schema.json", resource)
                            .expect("Invalid registry input")
                            .prepare()
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        group.bench_with_input(
            BenchmarkId::new("prepare_owned_with_specifications", name),
            &schema,
            |b, schema| {
                b.iter_batched(
                    || (draft.create_resource(schema.clone()), &*SPECIFICATIONS),
                    |(resource, registry)| {
                        registry
                            .add("http://example.com/schema.json", resource)
                            .expect("Invalid registry input")
                            .prepare()
                    },
                    BatchSize::SmallInput,
                );
            },
        );
    }

    let documents = [
        (benchmark::PETSTORE_31, "Petstore"),
        (benchmark::ZUORA, "Zuora"),
    ];

    for (data, name) in &documents {
        let document = benchmark::read_json(data);

        group.bench_with_input(
            BenchmarkId::new("prepare_borrowed_openapi_document", name),
            &document,
            |b, document| {
                b.iter_batched(
                    || OpenApi::document(document),
                    |document| {
                        Registry::new()
                            .add("http://example.com/openapi.json", document)
                            .expect("Invalid registry input")
                            .prepare()
                    },
                    BatchSize::SmallInput,
                );
            },
        );
    }

    group.finish();
}

const DOCUMENTS: usize = 1000;

fn bench_many_documents(c: &mut Criterion) {
    let documents: Vec<(String, Value)> = (0..DOCUMENTS)
        .map(|index| {
            let next = (index + 1) % DOCUMENTS;
            (
                format!("http://example.com/{index}.json"),
                json!({"properties": {"next": {"$ref": format!("{next}.json")}}}),
            )
        })
        .collect();
    c.bench_function(
        &format!("registry/prepare_borrowed/{DOCUMENTS} documents"),
        |b| {
            b.iter_with_large_drop(|| {
                Registry::new()
                    .extend(documents.iter().map(|(uri, document)| (uri, document)))
                    .expect("Invalid registry input")
                    .prepare()
            });
        },
    );
}

criterion_group!(benches, bench_subresources, bench_many_documents);
criterion_main!(benches);
