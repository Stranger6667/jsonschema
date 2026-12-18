use serde_json::Value;
use std::sync::LazyLock;

pub static OPEN_API: &[u8] = include_bytes!("../data/openapi.json");
pub static SWAGGER: &[u8] = include_bytes!("../data/swagger.json");
pub static GEOJSON: &[u8] = include_bytes!("../data/geojson.json");
pub static CITM_SCHEMA: &[u8] = include_bytes!("../data/citm_catalog_schema.json");
pub static FAST_SCHEMA: &[u8] = include_bytes!("../data/fast_schema.json");
pub static FHIR_SCHEMA: &[u8] = include_bytes!("../data/fhir.schema.json");
pub static RECURSIVE_SCHEMA: &[u8] = include_bytes!("../data/recursive_schema.json");
pub static OPEN_API_31: &[u8] = include_bytes!("../data/openapi31.json");
/// One object with 1000 properties, about half of them required.
pub static WIDE_OBJECT_SCHEMA: &[u8] = include_bytes!("../data/wide_object_schema.json");
/// Parameter, property and branch schemas of the size a data generator canonicalizes.
pub static SMALL_SCHEMAS: &[u8] = include_bytes!("../data/small_schemas.json");

pub static ZUORA: &[u8] = include_bytes!("../data/zuora.json");
pub static KUBERNETES: &[u8] = include_bytes!("../data/kubernetes.json");
static CANADA: &[u8] = include_bytes!("../data/canada.json");
static CITM: &[u8] = include_bytes!("../data/citm_catalog.json");
static FAST_VALID: &[u8] = include_bytes!("../data/fast_valid.json");
static FAST_INVALID: &[u8] = include_bytes!("../data/fast_invalid.json");
static FHIR: &[u8] = include_bytes!("../data/patient-example-d.json");
static RECURSIVE_INSTANCE: &[u8] = include_bytes!("../data/recursive_instance.json");
pub static PETSTORE_31: &[u8] = include_bytes!("../data/petstore31.json");
static WIDE_OBJECT_VALID: &[u8] = include_bytes!("../data/wide_object_valid.json");
static WIDE_OBJECT_INVALID: &[u8] = include_bytes!("../data/wide_object_invalid.json");

/// Parses the given JSON fixture slice into a `serde_json::Value`.
///
/// # Panics
///
/// Panics if `slice` does not contain well-formed JSON (fixtures are trusted).
#[must_use]
pub fn read_json(slice: &[u8]) -> Value {
    serde_json::from_slice(slice).expect("Invalid JSON")
}

#[derive(Debug, Clone, Copy)]
pub enum Benchmark {
    OpenAPI,
    Swagger,
    GeoJSON,
    CITM,
    Fast,
    Fhir,
    Recursive,
    OpenAPI31,
    WideObject,
}

type BenchFunc<'a> = dyn FnMut(&str, &Value, &[BenchInstance]) + 'a;

impl Benchmark {
    pub fn iter() -> impl Iterator<Item = Benchmark> {
        [
            Benchmark::OpenAPI,
            Benchmark::Swagger,
            Benchmark::GeoJSON,
            Benchmark::CITM,
            Benchmark::Fast,
            Benchmark::Fhir,
            Benchmark::Recursive,
            Benchmark::OpenAPI31,
            Benchmark::WideObject,
        ]
        .into_iter()
    }
    pub fn run(self, bench: &mut BenchFunc) {
        BENCHMARK_SUITE.run(self, bench);
    }
}

struct BenchData {
    name: &'static str,
    schema: Value,
    instances: Vec<BenchInstance>,
}

#[derive(Debug)]
pub struct BenchInstance {
    pub name: String,
    pub data: Value,
    pub valid: bool,
}

pub struct BenchmarkSuite {
    benchmarks: [LazyLock<BenchData>; 9],
}

impl BenchmarkSuite {
    fn new() -> Self {
        Self {
            benchmarks: [
                LazyLock::new(|| BenchData {
                    name: "Open API",
                    schema: read_json(OPEN_API),
                    instances: vec![BenchInstance {
                        name: "Zuora".to_string(),
                        data: read_json(ZUORA),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "Swagger",
                    schema: read_json(SWAGGER),
                    instances: vec![BenchInstance {
                        name: "Kubernetes".to_string(),
                        data: read_json(KUBERNETES),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "GeoJSON",
                    schema: read_json(GEOJSON),
                    instances: vec![BenchInstance {
                        name: "Canada".to_string(),
                        data: read_json(CANADA),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "CITM",
                    schema: read_json(CITM_SCHEMA),
                    instances: vec![BenchInstance {
                        name: "Catalog".to_string(),
                        data: read_json(CITM),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "Fast",
                    schema: read_json(FAST_SCHEMA),
                    instances: vec![
                        BenchInstance {
                            name: "Valid".to_string(),
                            data: read_json(FAST_VALID),
                            valid: true,
                        },
                        BenchInstance {
                            name: "Invalid".to_string(),
                            data: read_json(FAST_INVALID),
                            valid: false,
                        },
                    ],
                }),
                LazyLock::new(|| BenchData {
                    name: "FHIR",
                    schema: read_json(FHIR_SCHEMA),
                    instances: vec![BenchInstance {
                        name: "Fhir".to_string(),
                        data: read_json(FHIR),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "Recursive",
                    schema: read_json(RECURSIVE_SCHEMA),
                    instances: vec![BenchInstance {
                        name: "StructuredContent".to_string(),
                        data: read_json(RECURSIVE_INSTANCE),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "Open API 3.1",
                    schema: read_json(OPEN_API_31),
                    instances: vec![BenchInstance {
                        name: "Petstore".to_string(),
                        data: read_json(PETSTORE_31),
                        valid: true,
                    }],
                }),
                LazyLock::new(|| BenchData {
                    name: "Wide object",
                    schema: read_json(WIDE_OBJECT_SCHEMA),
                    instances: vec![
                        BenchInstance {
                            name: "Valid".to_string(),
                            data: read_json(WIDE_OBJECT_VALID),
                            valid: true,
                        },
                        BenchInstance {
                            name: "Invalid".to_string(),
                            data: read_json(WIDE_OBJECT_INVALID),
                            valid: false,
                        },
                    ],
                }),
            ],
        }
    }

    fn run(&self, bench_type: Benchmark, bench: &mut BenchFunc) {
        let index = bench_type as usize;
        let data = &self.benchmarks[index];
        bench(data.name, &data.schema, &data.instances);
    }
}

static BENCHMARK_SUITE: LazyLock<BenchmarkSuite> = LazyLock::new(BenchmarkSuite::new);

#[derive(serde::Deserialize)]
pub struct KeywordBenchmark {
    pub name: String,
    pub schema: Value,
    #[serde(default)]
    pub valid: Vec<Value>,
    #[serde(default)]
    pub invalid: Vec<Value>,
}

static KEYWORDS: &[u8] = include_bytes!("../data/keywords.json");
static KEYWORD_BENCHMARKS: LazyLock<Vec<KeywordBenchmark>> =
    LazyLock::new(|| serde_json::from_slice(KEYWORDS).expect("Invalid JSON"));

pub fn run_keyword_benchmarks(bench: &mut BenchFunc) {
    for kb in KEYWORD_BENCHMARKS.iter() {
        for (prefix, valid, values) in [("valid", true, &kb.valid), ("invalid", false, &kb.invalid)]
        {
            let instances: Vec<_> = values
                .iter()
                .enumerate()
                .map(|(idx, instance)| BenchInstance {
                    name: format!("{prefix}/{idx}"),
                    data: instance.clone(),
                    valid,
                })
                .collect();
            bench(&kb.name, &kb.schema, &instances);
        }
    }
}

#[derive(serde::Deserialize)]
pub struct ErrorBenchmark {
    pub name: String,
    pub schema: Value,
    pub instance: Value,
}

static ERROR_CASES: &[u8] = include_bytes!("../data/errors.json");
static ERROR_BENCHMARKS: LazyLock<Vec<ErrorBenchmark>> =
    LazyLock::new(|| serde_json::from_slice(ERROR_CASES).expect("Invalid JSON"));

pub fn run_error_formatting_benchmarks(bench_fn: &mut dyn FnMut(&str, &Value, &Value)) {
    for case in ERROR_BENCHMARKS.iter() {
        bench_fn(&case.name, &case.schema, &case.instance);
    }
}
