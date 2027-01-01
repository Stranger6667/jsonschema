use jsonschema::{FancyRegex, PatternOptions, PatternSyntax, Regex};
use pyo3::{
    exceptions::{PyTypeError, PyValueError},
    prelude::*,
};

fn parse_syntax(syntax: &str) -> PyResult<PatternSyntax> {
    match syntax {
        "ecma262" => Ok(PatternSyntax::Ecma262),
        "engine" => Ok(PatternSyntax::Engine),
        _ => Err(PyValueError::new_err(format!(
            "Unknown pattern syntax: '{syntax}'. Expected 'ecma262' or 'engine'"
        ))),
    }
}

// Compilation can already run the matcher for names declared by `properties`. Both stages
// propagate callback errors through the same unwind boundary as validation.
fn call_pattern<T>(run: impl FnOnce(Python<'_>) -> PyResult<T>) -> T {
    jsonschema::json::call_python(|| Python::attach(run))
        .unwrap_or_else(|error| std::panic::resume_unwind(Box::new(error)))
}

pub(crate) fn compile_pattern(compile: &Py<PyAny>, pattern: &str) -> impl Fn(&str) -> bool {
    let search = call_pattern(|py| {
        let search = compile.call1(py, (pattern,))?.getattr(py, "search")?;
        if !search.bind(py).is_callable() {
            return Err(PyTypeError::new_err("search must be callable"));
        }
        Ok(search)
    });
    move |text: &str| call_pattern(|py| Ok(!search.call1(py, (text,))?.is_none(py)))
}

/// A `pattern_options` argument resolved to a concrete engine.
pub(crate) enum PyPatternOptions {
    Fancy(PatternOptions<FancyRegex>),
    Regex(PatternOptions<Regex>),
}

/// Convert a Python `pattern_options` argument into [`PatternOptions`].
pub(crate) fn extract_pattern_options(value: &Bound<'_, PyAny>) -> PyResult<PyPatternOptions> {
    if let Ok(opts) = value.extract::<Py<FancyRegexOptions>>() {
        Ok(PyPatternOptions::Fancy(Python::attach(|py| {
            opts.borrow(py).to_pattern_options()
        })))
    } else if let Ok(opts) = value.extract::<Py<RegexOptions>>() {
        Ok(PyPatternOptions::Regex(Python::attach(|py| {
            opts.borrow(py).to_pattern_options()
        })))
    } else {
        Err(PyTypeError::new_err(
            "pattern_options must be an instance of FancyRegexOptions or RegexOptions",
        ))
    }
}

/// FancyRegexOptions(backtrack_limit=None, size_limit=None, dfa_size_limit=None, syntax="ecma262")
///
/// Configuration for the fancy-regex engine, which supports lookaround and backreferences.
///
///     >>> validator = validator_for(
///     ...     {"type": "string", "pattern": "^(a+)+$"},  # Potentially problematic pattern
///     ...     pattern_options=FancyRegexOptions(backtrack_limit=10000)
///     ... )
///
/// Args:
///     backtrack_limit: Maximum number of backtracking steps
///     size_limit: Maximum compiled pattern size in bytes
///     dfa_size_limit: Maximum regex DFA cache size in bytes
///     syntax: "ecma262" translates patterns for the engine, "engine" passes them to it unchanged
#[pyclass(module = "jsonschema_rs")]
#[allow(clippy::struct_field_names)]
pub(crate) struct FancyRegexOptions {
    pub(crate) backtrack_limit: Option<usize>,
    pub(crate) size_limit: Option<usize>,
    pub(crate) dfa_size_limit: Option<usize>,
    pub(crate) syntax: PatternSyntax,
}

#[pymethods]
impl FancyRegexOptions {
    #[new]
    #[pyo3(signature = (backtrack_limit=None, size_limit=None, dfa_size_limit=None, syntax="ecma262"))]
    fn new(
        backtrack_limit: Option<usize>,
        size_limit: Option<usize>,
        dfa_size_limit: Option<usize>,
        syntax: &str,
    ) -> PyResult<Self> {
        Ok(Self {
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            syntax: parse_syntax(syntax)?,
        })
    }
}

impl FancyRegexOptions {
    pub(crate) fn to_pattern_options(&self) -> PatternOptions<FancyRegex> {
        let mut options = PatternOptions::fancy_regex().syntax(self.syntax);
        if let Some(limit) = self.backtrack_limit {
            options = options.backtrack_limit(limit);
        }
        if let Some(limit) = self.size_limit {
            options = options.size_limit(limit);
        }
        if let Some(limit) = self.dfa_size_limit {
            options = options.dfa_size_limit(limit);
        }
        options
    }
}

/// RegexOptions(size_limit=None, dfa_size_limit=None, syntax="ecma262")
///
/// Configuration for the regex engine, which matches in linear time and supports no lookaround
/// or backreferences.
///
///     >>> validator = validator_for(
///     ...     schema,
///     ...     pattern_options=RegexOptions()
///     ... )
///
/// Args:
///     size_limit: Maximum compiled pattern size in bytes
///     dfa_size_limit: Maximum regex DFA cache size in bytes
///     syntax: "ecma262" translates patterns for the engine, "engine" passes them to it unchanged
#[pyclass(module = "jsonschema_rs")]
pub(crate) struct RegexOptions {
    pub(crate) size_limit: Option<usize>,
    pub(crate) dfa_size_limit: Option<usize>,
    pub(crate) syntax: PatternSyntax,
}

#[pymethods]
impl RegexOptions {
    #[new]
    #[pyo3(signature = (size_limit=None, dfa_size_limit=None, syntax="ecma262"))]
    fn new(
        size_limit: Option<usize>,
        dfa_size_limit: Option<usize>,
        syntax: &str,
    ) -> PyResult<Self> {
        Ok(Self {
            size_limit,
            dfa_size_limit,
            syntax: parse_syntax(syntax)?,
        })
    }
}

impl RegexOptions {
    pub(crate) fn to_pattern_options(&self) -> PatternOptions<Regex> {
        let mut options = PatternOptions::regex().syntax(self.syntax);
        if let Some(limit) = self.size_limit {
            options = options.size_limit(limit);
        }
        if let Some(limit) = self.dfa_size_limit {
            options = options.dfa_size_limit(limit);
        }
        options
    }
}
