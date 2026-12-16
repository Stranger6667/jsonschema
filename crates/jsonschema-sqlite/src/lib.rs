//! SQLite extension for JSON Schema validation.
use std::{
    borrow::Cow,
    ffi::{c_int, CStr},
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[cfg(feature = "loadable")]
use std::{
    mem::{offset_of, zeroed},
    ptr::copy_nonoverlapping,
};

use ahash::RandomState;

use jsonschema::{
    json::{JsonText, JsonTextDocument},
    Validator,
};
use lru::LruCache;
use rusqlite::{
    ffi,
    functions::{Context, FunctionFlags},
    types::{Value, ValueRef},
    vtab::{
        self, Filters, IndexConstraintOp, IndexInfo, Module, VTab, VTabConfig, VTabConnection,
        VTabCursor,
    },
    Connection, Error, Result,
};

type TextValidator = Validator<JsonText>;
type ValidatorCache = LruCache<Vec<u8>, Arc<TextValidator>, RandomState>;

const CACHED_SCHEMAS: NonZeroUsize = NonZeroUsize::new(128).expect("128 is non zero");

/// Compiled validators of one connection, keyed by the schema text. SQLite drops its own
/// per-statement copy whenever a statement is reset, as on every one-row `INSERT`.
#[derive(Clone)]
struct Schemas(Arc<Mutex<ValidatorCache>>);

impl Schemas {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(LruCache::with_hasher(
            CACHED_SCHEMAS,
            RandomState::new(),
        ))))
    }

    fn get_or_compile(
        &self,
        schema: ValueRef<'_>,
    ) -> std::result::Result<Arc<TextValidator>, String> {
        let ValueRef::Text(schema) = schema else {
            return Err("schema must be JSON text".to_string());
        };
        if let Some(validator) = self.lock().get(schema) {
            return Ok(Arc::clone(validator));
        }
        let validator = Arc::new(compile(schema)?);
        self.lock().put(schema.to_vec(), Arc::clone(&validator));
        Ok(validator)
    }

    fn lock(&self) -> MutexGuard<'_, ValidatorCache> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Registers the extension's SQL functions on `connection`.
///
/// # Errors
///
/// Returns an error if SQLite rejects a registration.
pub fn register(connection: &Connection) -> Result<()> {
    const ITER_ERRORS: Module<IterErrors> = Module::eponymous_only_module();
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    let schemas = Schemas::new();
    let cache = schemas.clone();
    connection.create_scalar_function(c"jsonschema_is_valid", 2, flags, move |context| {
        with_arguments(context, &cache, |validator, document| {
            validator.is_valid(document.root())
        })
    })?;
    let cache = schemas.clone();
    connection.create_scalar_function(c"jsonschema_validate", 2, flags, move |context| {
        Ok(with_arguments(context, &cache, |validator, document| {
            validator
                .validate(document.root())
                .err()
                .map(|error| error.to_string())
        })?
        .flatten())
    })?;
    for arguments in [2, 3] {
        let cache = schemas.clone();
        let function = move |context: &mut Context<'_>| evaluate(context, &cache);
        connection.create_scalar_function(c"jsonschema_evaluate", arguments, flags, function)?;
    }
    connection.create_module(c"jsonschema_iter_errors", &ITER_ERRORS, Some(schemas))
}

/// Entry point SQLite calls when it loads the library.
///
/// # Safety
///
/// SQLite calls it with a valid connection handle and API routine table.
#[cfg(feature = "loadable")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_extension_init(
    db: *mut ffi::sqlite3,
    error_message: *mut *mut std::ffi::c_char,
    api: *mut ffi::sqlite3_api_routines,
) -> c_int {
    unsafe {
        let version = (*api).libversion_number.map_or(0, |version| version());
        if version < MINIMUM_SQLITE_VERSION {
            let message = format!(
                "jsonschema-sqlite requires SQLite {} or newer, found {}\0",
                format_version(MINIMUM_SQLITE_VERSION),
                format_version(version)
            );
            *error_message = (*api).mprintf.map_or(std::ptr::null_mut(), |mprintf| {
                mprintf(c"%s".as_ptr(), message.as_ptr())
            });
            return ffi::SQLITE_ERROR;
        }
        // The bindings describe a newer routine table than older SQLite provides and reject
        // any runtime older than themselves. Pass only the routines of the minimum version;
        // the extension calls nothing newer.
        let mut routines: ffi::sqlite3_api_routines = zeroed();
        copy_nonoverlapping(
            api.cast::<u8>(),
            (&raw mut routines).cast::<u8>(),
            offset_of!(ffi::sqlite3_api_routines, create_filename),
        );
        routines.libversion_number = Some(bindings_version);
        Connection::extension_init2(db, error_message, &raw mut routines, |connection| {
            register(&connection).map(|()| false)
        })
    }
}

// `SQLITE_INNOCUOUS` and `SQLITE_VTAB_INNOCUOUS` need 3.31.0. Its routine table ends before
// `create_filename`.
#[cfg(feature = "loadable")]
const MINIMUM_SQLITE_VERSION: c_int = 3_031_000;

#[cfg(feature = "loadable")]
extern "C" fn bindings_version() -> c_int {
    ffi::SQLITE_VERSION_NUMBER
}

#[cfg(feature = "loadable")]
fn format_version(version: c_int) -> String {
    format!(
        "{}.{}.{}",
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000
    )
}

fn compile(schema: &[u8]) -> std::result::Result<TextValidator, String> {
    let schema: serde_json::Value = serde_json::from_slice(schema)
        .map_err(|error| format!("invalid JSON in schema: {error}"))?;
    jsonschema::options_for::<JsonText>()
        .build(&schema)
        .map_err(|error| format!("invalid schema: {error}"))
}

fn parse(instance: ValueRef<'_>) -> Result<JsonTextDocument<'_>> {
    let instance = match instance {
        ValueRef::Text(instance) => instance,
        ValueRef::Blob(_) => {
            return Err(user_error(
                "instance must be JSON text, wrap JSONB in json()".to_string(),
            ));
        }
        _ => return Err(user_error("instance must be JSON text".to_string())),
    };
    JsonText::parse(instance)
        .map_err(|error| user_error(format!("invalid JSON in instance: {error}")))
}

fn user_error(message: String) -> Error {
    Error::UserFunctionError(message.into())
}

/// Runs `f` on the schema in argument 0 and the instance in argument 1. A NULL in either gives
/// NULL.
fn with_arguments<T>(
    context: &Context<'_>,
    schemas: &Schemas,
    f: impl FnOnce(&TextValidator, &JsonTextDocument<'_>) -> T,
) -> Result<Option<T>> {
    if matches!(context.get_raw(0), ValueRef::Null) || matches!(context.get_raw(1), ValueRef::Null)
    {
        return Ok(None);
    }
    let validator = context.get_or_create_aux(0, |schema| schemas.get_or_compile(schema))?;
    let document = parse(context.get_raw(1))?;
    Ok(Some(f(&validator, &document)))
}

fn evaluate(context: &Context<'_>, schemas: &Schemas) -> Result<Option<String>> {
    let format = if context.len() == 3 {
        context.get::<String>(2)?
    } else {
        "list".to_string()
    };
    with_arguments(context, schemas, |validator, document| {
        let evaluation = validator.evaluate(document.root());
        let output = match format.as_str() {
            "flag" => serde_json::to_string(&evaluation.flag()),
            "list" => serde_json::to_string(&evaluation.list()),
            "hierarchical" => serde_json::to_string(&evaluation.hierarchical()),
            _ => {
                return Err(user_error(format!(
                    "unknown output format '{format}': expected 'flag', 'list' or 'hierarchical'"
                )))
            }
        };
        Ok(output.expect("evaluation output serializes to JSON"))
    })?
    .transpose()
}

const COLUMN_SCHEMA: c_int = 3;
const COLUMN_INSTANCE: c_int = 4;
// `idx_num` for a plan where both arguments are bound.
const BOTH_ARGUMENTS: c_int = 1;

#[repr(C)]
struct IterErrors {
    base: ffi::sqlite3_vtab,
    schemas: Schemas,
}

// SQLite drives a virtual table from one thread at a time.
#[allow(unsafe_code)]
unsafe impl Send for IterErrors {}

#[allow(unsafe_code)]
unsafe impl VTab for IterErrors {
    type Aux = Schemas;
    type Cursor<'a> = IterErrorsCursor<'a>;

    fn connect(
        db: &mut VTabConnection,
        aux: Option<&Schemas>,
        _module_name: &str,
        _database_name: &str,
        _table_name: &str,
        _args: &[&str],
    ) -> Result<(Cow<'static, CStr>, Self)> {
        db.config(VTabConfig::Innocuous)?;
        Ok((
            Cow::Borrowed(
                c"CREATE TABLE x(instance_path, schema_path, message, schema hidden, instance hidden)",
            ),
            IterErrors {
                base: ffi::sqlite3_vtab::default(),
                schemas: aux.cloned().expect("register passes the cache"),
            },
        ))
    }

    fn best_index(&self, info: &mut IndexInfo) -> Result<bool> {
        let mut schema = None;
        let mut instance = None;
        let mut unusable = false;
        for (index, constraint) in info.constraints().enumerate() {
            let slot = match constraint.column() {
                COLUMN_SCHEMA => &mut schema,
                COLUMN_INSTANCE => &mut instance,
                _ => continue,
            };
            if constraint.is_usable()
                && constraint.operator() == IndexConstraintOp::SQLITE_INDEX_CONSTRAINT_EQ
            {
                *slot = Some(index);
            } else {
                unusable = true;
            }
        }
        let (Some(schema), Some(instance)) = (schema, instance) else {
            // Another plan binds the arguments from the joined table.
            return Ok(!unusable);
        };
        for (argument, index) in [(1, schema), (2, instance)] {
            let mut usage = info.constraint_usage(index);
            usage.set_argv_index(argument);
            usage.set_omit(true);
        }
        info.set_idx_num(BOTH_ARGUMENTS);
        info.set_estimated_cost(1.0);
        Ok(true)
    }

    fn open(&self) -> Result<IterErrorsCursor<'_>> {
        Ok(IterErrorsCursor {
            base: ffi::sqlite3_vtab_cursor::default(),
            table: self,
            schema: Value::Null,
            instance: Value::Null,
            rows: Vec::new(),
            position: 0,
        })
    }
}

struct ErrorRow {
    instance_path: String,
    schema_path: String,
    message: String,
}

#[repr(C)]
struct IterErrorsCursor<'a> {
    base: ffi::sqlite3_vtab_cursor,
    table: &'a IterErrors,
    // The arguments, returned for the hidden columns.
    schema: Value,
    instance: Value,
    rows: Vec<ErrorRow>,
    position: usize,
}

#[allow(unsafe_code)]
unsafe impl VTabCursor for IterErrorsCursor<'_> {
    fn filter(
        &mut self,
        idx_num: c_int,
        _idx_str: Option<&CStr>,
        args: &Filters<'_>,
    ) -> Result<()> {
        self.rows.clear();
        self.position = 0;
        if idx_num != BOTH_ARGUMENTS {
            return Ok(());
        }
        self.schema = args.get(0)?;
        self.instance = args.get(1)?;
        let (schema, instance) = (ValueRef::from(&self.schema), ValueRef::from(&self.instance));
        if matches!(schema, ValueRef::Null) || matches!(instance, ValueRef::Null) {
            return Ok(());
        }
        let validator = self
            .table
            .schemas
            .get_or_compile(schema)
            .map_err(Error::ModuleError)?;
        let document = parse(instance).map_err(|error| Error::ModuleError(error.to_string()))?;
        let rows = validator
            .iter_errors(document.root())
            .map(|error| ErrorRow {
                instance_path: error.instance_path().to_string(),
                schema_path: error.schema_path().to_string(),
                message: error.to_string(),
            })
            .collect();
        self.rows = rows;
        Ok(())
    }

    fn next(&mut self) -> Result<()> {
        self.position += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.position >= self.rows.len()
    }

    fn column(&self, context: &mut vtab::Context, column: c_int) -> Result<()> {
        let row = &self.rows[self.position];
        match column {
            0 => context.set_result(&row.instance_path),
            1 => context.set_result(&row.schema_path),
            2 => context.set_result(&row.message),
            COLUMN_SCHEMA => context.set_result(&self.schema),
            _ => context.set_result(&self.instance),
        }
    }

    fn rowid(&self) -> Result<i64> {
        Ok(i64::try_from(self.position).expect("row count fits in i64"))
    }
}
