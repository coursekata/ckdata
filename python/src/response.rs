use ckdata::response::{Document, Number};
use pyo3::{
    IntoPyObjectExt,
    prelude::*,
    types::{PyDict, PyList},
};

pub(super) fn value(py: Python<'_>, data: Document) -> PyResult<Py<PyAny>> {
    match data {
        Document::Object(object) => {
            let dict = PyDict::new(py);
            for (name, field) in object {
                dict.set_item(name, value(py, field)?)?;
            }
            Ok(dict.into_any().unbind())
        }
        Document::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(value(py, item)?)?;
            }
            Ok(list.into_any().unbind())
        }
        Document::String(s) => s.into_py_any(py),
        Document::Number(Number::PosInt(n)) => n.into_py_any(py),
        Document::Number(Number::NegInt(n)) => n.into_py_any(py),
        Document::Number(Number::Float(n)) => n.into_py_any(py),
        Document::Bool(b) => b.into_py_any(py),
        Document::Null => Ok(py.None()),
    }
}
