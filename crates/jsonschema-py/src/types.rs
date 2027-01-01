use pyo3::{
    ffi::PyTypeObject,
    sync::PyOnceLock,
    types::{
        PyAnyMethods, PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple, PyType,
        PyTypeMethods,
    },
    Python,
};

pub static mut STR_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut INT_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut BOOL_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut NONE_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut FLOAT_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut LIST_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut DICT_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut TUPLE_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();
pub static mut DECIMAL_TYPE: *mut PyTypeObject = std::ptr::null_mut::<PyTypeObject>();

static INIT: PyOnceLock<()> = PyOnceLock::new();

fn look_up_decimal_type(py: Python<'_>) -> *mut PyTypeObject {
    let module = py
        .import("decimal")
        .expect("failed to import the stdlib decimal module");
    let decimal_type = module
        .getattr("Decimal")
        .expect("decimal.Decimal is missing")
        .cast_into::<PyType>()
        .expect("decimal.Decimal is not a type");
    decimal_type.as_type_ptr()
}

/// Fill the type pointers. Call before any use of them.
pub fn init(py: Python<'_>) {
    INIT.get_or_init(py, || unsafe {
        STR_TYPE = py.get_type::<PyString>().as_type_ptr();
        DICT_TYPE = py.get_type::<PyDict>().as_type_ptr();
        TUPLE_TYPE = py.get_type::<PyTuple>().as_type_ptr();
        LIST_TYPE = py.get_type::<PyList>().as_type_ptr();
        NONE_TYPE = py.None().bind(py).get_type().as_type_ptr();
        BOOL_TYPE = py.get_type::<PyBool>().as_type_ptr();
        INT_TYPE = py.get_type::<PyInt>().as_type_ptr();
        FLOAT_TYPE = py.get_type::<PyFloat>().as_type_ptr();
        DECIMAL_TYPE = look_up_decimal_type(py);
    });
}
