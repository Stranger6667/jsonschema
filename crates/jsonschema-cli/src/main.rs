#![allow(clippy::print_stdout, clippy::print_stderr)]
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    convert::Infallible,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    str::FromStr,
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use jsonschema::{
    canonical::{CanonicalSchema, CanonicalView, Containment, RawReason, UnknownContainmentReason},
    json::{Node, SerdeJson},
    Retrieve,
};
use percent_encoding::{percent_encode, AsciiSet, CONTROLS};
use serde_json::{json, Value};

// A reader that stops early (`| head`) ends the run with the status SIGPIPE would give it.
macro_rules! out {
    ($($arg:tt)*) => {
        if let Err(error) = writeln!(io::stdout(), $($arg)*) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                #[allow(clippy::exit)]
                std::process::exit(141);
            }
            panic!("failed printing to stdout: {error}");
        }
    };
}

/// Ordered by precedence: a run reports the worst outcome among its inputs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    Valid,
    Invalid,
    Error,
}

const EXIT_USAGE: u8 = 2;
const EXIT_UNDECIDED: u8 = 4;

impl From<Verdict> for ExitCode {
    fn from(verdict: Verdict) -> ExitCode {
        match verdict {
            Verdict::Valid => ExitCode::SUCCESS,
            Verdict::Invalid => ExitCode::from(1),
            Verdict::Error => ExitCode::from(3),
        }
    }
}

impl From<bool> for Verdict {
    fn from(valid: bool) -> Verdict {
        if valid {
            Verdict::Valid
        } else {
            Verdict::Invalid
        }
    }
}

fn is_stdin(path: &Path) -> bool {
    path == Path::new("-")
}

fn display_path(path: &Path) -> Cow<'_, str> {
    if is_stdin(path) {
        Cow::Borrowed("<stdin>")
    } else {
        path.to_string_lossy()
    }
}

fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    if is_stdin(path) {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        Ok(bytes)
    } else {
        fs::read(path)
    }
}

fn parse_non_negative_timeout(s: &str) -> Result<f64, String> {
    let value: f64 = s
        .parse()
        .map_err(|_| format!("'{s}' is not a valid number"))?;
    if value < 0.0 || value.is_nan() || value.is_infinite() {
        return Err("must be a non-negative finite number".to_string());
    }
    Ok(value)
}

/// A schema file to register, under the URI given with it or else under its own `$id`.
#[derive(Clone)]
struct Resource {
    uri: Option<String>,
    path: PathBuf,
}

impl FromStr for Resource {
    type Err = Infallible;

    fn from_str(argument: &str) -> Result<Self, Self::Err> {
        Ok(match argument.split_once('=') {
            Some((uri, path)) => Resource {
                uri: Some(uri.to_string()),
                path: PathBuf::from(path),
            },
            None => Resource {
                uri: None,
                path: PathBuf::from(argument),
            },
        })
    }
}

#[derive(Parser)]
#[command(name = "jsonschema-cli", version, disable_version_flag = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    // Hidden top-level flags for deprecated flat invocation (emits a warning, use `check` instead)
    #[arg(hide = true, value_parser)]
    schema: Option<PathBuf>,
    #[arg(hide = true, short = 'i', long = "instance", num_args = 1..)]
    instances: Option<Vec<PathBuf>>,
    #[arg(hide = true, short = 'd', long = "draft", value_enum)]
    draft: Option<Draft>,
    #[arg(
        hide = true,
        long = "assert-format",
        action = ArgAction::SetTrue,
        overrides_with = "no_assert_format"
    )]
    assert_format: Option<bool>,
    #[arg(
        hide = true,
        long = "no-assert-format",
        action = ArgAction::SetTrue,
        overrides_with = "assert_format"
    )]
    no_assert_format: Option<bool>,
    #[arg(hide = true, long = "output", value_enum, default_value_t = Output::Text)]
    output: Output,
    /// Print version
    #[arg(short = 'V', long = "version", short_alias = 'v', action = ArgAction::Version)]
    version: Option<bool>,
    #[arg(hide = true, long = "errors-only")]
    errors_only: bool,
    #[arg(
        hide = true,
        long = "connect-timeout",
        value_name = "SECONDS",
        value_parser = parse_non_negative_timeout
    )]
    connect_timeout: Option<f64>,
    #[arg(
        hide = true,
        long = "timeout",
        value_name = "SECONDS",
        value_parser = parse_non_negative_timeout
    )]
    timeout: Option<f64>,
    #[arg(hide = true, short = 'k', long = "insecure", action = ArgAction::SetTrue)]
    insecure: bool,
    #[arg(hide = true, long = "cacert", value_name = "FILE")]
    cacert: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Validate JSON instances against a JSON Schema.
    Validate(ValidateArgs),
    /// Bundle a JSON Schema into a Compound Schema Document.
    Bundle(BundleArgs),
    /// Dereference a JSON Schema, inlining all $ref targets.
    Dereference(DereferenceArgs),
    /// Canonicalize a JSON Schema to its simplified canonical form.
    Canonicalize(CanonicalizeArgs),
    /// Compare two versions of a JSON Schema by the values they accept.
    Compare(CompareArgs),
}

#[derive(Args, Clone)]
struct HttpArgs {
    /// Timeout for the connect phase (in seconds).
    #[arg(
        long = "connect-timeout",
        value_name = "SECONDS",
        value_parser = parse_non_negative_timeout,
        help = "Timeout for establishing connections (in seconds)"
    )]
    connect_timeout: Option<f64>,

    /// Total request timeout (in seconds).
    #[arg(
        long = "timeout",
        value_name = "SECONDS",
        value_parser = parse_non_negative_timeout,
        help = "Total timeout for HTTP requests (in seconds)"
    )]
    timeout: Option<f64>,

    /// Skip TLS certificate verification (insecure).
    #[arg(
        short = 'k',
        long = "insecure",
        action = ArgAction::SetTrue,
        help = "Skip TLS certificate verification (dangerous!)"
    )]
    insecure: bool,

    /// Path to a custom CA certificate file (PEM format).
    #[arg(
        long = "cacert",
        value_name = "FILE",
        help = "Path to a custom CA certificate file (PEM format)"
    )]
    cacert: Option<PathBuf>,

    /// Refuse to fetch remote references.
    #[arg(long = "offline", action = ArgAction::SetTrue)]
    offline: bool,
}

/// How references are resolved: HTTP settings, or a refusal to fetch at all.
#[derive(Clone, Copy)]
struct Retrieval<'a> {
    http: Option<&'a jsonschema::HttpOptions>,
    offline: bool,
}

#[derive(Args)]
struct FormatAssertionArgs {
    /// Enable validation of `format` keywords.
    #[arg(
        long = "assert-format",
        action = ArgAction::SetTrue,
        overrides_with = "no_assert_format",
        help = "Turn ON format validation"
    )]
    assert_format: Option<bool>,

    /// Disable validation of `format` keywords.
    #[arg(
        long = "no-assert-format",
        action = ArgAction::SetTrue,
        overrides_with = "assert_format",
        help = "Turn OFF format validation"
    )]
    no_assert_format: Option<bool>,
}

impl FormatAssertionArgs {
    const fn from_flags(assert_format: Option<bool>, no_assert_format: Option<bool>) -> Self {
        Self {
            assert_format,
            no_assert_format,
        }
    }

    const fn validate_formats(&self) -> Option<bool> {
        if matches!(self.assert_format, Some(true)) {
            Some(true)
        } else if matches!(self.no_assert_format, Some(true)) {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Args)]
struct ValidateArgs {
    /// The JSON Schema to validate with (e.g. schema.json). When omitted, each instance's own
    /// `$schema` property names the schema to validate it against.
    #[arg(value_parser)]
    schema: Option<PathBuf>,

    /// A path to a JSON instance (e.g. filename.json) to validate. May be specified multiple times or with multiple values after a single flag (e.g. `-i a.json b.json`).
    #[arg(short = 'i', long = "instance", value_name = "FILE", num_args = 1..)]
    instances: Option<Vec<PathBuf>>,

    /// Which JSON Schema draft to enforce.
    #[arg(
        short = 'd',
        long = "draft",
        value_enum,
        help = "Enforce a specific JSON Schema draft"
    )]
    draft: Option<Draft>,

    #[command(flatten)]
    format: FormatAssertionArgs,

    /// Declare support for a vocabulary this tool does not implement (may be repeated).
    #[arg(
        long = "vocabulary",
        value_name = "URI",
        help = "Declare support for a vocabulary required by the meta-schema (may be repeated)"
    )]
    vocabularies: Vec<String>,

    /// Output style.
    #[arg(long = "output", value_enum, default_value_t = Output::Text)]
    output: Output,

    /// Only output validation failures, suppress successful validations.
    #[arg(long = "errors-only", help = "Only show validation errors")]
    errors_only: bool,

    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args)]
struct BundleArgs {
    /// Path to the root JSON Schema file to bundle.
    #[arg(value_parser)]
    schema: PathBuf,

    /// Register an external schema resource (may be repeated).
    #[arg(long = "resource", value_name = "[URI=]FILE")]
    resources: Vec<Resource>,

    /// Write bundled output to FILE instead of stdout.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    output: Option<PathBuf>,

    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args)]
struct DereferenceArgs {
    /// Path to the root JSON Schema file to dereference.
    #[arg(value_parser)]
    schema: PathBuf,

    /// Register an external schema resource (may be repeated).
    #[arg(long = "resource", value_name = "[URI=]FILE")]
    resources: Vec<Resource>,

    /// Write dereferenced output to FILE instead of stdout.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    output: Option<PathBuf>,

    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args)]
struct CanonicalizeArgs {
    /// Path to the JSON Schema file to canonicalize.
    #[arg(value_parser)]
    schema: PathBuf,

    /// Canonicalize only the subschema at this JSON Pointer, e.g. `/$defs/Pet`. A leading `#` is
    /// accepted, so a `$ref` can be pasted as-is.
    #[arg(long = "at", value_name = "POINTER", allow_hyphen_values = true)]
    at: Option<String>,

    /// Which JSON Schema draft to enforce (else auto-detected from $schema).
    #[arg(short = 'd', long = "draft", value_enum)]
    draft: Option<Draft>,

    #[command(flatten)]
    format: FormatAssertionArgs,

    /// Treat a `format` without a built-in check as asserting nothing.
    #[arg(long = "ignore-unknown-formats", action = ArgAction::SetTrue)]
    ignore_unknown_formats: bool,

    /// Write canonical output to FILE instead of stdout.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    output: Option<PathBuf>,

    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Args)]
struct CompareArgs {
    /// Path to the old version of the JSON Schema.
    #[arg(value_parser)]
    old: PathBuf,

    /// Path to the new version of the JSON Schema.
    #[arg(value_parser)]
    new: PathBuf,

    /// Which change makes the run fail.
    #[arg(long = "fail-on", value_enum, default_value_t = FailOn::Narrowing)]
    fail_on: FailOn,

    /// Exit with `0` when a change named by `--fail-on` could not be decided.
    #[arg(long = "allow-undecided", action = ArgAction::SetTrue)]
    allow_undecided: bool,

    /// Which JSON Schema draft to enforce on both schemas (else auto-detected from $schema).
    #[arg(short = 'd', long = "draft", value_enum)]
    draft: Option<Draft>,

    #[command(flatten)]
    format: FormatAssertionArgs,

    /// Treat a `format` without a built-in check as asserting nothing.
    #[arg(long = "ignore-unknown-formats", action = ArgAction::SetTrue)]
    ignore_unknown_formats: bool,

    /// Register an external schema resource (may be repeated).
    #[arg(long = "resource", value_name = "[URI=]FILE")]
    resources: Vec<Resource>,

    /// Report format.
    #[arg(long = "output", value_enum, default_value_t = CompareOutput::Text)]
    output: CompareOutput,

    #[command(flatten)]
    http: HttpArgs,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq)]
enum FailOn {
    /// The new schema rejects a value the old one accepts.
    Narrowing,
    /// The new schema accepts a value the old one rejects.
    Widening,
    /// Either of the two.
    Any,
    /// No change.
    None,
}

impl FailOn {
    fn names(self, change: Change) -> bool {
        match self {
            FailOn::Narrowing => change == Change::Narrowing,
            FailOn::Widening => change == Change::Widening,
            FailOn::Any => true,
            FailOn::None => false,
        }
    }
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq)]
enum CompareOutput {
    Text,
    Json,
    Github,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    Text,
    Flag,
    List,
    Hierarchical,
}

impl Output {
    fn as_str(self) -> &'static str {
        match self {
            Output::Text => "text",
            Output::Flag => "flag",
            Output::List => "list",
            Output::Hierarchical => "hierarchical",
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum Draft {
    #[clap(name = "4")]
    Draft4,
    #[clap(name = "6")]
    Draft6,
    #[clap(name = "7")]
    Draft7,
    #[clap(name = "2019")]
    Draft201909,
    #[clap(name = "2020")]
    Draft202012,
}

impl From<Draft> for jsonschema::Draft {
    fn from(d: Draft) -> jsonschema::Draft {
        match d {
            Draft::Draft4 => jsonschema::Draft::Draft4,
            Draft::Draft6 => jsonschema::Draft::Draft6,
            Draft::Draft7 => jsonschema::Draft::Draft7,
            Draft::Draft201909 => jsonschema::Draft::Draft201909,
            Draft::Draft202012 => jsonschema::Draft::Draft202012,
        }
    }
}

impl HttpArgs {
    fn into_http_options(self) -> Option<jsonschema::HttpOptions> {
        if self.connect_timeout.is_none()
            && self.timeout.is_none()
            && !self.insecure
            && self.cacert.is_none()
        {
            return None;
        }

        let mut retrieval = jsonschema::HttpOptions::new();

        if let Some(connect_timeout) = self.connect_timeout {
            retrieval = retrieval.connect_timeout(Duration::from_secs_f64(connect_timeout));
        }
        if let Some(timeout) = self.timeout {
            retrieval = retrieval.timeout(Duration::from_secs_f64(timeout));
        }
        if self.insecure {
            retrieval = retrieval.danger_accept_invalid_certs(true);
        }
        if let Some(cacert) = self.cacert.as_ref() {
            retrieval = retrieval.add_root_certificate(cacert);
        }

        Some(retrieval)
    }
}

#[derive(Debug)]
enum ReadJsonError {
    Io {
        file: PathBuf,
        err: std::io::Error,
    },
    Json {
        file: PathBuf,
        err: serde_json::Error,
    },
}

impl std::fmt::Display for ReadJsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io { file, err } => {
                f.write_fmt(format_args!("failed to read {}: {err}", display_path(file)))
            }
            Self::Json { file, err } => f.write_fmt(format_args!(
                "failed to parse JSON from {}: {err}",
                display_path(file)
            )),
        }
    }
}

impl std::error::Error for ReadJsonError {}

fn read_json(path: &Path) -> Result<Value, ReadJsonError> {
    let bytes = read_bytes(path).map_err(|err| ReadJsonError::Io {
        file: path.into(),
        err,
    })?;
    serde_json::from_slice(&bytes).map_err(|err| ReadJsonError::Json {
        file: path.into(),
        err,
    })
}

#[derive(Debug)]
enum ReadJsonOrYamlError {
    Io {
        file: PathBuf,
        err: io::Error,
    },
    Json {
        file: PathBuf,
        err: serde_json::Error,
    },
    Yaml {
        file: PathBuf,
        err: Box<serde_saphyr::Error>,
    },
}

impl std::fmt::Display for ReadJsonOrYamlError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io { file, err } => {
                f.write_fmt(format_args!("failed to read {}: {err}", display_path(file)))
            }
            Self::Json { file, err } => f.write_fmt(format_args!(
                "failed to read JSON from {}: {}",
                display_path(file),
                err
            )),
            Self::Yaml { file, err } => f.write_fmt(format_args!(
                "failed to read YAML from {}: {}",
                display_path(file),
                err
            )),
        }
    }
}

impl std::error::Error for ReadJsonOrYamlError {}

fn read_json_or_yaml(path: &Path) -> Result<Value, ReadJsonOrYamlError> {
    let bytes = read_bytes(path).map_err(|err| ReadJsonOrYamlError::Io {
        file: path.into(),
        err,
    })?;
    if let Some(ext) = path.extension() {
        if ext == "yaml" || ext == "yml" {
            return serde_saphyr::from_slice(&bytes).map_err(|err| ReadJsonOrYamlError::Yaml {
                file: path.into(),
                err: Box::new(err),
            });
        }
    }
    serde_json::from_slice(&bytes).map_err(|err| ReadJsonOrYamlError::Json {
        file: path.into(),
        err,
    })
}

fn path_to_uri(path: &std::path::Path) -> String {
    const SEGMENT: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'<')
        .add(b'>')
        .add(b'`')
        .add(b'#')
        .add(b'?')
        .add(b'{')
        .add(b'}')
        .add(b'/')
        .add(b'%');

    let path = path.canonicalize().expect("Failed to canonicalize path");

    let mut result = "file://".to_owned();

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::ffi::OsStrExt;

        const CUSTOM_SEGMENT: &AsciiSet = &SEGMENT.add(b'\\');
        for component in path.components().skip(1) {
            result.push('/');
            result.extend(percent_encode(
                component.as_os_str().as_bytes(),
                CUSTOM_SEGMENT,
            ));
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();

        match components.next() {
            Some(Component::Prefix(ref p)) => match p.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    result.push('/');
                    result.push(letter as char);
                    result.push(':');
                }
                _ => panic!("Unexpected path"),
            },
            _ => panic!("Unexpected path"),
        }

        for component in components {
            if component == Component::RootDir {
                continue;
            }

            let component = component.as_os_str().to_str().expect("Unexpected path");

            result.push('/');
            result.extend(percent_encode(component.as_bytes(), SEGMENT));
        }
    }
    result
}

fn options_for_base_uri<'a>(
    base_uri: referencing::Uri<String>,
    retrieval: Retrieval<'_>,
) -> Result<jsonschema::ValidationOptions<'a>, Box<dyn std::error::Error>> {
    let mut options = jsonschema::options().with_base_uri(base_uri);
    if retrieval.offline {
        // HTTP settings cannot take effect once retrieval is refused.
        return Ok(options.offline());
    }
    if let Some(http_opts) = retrieval.http {
        options = options.with_http_options(http_opts)?;
    }
    Ok(options)
}

fn file_uri(path: &Path) -> Result<referencing::Uri<String>, Box<dyn std::error::Error>> {
    // Pipes such as `/dev/stdin` or `<(...)` can be read but have no canonical path.
    if is_stdin(path) || path.canonicalize().is_err() {
        // Relative references in them resolve against the working directory.
        let directory = path_to_uri(&std::env::current_dir()?);
        return Ok(referencing::uri::from_str(&format!("{directory}/"))?);
    }
    Ok(referencing::uri::from_str(&path_to_uri(path))?)
}

fn options_for_schema<'a>(
    schema_path: &Path,
    retrieval: Retrieval<'_>,
) -> Result<jsonschema::ValidationOptions<'a>, Box<dyn std::error::Error>> {
    options_for_base_uri(file_uri(schema_path)?, retrieval)
}

// Read `--resource` files into a prepared Registry, seeded with an HTTP retriever
// when HTTP options are set. Shared by bundle and dereference.
fn build_resource_registry(
    resources: &[Resource],
    retrieval: Retrieval<'_>,
) -> Result<jsonschema::Registry<'static>, Box<dyn std::error::Error>> {
    let mut builder = match (retrieval.offline, retrieval.http) {
        (false, Some(http_opts)) => {
            jsonschema::Registry::new().retriever(jsonschema::HttpRetriever::new(http_opts)?)
        }
        _ => jsonschema::Registry::new(),
    };
    for Resource { uri, path } in resources {
        let resource_json = read_json(path)?;
        let own = || {
            ["$id", "id"]
                .into_iter()
                .find_map(|keyword| resource_json.get(keyword).and_then(Value::as_str))
                .map(str::to_string)
        };
        let Some(uri) = uri.clone().or_else(own) else {
            return Err(format!("{} has no `$id`; pass it as URI=FILE", display_path(path)).into());
        };
        builder = builder.add(uri, resource_json)?;
    }
    Ok(builder.prepare()?)
}

// A `$ref` is usually copied with its leading `#`, as a URI fragment whose pointer is
// percent-encoded; an empty pointer is the document root.
fn parse_pointer(at: &str) -> Result<Cow<'_, str>, String> {
    let fragment = at.strip_prefix('#');
    let pointer = fragment.unwrap_or(at);
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(format!(
            "'{at}' is not a JSON Pointer: it must be empty or start with '/'"
        ));
    }
    let Some(fragment) = fragment else {
        return Ok(Cow::Borrowed(at));
    };
    percent_encoding::percent_decode_str(fragment)
        .decode_utf8()
        .map_err(|_| {
            format!("'{at}' is not a JSON Pointer: its percent-encoding is not valid UTF-8")
        })
}

// Which segment is wrong is the whole question when a pointer is typed by hand.
const MAX_SELECTION_HOPS: usize = 32;

fn check_pointer(document: &Value, pointer: &str) -> Result<(), String> {
    if let Some(target) = referencing::pointer(document, pointer) {
        return match target {
            Value::Object(_) | Value::Bool(_) => Ok(()),
            other => Err(format!(
                "'{pointer}' is of type {}, not a schema",
                Node::<SerdeJson>::json_type(&other)
            )),
        };
    }
    // The whole pointer did not resolve, so some segment of it does not either. The deepest prefix
    // that does resolve is the parent to name it against, and every prefix is a slice of the
    // pointer itself, so the walk carries an index rather than rebuilding them.
    let mut resolved = 0;
    let mut broken = pointer;
    for segment in pointer.split('/').skip(1) {
        let end = resolved + '/'.len_utf8() + segment.len();
        if referencing::pointer(document, &pointer[..end]).is_none() {
            broken = segment;
            break;
        }
        resolved = end;
    }
    let parent = if resolved == 0 {
        Cow::Borrowed("the document root")
    } else {
        Cow::Owned(format!("'{}'", &pointer[..resolved]))
    };
    let name = referencing::unescape_segment(broken);
    Err(format!(
        "no schema at '{pointer}': {parent} has no '{name}'"
    ))
}

// Which key carries a root `$id`, and whether it counts at all, is the draft's business.
// Generated definitions land under a draft-dependent keyword, and a document's own choice is kept.
const DEFINITION_CONTAINERS: [(&str, &str); 2] =
    [("$defs", "#/$defs/"), ("definitions", "#/definitions/")];

// Registry-reached targets are keyed by percent-encoded URI; name them after its last segment.
fn rename_definitions(schema: &mut Value) {
    for (keyword, prefix) in DEFINITION_CONTAINERS {
        rename_container(schema, keyword, prefix);
    }
}

fn rename_container(schema: &mut Value, keyword: &str, prefix: &str) {
    let Some(definitions) = schema.get_mut(keyword).and_then(Value::as_object_mut) else {
        return;
    };
    let mut names: HashMap<String, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    for key in definitions.keys() {
        let Some(base) = readable_definition_name(key) else {
            continue;
        };
        let mut name = base.clone();
        let mut suffix = 2;
        while definitions.contains_key(&name) || taken.contains(&name) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        taken.insert(name.clone());
        names.insert(key.clone(), name);
    }
    for (key, name) in &names {
        if let Some(body) = definitions.remove(key) {
            definitions.insert(name.clone(), body);
        }
    }
    // The references still name the old keys, and are rewritten once the map is no longer borrowed.
    rename_references(schema, &names, prefix);
}

fn readable_definition_name(key: &str) -> Option<String> {
    if !key.contains('%') {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(key)
        .decode_utf8()
        .ok()?;
    let last = decoded.rsplit('/').next()?;
    let name: String = last
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect();
    (!name.is_empty()).then_some(name)
}

fn rename_references(value: &mut Value, names: &HashMap<String, String>, prefix: &str) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref") {
                // A pointer escapes the key's own percent signs again, so one decode undoes it.
                if let Some(key) = reference
                    .strip_prefix(prefix)
                    .and_then(|segment| {
                        percent_encoding::percent_decode_str(segment)
                            .decode_utf8()
                            .ok()
                    })
                    .and_then(|key| names.get(key.as_ref()))
                {
                    *reference = format!("{prefix}{key}");
                }
            }
            for (_, child) in map.iter_mut() {
                rename_references(child, names, prefix);
            }
        }
        Value::Array(items) => {
            for item in items {
                rename_references(item, names, prefix);
            }
        }
        _ => {}
    }
}

fn output_schema_validation(
    schema_path: &Path,
    schema_json: &Value,
    schema_options: SchemaOptions<'_>,
    output: Output,
    errors_only: bool,
    retrieval: Retrieval<'_>,
) -> Result<Verdict, Box<dyn std::error::Error>> {
    // First validate against meta-schema
    let options = schema_options.apply(options_for_schema(schema_path, retrieval)?);
    let meta_validator = options.meta_validator_for(schema_json)?;
    let evaluation = meta_validator.evaluate(schema_json);
    let flag_output = evaluation.flag();

    // If meta-schema validation passed, also try to build the validator
    // to check that all referenced schemas are valid
    if flag_output.valid {
        // Just try to build - if it fails, the error propagates naturally
        options.build(schema_json)?;
    }

    // Skip valid schemas if errors_only is enabled
    if !(errors_only && flag_output.valid) {
        let schema_display = display_path(schema_path);
        let output_format = output.as_str();

        let payload = match output {
            Output::Text => unreachable!("text mode should not call this function"),
            Output::Flag => serde_json::to_value(flag_output)?,
            Output::List => serde_json::to_value(evaluation.list())?,
            Output::Hierarchical => serde_json::to_value(evaluation.hierarchical())?,
        };

        let record = json!({
            "output": output_format,
            "schema": &schema_display,
            "payload": payload,
        });
        out!("{}", serde_json::to_string(&record)?);
    }

    Ok(flag_output.valid.into())
}

fn validate_schema_meta(
    schema_path: &Path,
    schema_options: SchemaOptions<'_>,
    output: Output,
    errors_only: bool,
    retrieval: Retrieval<'_>,
) -> Result<Verdict, Box<dyn std::error::Error>> {
    let schema_json = read_json(schema_path)?;

    if matches!(output, Output::Text) {
        // Text output mode
        // First validate the schema structure against its meta-schema
        let options = schema_options.apply(options_for_schema(schema_path, retrieval)?);
        let meta_result = options
            .meta_validator_for(&schema_json)
            .and_then(|validator| validator.validate(&schema_json));
        if let Err(error) = meta_result {
            out!("Schema is invalid. Error: {error}");
            return Ok(Verdict::Invalid);
        }

        // Then try to build a validator to check that all referenced schemas are also valid
        match options.build(&schema_json) {
            Ok(_) => {
                if !errors_only {
                    out!("Schema is valid");
                }
                Ok(Verdict::Valid)
            }
            Err(error) => {
                out!("Schema is invalid. Error: {error}");
                Ok(Verdict::Invalid)
            }
        }
    } else {
        // Structured output modes using evaluate API
        output_schema_validation(
            schema_path,
            &schema_json,
            schema_options,
            output,
            errors_only,
            retrieval,
        )
    }
}

// Text mode accepts YAML instances, the structured modes do not.
fn read_instance(path: &Path, output: Output) -> Result<Value, Box<dyn std::error::Error>> {
    if matches!(output, Output::Text) {
        Ok(read_json_or_yaml(path)?)
    } else {
        Ok(read_json(path)?)
    }
}

fn report_instance(
    validator: &jsonschema::Validator,
    instance: &Path,
    instance_json: &Value,
    schema_display: &str,
    output: Output,
    errors_only: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    let filename = display_path(instance);

    if matches!(output, Output::Text) {
        let mut errors = validator.iter_errors(instance_json);
        if let Some(first) = errors.next() {
            out!("{filename} - INVALID. Errors:");
            out!("1. {first}");
            for (i, error) in errors.enumerate() {
                out!("{}. {error}", i + 2);
            }
            return Ok(false);
        }
        if !errors_only {
            out!("{filename} - VALID");
        }
        return Ok(true);
    }

    let evaluation = validator.evaluate(instance_json);
    let flag_output = evaluation.flag();
    let valid = flag_output.valid;

    if errors_only && valid {
        return Ok(valid);
    }

    let payload = match output {
        Output::Text => unreachable!("handled above"),
        Output::Flag => serde_json::to_value(flag_output)?,
        Output::List => serde_json::to_value(evaluation.list())?,
        Output::Hierarchical => serde_json::to_value(evaluation.hierarchical())?,
    };

    let record = json!({
        "output": output.as_str(),
        "schema": schema_display,
        "instance": filename,
        "payload": payload,
    });
    out!("{}", serde_json::to_string(&record)?);

    Ok(valid)
}

/// Emitted as a record in the structured modes so the ndjson stream stays parseable.
fn report_instance_error(
    instance: &Path,
    message: &str,
    output: Output,
) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(output, Output::Text) {
        eprintln!("{} - ERROR: {message}", display_path(instance));
    } else {
        let record = json!({
            "output": output.as_str(),
            "instance": display_path(instance),
            "error": message,
        });
        out!("{}", serde_json::to_string(&record)?);
    }
    Ok(())
}

/// Not JSON Schema's `$schema`: here the instance is data and `$schema` names the schema to
/// validate it against. Relative values resolve against the instance file, not the working directory.
fn resolve_instance_schema_uri(
    instance: &Path,
    instance_json: &Value,
) -> Result<referencing::Uri<String>, String> {
    let raw = instance_json
        .get("$schema")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!(
                "no `$schema` property; pass a schema explicitly:\n  jsonschema-cli validate SCHEMA -i {}",
                display_path(instance)
            )
        })?;
    let base = file_uri(instance).map_err(|error| error.to_string())?;
    referencing::uri::resolve_against(&base.borrow(), raw)
        .map_err(|error| format!("invalid `$schema` value `{raw}`: {error}"))
}

/// The `validate` flags every validator build honors.
#[derive(Clone, Copy)]
struct SchemaOptions<'a> {
    draft: Option<Draft>,
    assert_format: Option<bool>,
    vocabularies: &'a [String],
}

impl SchemaOptions<'_> {
    fn apply(
        self,
        mut options: jsonschema::ValidationOptions<'_>,
    ) -> jsonschema::ValidationOptions<'_> {
        if let Some(draft) = self.draft {
            options = options.with_draft(draft.into());
        }
        if let Some(assert_format) = self.assert_format {
            options = options.should_validate_formats(assert_format);
        }
        for vocabulary in self.vocabularies {
            options = options.with_vocabulary(vocabulary.clone());
        }
        options
    }
}

fn build_validator_for_uri(
    schema_uri: &referencing::Uri<String>,
    instance: &Path,
    schema_options: SchemaOptions<'_>,
    retrieval: Retrieval<'_>,
) -> Result<jsonschema::Validator, Box<dyn std::error::Error>> {
    let has_fragment = schema_uri
        .fragment()
        .is_some_and(|fragment| !fragment.as_str().is_empty());
    // The instance is itself a schema; resolve offline instead of fetching json-schema.org.
    let is_meta_schema = referencing::SPECIFICATIONS.contains_resource(schema_uri.as_str());

    if has_fragment || is_meta_schema {
        // Building the pointed-at subschema alone would drop `$id` scope and sibling `$defs`, so
        // reference it from a synthetic root. Costs a `/$ref` prefix on `evaluationPath`.
        let mut options =
            schema_options.apply(options_for_base_uri(file_uri(instance)?, retrieval)?);
        if is_meta_schema {
            options = options.with_registry(&referencing::SPECIFICATIONS);
        }
        return Ok(options.build(&json!({ "$ref": schema_uri.as_str() }))?);
    }

    // Build the retrieved schema as the root so `evaluationPath` matches an explicit
    // `validate SCHEMA -i ...` run. `HttpRetriever` covers http, https and file alike.
    if retrieval.offline {
        return Err(format!(
            "`--offline` refuses to fetch the schema `{}` this instance describes itself with",
            schema_uri.as_str()
        )
        .into());
    }
    let default_http_options;
    let http_options = if let Some(options) = retrieval.http {
        options
    } else {
        default_http_options = jsonschema::HttpOptions::new();
        &default_http_options
    };
    let retriever = jsonschema::HttpRetriever::new(http_options)?;
    let schema_json = retriever
        .retrieve(schema_uri)
        .map_err(|error| format!("failed to retrieve `{}`: {error}", schema_uri.as_str()))?;
    let options = options_for_base_uri(schema_uri.clone(), retrieval)?;
    Ok(schema_options.apply(options).build(&schema_json)?)
}

fn validate_self_describing_instances(
    instances: &[PathBuf],
    schema_options: SchemaOptions<'_>,
    output: Output,
    errors_only: bool,
    retrieval: Retrieval<'_>,
) -> Result<Verdict, Box<dyn std::error::Error>> {
    let mut verdict = Verdict::Valid;
    let mut validators: HashMap<String, jsonschema::Validator> = HashMap::new();

    for instance in instances {
        let instance_json = match read_instance(instance, output) {
            Ok(instance_json) => instance_json,
            Err(error) => {
                report_instance_error(instance, &error.to_string(), output)?;
                verdict = Verdict::Error;
                continue;
            }
        };

        let schema_uri = match resolve_instance_schema_uri(instance, &instance_json) {
            Ok(uri) => uri,
            Err(message) => {
                report_instance_error(instance, &message, output)?;
                verdict = Verdict::Error;
                continue;
            }
        };

        let key = schema_uri.as_str().to_string();
        if !validators.contains_key(&key) {
            match build_validator_for_uri(&schema_uri, instance, schema_options, retrieval) {
                Ok(validator) => {
                    validators.insert(key.clone(), validator);
                }
                Err(error) => {
                    report_instance_error(instance, &error.to_string(), output)?;
                    verdict = Verdict::Error;
                    continue;
                }
            }
        }

        let valid = report_instance(
            &validators[&key],
            instance,
            &instance_json,
            &key,
            output,
            errors_only,
        )?;
        verdict = verdict.max(valid.into());
    }

    Ok(verdict)
}

fn validate_instances(
    instances: &[PathBuf],
    schema_path: &Path,
    schema_options: SchemaOptions<'_>,
    output: Output,
    errors_only: bool,
    retrieval: Retrieval<'_>,
) -> Result<Verdict, Box<dyn std::error::Error>> {
    let schema_json = read_json(schema_path)?;
    let options = schema_options.apply(options_for_schema(schema_path, retrieval)?);
    match options.build(&schema_json) {
        Ok(validator) => {
            let schema_display = display_path(schema_path);
            let mut verdict = Verdict::Valid;
            for instance in instances {
                let instance_json = match read_instance(instance, output) {
                    Ok(instance_json) => instance_json,
                    Err(error) => {
                        // The remaining instances still get their verdicts.
                        eprintln!("error: {error}");
                        verdict = Verdict::Error;
                        continue;
                    }
                };
                let valid = report_instance(
                    &validator,
                    instance,
                    &instance_json,
                    &schema_display,
                    output,
                    errors_only,
                )?;
                verdict = verdict.max(valid.into());
            }
            Ok(verdict)
        }
        Err(error) => {
            // The instances never reached a verdict, so the schema is a diagnostic here.
            if matches!(output, Output::Text) {
                eprintln!("error: schema is invalid: {error}");
            } else {
                // Schema compilation failed - validate the schema itself to get structured output
                output_schema_validation(
                    schema_path,
                    &schema_json,
                    schema_options,
                    output,
                    errors_only,
                    retrieval,
                )?;
            }
            Ok(Verdict::Error)
        }
    }
}

fn validation_result_to_exit(result: Result<Verdict, Box<dyn std::error::Error>>) -> ExitCode {
    match result {
        Ok(verdict) => verdict.into(),
        Err(error) => fail_with_error(error),
    }
}

fn fail_with_error(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("error: {error}");
    Verdict::Error.into()
}

fn fail_with_usage(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(EXIT_USAGE)
}

/// Print `json` to stdout, or replace `path` with it so a failed write leaves the old file intact.
fn emit(path: Option<&Path>, json: &str) -> Result<(), String> {
    // A rename over `/dev/stdout` would replace the file that a shell redirects the output to.
    let Some(path) = path.filter(|path| *path != Path::new("/dev/stdout")) else {
        out!("{json}");
        return Ok(());
    };
    // A rename replaces what it lands on: aim it past symbolic links, and write straight into
    // a device, a pipe or a broken link.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if fs::metadata(path).map_or(path.is_symlink(), |metadata| !metadata.is_file()) {
        return fs::write(path, json).map_err(|error| format!("{}: {error}", path.display()));
    }
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let write = || -> std::io::Result<()> {
        let mut builder = tempfile::Builder::new();
        // The default is 0600; `fs::write` gives 0666 minus the umask
        #[cfg(unix)]
        builder.permissions(fs::Permissions::from_mode(0o666));
        let mut file = builder.tempfile_in(dir)?;
        if let Ok(metadata) = fs::metadata(&target) {
            file.as_file().set_permissions(metadata.permissions())?;
        }
        file.write_all(json.as_bytes())?;
        file.persist(&target)?;
        Ok(())
    };
    write().map_err(|error| format!("{}: {error}", path.display()))
}

fn run_validate(args: ValidateArgs) -> ExitCode {
    let ValidateArgs {
        schema,
        instances,
        draft,
        format,
        vocabularies,
        output,
        errors_only,
        http,
    } = args;

    let offline = http.offline;
    let http_options = http.into_http_options();
    let retrieval = Retrieval {
        http: http_options.as_ref(),
        offline,
    };
    let schema_options = SchemaOptions {
        draft,
        assert_format: format.validate_formats(),
        vocabularies: &vocabularies,
    };

    match (schema, instances) {
        (Some(schema), Some(instances)) => validation_result_to_exit(validate_instances(
            &instances,
            &schema,
            schema_options,
            output,
            errors_only,
            retrieval,
        )),
        (Some(schema), None) => validation_result_to_exit(validate_schema_meta(
            &schema,
            schema_options,
            output,
            errors_only,
            retrieval,
        )),
        (None, Some(instances)) => {
            validation_result_to_exit(validate_self_describing_instances(
                &instances,
                schema_options,
                output,
                errors_only,
                retrieval,
            ))
        }
        (None, None) => fail_with_usage(
            "either a SCHEMA argument or `--instance` is required. See `jsonschema-cli validate --help`.",
        ),
    }
}

fn run_bundle(args: BundleArgs) -> ExitCode {
    let BundleArgs {
        schema,
        resources,
        output,
        http,
    } = args;

    let schema_json = match read_json(&schema) {
        Ok(value) => value,
        Err(error) => return fail_with_error(error),
    };
    let offline = http.offline;
    let http_options = http.into_http_options();
    let retrieval = Retrieval {
        http: http_options.as_ref(),
        offline,
    };
    let mut opts = match options_for_schema(&schema, retrieval) {
        Ok(value) => value,
        Err(error) => return fail_with_error(error),
    };

    let registry = match build_resource_registry(&resources, retrieval) {
        Ok(registry) => registry,
        Err(error) => return fail_with_error(error),
    };
    opts = opts.with_registry(&registry);

    match opts.bundle(&schema_json) {
        Ok(bundled) => {
            let json = match serde_json::to_string_pretty(&bundled) {
                Ok(s) => s,
                Err(error) => return fail_with_error(error),
            };
            if let Err(error) = emit(output.as_deref(), &json) {
                return fail_with_error(error);
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail_with_error(error),
    }
}

fn run_dereference(args: DereferenceArgs) -> ExitCode {
    let DereferenceArgs {
        schema,
        resources,
        output,
        http,
    } = args;

    let schema_json = match read_json(&schema) {
        Ok(value) => value,
        Err(error) => return fail_with_error(error),
    };
    let offline = http.offline;
    let http_options = http.into_http_options();
    let retrieval = Retrieval {
        http: http_options.as_ref(),
        offline,
    };
    let mut opts = match options_for_schema(&schema, retrieval) {
        Ok(value) => value,
        Err(error) => return fail_with_error(error),
    };

    let registry = match build_resource_registry(&resources, retrieval) {
        Ok(registry) => registry,
        Err(error) => return fail_with_error(error),
    };
    opts = opts.with_registry(&registry);

    match opts.dereference(&schema_json) {
        Ok(dereferenced) => {
            let json = match serde_json::to_string_pretty(&dereferenced) {
                Ok(s) => s,
                Err(error) => return fail_with_error(error),
            };
            if let Err(error) = emit(output.as_deref(), &json) {
                return fail_with_error(error);
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail_with_error(error),
    }
}

fn run_canonicalize(args: CanonicalizeArgs) -> ExitCode {
    let CanonicalizeArgs {
        schema,
        at,
        draft,
        format,
        ignore_unknown_formats,
        output,
        http,
    } = args;

    let schema_json = match read_json_or_yaml(&schema) {
        Ok(value) => value,
        Err(error) => return fail_with_error(error),
    };

    // An empty pointer is the document root: the no-flag behaviour.
    let pointer = match at.as_deref().map(parse_pointer).transpose() {
        Ok(pointer) => pointer.filter(|pointer| !pointer.is_empty()),
        Err(error) => return fail_with_error(error),
    };
    if let Some(pointer) = &pointer {
        if let Err(error) = check_pointer(&schema_json, pointer) {
            return fail_with_error(error);
        }
    }

    let mut options =
        jsonschema::canonical::options().should_ignore_unknown_formats(ignore_unknown_formats);
    if http.offline {
        options = options.offline();
    } else {
        let http_options = http.into_http_options().unwrap_or_default();
        options = match jsonschema::HttpRetriever::new(&http_options) {
            Ok(retriever) => options.with_retriever(retriever),
            Err(error) => return fail_with_error(error),
        };
    }
    if let Some(draft) = draft {
        options = options.with_draft(draft.into());
    }
    if let Some(validate_formats) = format.validate_formats() {
        options = options.should_validate_formats(validate_formats);
    }

    let prepared = match options.prepare(&schema_json) {
        Ok(prepared) => prepared,
        Err(error) => return fail_with_error(error),
    };
    let canonical = match &pointer {
        Some(pointer) => prepared.canonicalize_at(pointer),
        None => prepared.canonicalize(),
    };
    let canonical = match canonical {
        Ok(canonical) => canonical,
        Err(error) => return fail_with_error(error),
    };

    // A selection that is itself a `$ref` reads better resolved.
    let mut selected = canonical;
    for _ in 0..MAX_SELECTION_HOPS {
        let jsonschema::canonical::CanonicalView::Reference(uri) = selected.view() else {
            break;
        };
        let Some(body) = selected.definition(&uri) else {
            break;
        };
        selected = body;
    }

    let mut emitted = selected.to_json_schema();
    rename_definitions(&mut emitted);
    let rendered = serde_json::to_string_pretty(&emitted);
    let json = match rendered {
        Ok(json) => json,
        Err(error) => return fail_with_error(error),
    };
    if let Err(error) = emit(output.as_deref(), &json) {
        return fail_with_error(error);
    }
    ExitCode::SUCCESS
}

/// How the values a schema accepts differ between its old and new version.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    /// The new schema rejects a value the old one accepts.
    Narrowing,
    /// The new schema accepts a value the old one rejects.
    Widening,
}

/// One version of the schema under the name its report line uses.
struct NamedSchema<'a> {
    name: &'a str,
    schema: &'a CanonicalSchema,
}

impl NamedSchema<'_> {
    /// Why this version cannot be compared, where it is one the comparison does not support.
    fn unsupported_reason(&self) -> Option<String> {
        let CanonicalView::Raw(raw) = self.schema.view() else {
            return None;
        };
        let why = match raw.reason {
            RawReason::UnknownDialect => "its `$schema` names an unknown dialect",
            RawReason::Unmodeled => "it uses keywords that are not supported",
            RawReason::OutgrewIntersections | RawReason::OutgrewCases => {
                "it combines too many alternatives"
            }
            RawReason::InexactIntersection => {
                "it combines keywords that cannot be compared exactly"
            }
        };
        Some(match raw.pointer {
            Some(pointer) => format!("{} cannot be compared: {why}, at #{pointer}", self.name),
            None => format!("{} cannot be compared: {why}", self.name),
        })
    }
}

/// Why a [`Change`] is neither shown nor ruled out.
enum Unresolved {
    /// The comparison ran and did not reach a result.
    Comparison(UnknownContainmentReason),
    /// The two versions could not be compared at all, for the reason given.
    Incomparable(String),
}

impl Unresolved {
    fn describe(&self, change: Change, old: &str, new: &str) -> String {
        let reason = match self {
            Self::Incomparable(reason) => return reason.clone(),
            Self::Comparison(reason) => *reason,
        };
        // The values the change is about: the ones one version accepts and the other rejects.
        let (accepting, rejecting) = match change {
            Change::Narrowing => (old, new),
            Change::Widening => (new, old),
        };
        match reason {
            UnknownContainmentReason::CounterexampleNotFound => format!(
                "found no value {accepting} accepts and {rejecting} rejects, but could not prove there is none"
            ),
            UnknownContainmentReason::DifferenceTooLarge => format!(
                "the schemas are too large to work out which values {accepting} accepts and {rejecting} rejects"
            ),
            UnknownContainmentReason::DifferenceNotExpressible => format!(
                "the values {accepting} accepts and {rejecting} rejects cannot be written as a JSON Schema"
            ),
            UnknownContainmentReason::TooManyCombinations => {
                "the schemas combine too many alternatives to compare".to_string()
            }
            UnknownContainmentReason::TooManyRecursiveReferences => {
                "the schemas refer to themselves in too many ways to compare".to_string()
            }
            UnknownContainmentReason::InexactKeywordCombination => {
                "the schemas combine keywords that cannot be compared exactly".to_string()
            }
        }
    }
}

/// Whether a [`Change`] happened.
enum Outcome {
    /// It happened; the values it concerns, where they can be written as a schema.
    Happened {
        difference: Option<Value>,
    },
    Absent,
    Undecided(Unresolved),
}

/// Whether one [`Change`] happened between two versions of a schema.
struct ChangeCheck {
    change: Change,
    outcome: Outcome,
}

impl ChangeCheck {
    fn run(change: Change, old: &NamedSchema<'_>, new: &NamedSchema<'_>) -> Self {
        let (covering, other) = match change {
            Change::Narrowing => (new.schema, old.schema),
            Change::Widening => (old.schema, new.schema),
        };
        // Versions the comparison cannot read are as undecided as a comparison that ran out.
        let outcome = match covering.covers(other) {
            Ok(Containment::Yes) => Outcome::Absent,
            Ok(Containment::No) => Outcome::Happened {
                difference: other.subtract(covering).ok().map(|difference| {
                    let mut emitted = difference.to_json_schema();
                    rename_definitions(&mut emitted);
                    emitted
                }),
            },
            Ok(Containment::Unknown(reason)) => Outcome::Undecided(Unresolved::Comparison(reason)),
            Err(error) => Outcome::Undecided(Unresolved::Incomparable(
                old.unsupported_reason()
                    .or_else(|| new.unsupported_reason())
                    .unwrap_or_else(|| error.to_string()),
            )),
        };
        Self { change, outcome }
    }

    fn happened(&self) -> bool {
        matches!(self.outcome, Outcome::Happened { .. })
    }

    fn difference(&self) -> Option<&Value> {
        match &self.outcome {
            Outcome::Happened { difference } => difference.as_ref(),
            Outcome::Absent | Outcome::Undecided(_) => None,
        }
    }

    /// Why the change could not be decided.
    fn reason(&self, old: &str, new: &str) -> Option<String> {
        match &self.outcome {
            Outcome::Undecided(unresolved) => Some(unresolved.describe(self.change, old, new)),
            Outcome::Happened { .. } | Outcome::Absent => None,
        }
    }

    fn summary(&self, old: &str, new: &str) -> String {
        match (self.change, &self.outcome) {
            (Change::Narrowing, Outcome::Happened { .. }) => {
                format!("narrowed: {new} rejects values {old} accepts")
            }
            (Change::Narrowing, Outcome::Absent) => {
                format!("not narrowed: {new} accepts every value {old} accepts")
            }
            (Change::Narrowing, Outcome::Undecided(_)) => {
                format!("undecided: {new} may reject values {old} accepts")
            }
            (Change::Widening, Outcome::Happened { .. }) => {
                format!("widened: {new} accepts values {old} rejects")
            }
            (Change::Widening, Outcome::Absent) => {
                format!("not widened: {new} accepts no value {old} rejects")
            }
            (Change::Widening, Outcome::Undecided(_)) => {
                format!("undecided: {new} may accept values {old} rejects")
            }
        }
    }

    fn label(&self) -> &'static str {
        match self.outcome {
            Outcome::Absent => "no",
            Outcome::Happened { .. } => "yes",
            Outcome::Undecided(_) => "undecided",
        }
    }
}

/// Which version of the schema a pointer leads into.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Version {
    Old,
    New,
}

/// A subschema of one version, as a JSON Pointer into its document.
#[derive(Clone)]
struct Location {
    version: Version,
    pointer: String,
    /// The subschema's `title`, naming a part its pointer does not, like one alternative of a choice.
    title: Option<String>,
}

impl Location {
    fn new(version: Version, pointer: String, old: &Value, new: &Value) -> Self {
        let document = match version {
            Version::Old => old,
            Version::New => new,
        };
        let title = document
            .pointer(&pointer)
            .and_then(|subschema| subschema.get("title"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Self {
            version,
            pointer,
            title,
        }
    }

    fn display(&self, old: &str, new: &str) -> String {
        let document = match self.version {
            Version::Old => old,
            Version::New => new,
        };
        match &self.title {
            Some(title) => format!("{document}#{} ({title})", self.pointer),
            None => format!("{document}#{}", self.pointer),
        }
    }

    fn as_json(&self) -> Value {
        json!({
            "document": match self.version {
                Version::Old => "old",
                Version::New => "new",
            },
            "pointer": self.pointer,
            "title": self.title,
        })
    }
}

/// The keywords holding a document's definitions.
const DEFINITION_KEYWORDS: [&str; 2] = ["$defs", "definitions"];

/// The keywords holding the alternatives of a choice.
const CHOICE_KEYWORDS: [&str; 2] = ["oneOf", "anyOf"];

/// More parts than this differ between two versions that share little: they are not compared one
/// by one.
const MAX_EDITS: usize = 64;

/// One part of a schema that differs between its versions and can be taken from the new one alone:
/// the root's own keywords, one definition, or one alternative of a definition's choice.
enum Edit {
    Root,
    Definition {
        container: &'static str,
        name: String,
    },
    Alternative {
        container: &'static str,
        name: String,
        choice: &'static str,
        /// The alternative's place in each version, absent where that version does not hold it.
        old: Option<usize>,
        new: Option<usize>,
    },
}

impl Edit {
    /// Where the part sits in the old or the new document.
    fn location(&self, old_document: &Value, new_document: &Value) -> Location {
        let (version, pointer) = match self {
            Edit::Root => (Version::New, String::new()),
            Edit::Definition { container, name } => (
                Version::New,
                format!("/{container}/{}", pointer_token(name)),
            ),
            Edit::Alternative {
                container,
                name,
                choice,
                old,
                new,
            } => {
                let (version, index) = match (new, old) {
                    (Some(index), _) => (Version::New, *index),
                    (None, Some(index)) => (Version::Old, *index),
                    (None, None) => unreachable!("an alternative is held by a version"),
                };
                (
                    version,
                    format!("/{container}/{}/{choice}/{index}", pointer_token(name)),
                )
            }
        };
        Location::new(version, pointer, old_document, new_document)
    }
}

/// `name` as one token of a JSON Pointer.
fn pointer_token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// The choice keyword a definition holds its alternatives under.
fn choice_of(definition: &Value) -> Option<(&'static str, &Vec<Value>)> {
    CHOICE_KEYWORDS.into_iter().find_map(|keyword| {
        definition
            .get(keyword)
            .and_then(Value::as_array)
            .map(|alternatives| (keyword, alternatives))
    })
}

/// Whether the two definitions are embedded resources with different identifiers. References
/// choose such a resource by its identifier, so one does not stand in for the other.
fn are_different_resources(old: &Value, new: &Value) -> bool {
    old.get("$id").and_then(Value::as_str) != new.get("$id").and_then(Value::as_str)
}

/// `schema` without `keywords`.
fn without(schema: &Value, keywords: &[&str]) -> Value {
    match schema {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(keyword, _)| !keywords.contains(&keyword.as_str()))
                .map(|(keyword, value)| (keyword.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The parts differing between the versions. Alternatives equal in both are the same alternative
/// wherever they sit; the rest pair up in order, and what is left over was added or removed.
fn edits(old: &Value, new: &Value) -> Vec<Edit> {
    let mut found = Vec::new();
    if without(old, &DEFINITION_KEYWORDS) != without(new, &DEFINITION_KEYWORDS) {
        found.push(Edit::Root);
    }
    for container in DEFINITION_KEYWORDS {
        let (Some(old_definitions), Some(new_definitions)) = (
            old.get(container).and_then(Value::as_object),
            new.get(container).and_then(Value::as_object),
        ) else {
            continue;
        };
        for (name, old_body) in old_definitions {
            let Some(new_body) = new_definitions.get(name) else {
                continue;
            };
            if are_different_resources(old_body, new_body) {
                continue;
            }
            let (old_choice, new_choice) = (choice_of(old_body), choice_of(new_body));
            let (Some((choice, old_alternatives)), Some((_, new_alternatives))) =
                (old_choice, new_choice)
            else {
                if old_body != new_body {
                    found.push(Edit::Definition {
                        container,
                        name: name.clone(),
                    });
                }
                continue;
            };
            if old_choice.map(|(keyword, _)| keyword) != new_choice.map(|(keyword, _)| keyword) {
                found.push(Edit::Definition {
                    container,
                    name: name.clone(),
                });
                continue;
            }
            if without(old_body, &[choice]) != without(new_body, &[choice]) {
                found.push(Edit::Definition {
                    container,
                    name: name.clone(),
                });
            }
            let mut unmatched_new: Vec<usize> = (0..new_alternatives.len()).collect();
            let mut unmatched_old = Vec::new();
            for (index, alternative) in old_alternatives.iter().enumerate() {
                match unmatched_new
                    .iter()
                    .position(|candidate| new_alternatives[*candidate] == *alternative)
                {
                    Some(position) => {
                        unmatched_new.remove(position);
                    }
                    None => unmatched_old.push(index),
                }
            }
            let paired = unmatched_old.len().max(unmatched_new.len());
            for position in 0..paired {
                found.push(Edit::Alternative {
                    container,
                    name: name.clone(),
                    choice,
                    old: unmatched_old.get(position).copied(),
                    new: unmatched_new.get(position).copied(),
                });
            }
        }
    }
    found
}

/// The old version with one part taken from the new one. Definitions only the new version holds
/// come along, since the part may refer to them; a definition nothing refers to changes nothing.
/// An embedded resource of the new version comes along under a free name when the old version
/// holds another resource under its name.
fn with_edit(old: &Value, new: &Value, edit: &Edit) -> Value {
    let mut hybrid = old.clone();
    for container in DEFINITION_KEYWORDS {
        let Some(new_definitions) = new.get(container).and_then(Value::as_object) else {
            continue;
        };
        if hybrid.get(container).is_none() {
            hybrid[container] = json!({});
        }
        let Some(definitions) = hybrid[container].as_object_mut() else {
            continue;
        };
        for (name, body) in new_definitions {
            match definitions.get(name) {
                None => {
                    definitions.insert(name.clone(), body.clone());
                }
                Some(held) if are_different_resources(held, body) => {
                    let mut free = format!("{name}-new");
                    while definitions.contains_key(&free) || new_definitions.contains_key(&free) {
                        free.push_str("-new");
                    }
                    definitions.insert(free, body.clone());
                }
                Some(_) => {}
            }
        }
    }
    match edit {
        Edit::Root => {
            let mut root = without(new, &DEFINITION_KEYWORDS);
            for container in DEFINITION_KEYWORDS {
                if let Some(definitions) = hybrid.get(container) {
                    root[container] = definitions.clone();
                }
            }
            root
        }
        Edit::Definition { container, name } => {
            let mut body = new[container][name].clone();
            if let (Some((choice, alternatives)), Some((new_choice, _))) =
                (choice_of(&old[container][name]), choice_of(&body))
            {
                if choice == new_choice {
                    body[choice] = Value::Array(alternatives.clone());
                }
            }
            hybrid[container][name] = body;
            hybrid
        }
        Edit::Alternative {
            container,
            name,
            choice,
            old: old_index,
            new: new_index,
        } => {
            let taken = new_index.map(|index| new[container][name][choice][index].clone());
            if let Some(alternatives) = hybrid[container][name][choice].as_array_mut() {
                match (old_index, taken) {
                    (Some(index), Some(alternative)) => alternatives[*index] = alternative,
                    (None, Some(alternative)) => alternatives.push(alternative),
                    (Some(index), None) => {
                        alternatives.remove(*index);
                    }
                    (None, None) => {}
                }
            }
            hybrid
        }
    }
}

/// A part whose change alone could not be decided.
struct UndecidedPart {
    location: Location,
    unresolved: Unresolved,
}

/// The parts of the schema whose change alone narrows or widens it, and those not decided.
#[derive(Default)]
struct Located {
    narrowed: Vec<Location>,
    narrowing_undecided: Vec<UndecidedPart>,
    widened: Vec<Location>,
    widening_undecided: Vec<UndecidedPart>,
}

impl Located {
    /// Take each differing part from the new version alone and compare the result with the old
    /// version.
    fn find(
        old: &Value,
        new: &Value,
        old_schema: &CanonicalSchema,
        canonicalize: &dyn Fn(&Value) -> Result<CanonicalSchema, String>,
    ) -> Self {
        let mut located = Self::default();
        let edits = edits(old, new);
        if edits.len() > MAX_EDITS {
            return located;
        }
        for edit in &edits {
            let location = edit.location(old, new);
            let edited = match canonicalize(&with_edit(old, new, edit)) {
                Ok(edited) => edited,
                Err(error) => {
                    for undecided in [
                        &mut located.narrowing_undecided,
                        &mut located.widening_undecided,
                    ] {
                        undecided.push(UndecidedPart {
                            location: location.clone(),
                            unresolved: Unresolved::Incomparable(format!(
                                "this part alone cannot be read: {error}"
                            )),
                        });
                    }
                    continue;
                }
            };
            let part = NamedSchema {
                name: "this part alone",
                schema: &edited,
            };
            for (covering, other, responsible, undecided) in [
                (
                    &edited,
                    old_schema,
                    &mut located.narrowed,
                    &mut located.narrowing_undecided,
                ),
                (
                    old_schema,
                    &edited,
                    &mut located.widened,
                    &mut located.widening_undecided,
                ),
            ] {
                let unresolved = match covering.covers(other) {
                    Ok(Containment::Yes) => continue,
                    Ok(Containment::No) => {
                        responsible.push(location.clone());
                        continue;
                    }
                    Ok(Containment::Unknown(reason)) => Unresolved::Comparison(reason),
                    Err(error) => Unresolved::Incomparable(
                        part.unsupported_reason()
                            .unwrap_or_else(|| error.to_string()),
                    ),
                };
                undecided.push(UndecidedPart {
                    location: location.clone(),
                    unresolved,
                });
            }
        }
        located
    }

    /// The parts responsible for `change`, then those not decided.
    fn of(&self, change: Change) -> (&[Location], &[UndecidedPart]) {
        match change {
            Change::Narrowing => (&self.narrowed, &self.narrowing_undecided),
            Change::Widening => (&self.widened, &self.widening_undecided),
        }
    }
}

/// Print a GitHub Actions workflow command per finding about `check`, as an error where the finding fails the run.
fn annotate(
    check: &ChangeCheck,
    located: &Located,
    fail_on: FailOn,
    allow_undecided: bool,
    old: &str,
    new: &str,
) {
    let named = fail_on.names(check.change);
    let summary = check.summary(old, new);
    match &check.outcome {
        Outcome::Absent => {}
        Outcome::Happened { .. } => {
            let (responsible, undecided) = located.of(check.change);
            if responsible.is_empty() {
                print_workflow_command(named, &summary);
            }
            for location in responsible {
                print_workflow_command(
                    named,
                    &format!("{summary}, at {}", location.display(old, new)),
                );
            }
            for part in undecided {
                print_workflow_command(
                    false,
                    &format!(
                        "{summary}, undecided at {}, reason: {}",
                        part.location.display(old, new),
                        part.unresolved.describe(check.change, old, new)
                    ),
                );
            }
        }
        Outcome::Undecided(unresolved) => print_workflow_command(
            named && !allow_undecided,
            &format!(
                "{summary}, reason: {}",
                unresolved.describe(check.change, old, new)
            ),
        ),
    }
}

/// Print `message` as a GitHub Actions error, or as a warning where it does not fail the run.
fn print_workflow_command(fails: bool, message: &str) {
    let level = if fails { "error" } else { "warning" };
    let message = message
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    out!("::{level}::{message}");
}

fn run_compare(args: CompareArgs) -> ExitCode {
    let CompareArgs {
        old,
        new,
        fail_on,
        allow_undecided,
        draft,
        format,
        ignore_unknown_formats,
        resources,
        output,
        http,
    } = args;

    let offline = http.offline;
    let http_options = http.into_http_options();
    let retrieval = Retrieval {
        http: http_options.as_ref(),
        offline,
    };
    let registry = match build_resource_registry(&resources, retrieval) {
        Ok(registry) => registry,
        Err(error) => return fail_with_error(error),
    };

    let canonicalize = |schema: &Value| -> Result<CanonicalSchema, String> {
        let mut options = jsonschema::canonical::options()
            .with_registry(&registry)
            .should_ignore_unknown_formats(ignore_unknown_formats);
        if offline {
            options = options.offline();
        } else {
            let retriever =
                jsonschema::HttpRetriever::new(&http_options.clone().unwrap_or_default())
                    .map_err(|error| error.to_string())?;
            options = options.with_retriever(retriever);
        }
        if let Some(draft) = draft {
            options = options.with_draft(draft.into());
        }
        if let Some(validate_formats) = format.validate_formats() {
            options = options.should_validate_formats(validate_formats);
        }
        options
            .canonicalize(schema)
            .map_err(|error| error.to_string())
    };
    let read = |path: &Path| -> Result<(Value, CanonicalSchema), String> {
        let document = read_json_or_yaml(path).map_err(|error| error.to_string())?;
        let schema =
            canonicalize(&document).map_err(|error| format!("{}: {error}", display_path(path)))?;
        Ok((document, schema))
    };
    let ((old_document, old_schema), (new_document, new_schema)) = match (read(&old), read(&new)) {
        (Ok(old), Ok(new)) => (old, new),
        (Err(error), _) | (_, Err(error)) => return fail_with_error(error),
    };
    let (old, new) = (display_path(&old), display_path(&new));
    let (old_version, new_version) = (
        NamedSchema {
            name: &old,
            schema: &old_schema,
        },
        NamedSchema {
            name: &new,
            schema: &new_schema,
        },
    );
    let narrowing = ChangeCheck::run(Change::Narrowing, &old_version, &new_version);
    let widening = ChangeCheck::run(Change::Widening, &old_version, &new_version);

    let located = if narrowing.happened() || widening.happened() {
        Located::find(&old_document, &new_document, &old_schema, &canonicalize)
    } else {
        Located::default()
    };

    match output {
        CompareOutput::Text | CompareOutput::Github => {
            for check in [&narrowing, &widening] {
                out!("{}", check.summary(&old, &new));
                if let Some(reason) = check.reason(&old, &new) {
                    out!("  reason: {reason}");
                }
                if check.happened() {
                    let (responsible, undecided) = located.of(check.change);
                    for location in responsible {
                        out!("  at {}", location.display(&old, &new));
                    }
                    for part in undecided {
                        out!("  undecided at {}", part.location.display(&old, &new));
                        out!(
                            "    reason: {}",
                            part.unresolved.describe(check.change, &old, &new)
                        );
                    }
                }
                if let Some(difference) = check.difference() {
                    out!("{difference:#}");
                }
            }
            if output == CompareOutput::Github {
                for check in [&narrowing, &widening] {
                    annotate(check, &located, fail_on, allow_undecided, &old, &new);
                }
            }
        }
        CompareOutput::Json => {
            let locations = |check: &ChangeCheck, responsible: bool| -> Value {
                if !check.happened() {
                    return json!([]);
                }
                let (decided, undecided) = located.of(check.change);
                if responsible {
                    return decided.iter().map(Location::as_json).collect();
                }
                undecided
                    .iter()
                    .map(|part| {
                        let mut entry = part.location.as_json();
                        entry["reason"] = json!(part.unresolved.describe(check.change, &old, &new));
                        entry
                    })
                    .collect()
            };
            let report = json!({
                "narrowing": narrowing.label(),
                "widening": widening.label(),
                "no_longer_accepted": narrowing.difference(),
                "newly_accepted": widening.difference(),
                "narrowing_reason": narrowing.reason(&old, &new),
                "widening_reason": widening.reason(&old, &new),
                "narrowed_at": locations(&narrowing, true),
                "widened_at": locations(&widening, true),
                "narrowing_undecided_at": locations(&narrowing, false),
                "widening_undecided_at": locations(&widening, false),
            });
            out!("{report:#}");
        }
    }

    let named = [&narrowing, &widening]
        .into_iter()
        .filter(|check| fail_on.names(check.change));
    let mut undecided = false;
    for check in named {
        match check.outcome {
            Outcome::Happened { .. } => return Verdict::Invalid.into(),
            Outcome::Undecided(_) => undecided = true,
            Outcome::Absent => {}
        }
    }
    if undecided && !allow_undecided {
        ExitCode::from(EXIT_UNDECIDED)
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Validate(args)) => run_validate(args),
        Some(Command::Bundle(args)) => run_bundle(args),
        Some(Command::Dereference(args)) => run_dereference(args),
        Some(Command::Canonicalize(args)) => run_canonicalize(args),
        Some(Command::Compare(args)) => run_compare(args),
        None => {
            // Flat invocation is deprecated — emit a warning, then proceed as `validate`
            if let Some(schema) = cli.schema {
                eprintln!(
                    "warning: flat invocation is deprecated. Use `jsonschema-cli validate {}` instead.",
                    schema.display()
                );
                run_validate(ValidateArgs {
                    schema: Some(schema),
                    instances: cli.instances,
                    draft: cli.draft,
                    format: FormatAssertionArgs::from_flags(
                        cli.assert_format,
                        cli.no_assert_format,
                    ),
                    vocabularies: Vec::new(),
                    output: cli.output,
                    errors_only: cli.errors_only,
                    http: HttpArgs {
                        connect_timeout: cli.connect_timeout,
                        timeout: cli.timeout,
                        insecure: cli.insecure,
                        cacert: cli.cacert,
                        offline: false,
                    },
                })
            } else {
                fail_with_usage("a schema argument is required. Use `jsonschema-cli validate --help`, `jsonschema-cli bundle --help`, or `jsonschema-cli dereference --help`.")
            }
        }
    }
}
