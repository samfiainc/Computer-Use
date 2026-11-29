//! Mapping from [`cu_core::Error`] to the Python exception hierarchy in `computer_use.errors`.

use cu_core::{Error, Permission};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyType;

const MODULE: &str = "computer_use.errors";

/// The exception class name for an error.
pub fn class_name(e: &Error) -> &'static str {
    match e {
        Error::PermissionDenied(_) => "PermissionDeniedError",
        Error::NotFound(_) => "NotFoundError",
        Error::Timeout(..) => "TimedOutError",
        Error::Unsupported(_) => "UnsupportedError",
        Error::InvalidArgument(_) => "InvalidArgumentError",
        Error::StaleElement(_) => "StaleElementError",
        Error::Blocked(_) => "BlockedError",
        Error::Cancelled(_) => "CancelledError",
        Error::Platform { .. } => "PlatformError",
        Error::Io(_) => "ComputerUseIOError",
        _ => "ComputerUseError",
    }
}

/// The snake_case name used for a permission in Python.
pub fn permission_name(p: Permission) -> &'static str {
    match p {
        Permission::ScreenRecording => "screen_recording",
        Permission::Accessibility => "accessibility",
        Permission::InputMonitoring => "input_monitoring",
        Permission::Automation => "automation",
    }
}

fn class<'py>(py: Python<'py>, name: &'static str) -> PyResult<Bound<'py, PyType>> {
    // Classes are looked up once per process and cached; the common ones get their own cell.
    macro_rules! cached {
        ($($n:literal),*) => {
            match name {
                $($n => {
                    static CELL: PyOnceLock<Py<PyType>> = PyOnceLock::new();
                    return CELL.import(py, MODULE, $n).map(|t| t.clone());
                })*
                _ => {}
            }
        };
    }
    cached!(
        "ComputerUseError",
        "PermissionDeniedError",
        "NotFoundError",
        "TimedOutError",
        "UnsupportedError",
        "InvalidArgumentError",
        "StaleElementError",
        "BlockedError",
        "CancelledError",
        "PlatformError",
        "ComputerUseIOError"
    );
    Ok(py.import(MODULE)?.getattr(name)?.cast_into()?)
}

/// Build the Python exception for a toolkit error.
pub fn to_py_err(py: Python<'_>, e: Error) -> PyErr {
    let message = e.to_string();
    let build = || -> PyResult<PyErr> {
        let cls = class(py, class_name(&e))?;
        let inst = cls.call1((message.as_str(),))?;
        match &e {
            Error::PermissionDenied(p) => inst.setattr("permission", permission_name(*p))?,
            Error::Timeout(d, _) => inst.setattr("seconds", d.as_secs_f64())?,
            Error::Platform { code, .. } => inst.setattr("platform_code", *code)?,
            // Like a built-in OSError: `errno` when the OS reported one, else None.
            Error::Io(io) => {
                if let Some(errno) = io.raw_os_error() {
                    inst.setattr("errno", errno)?;
                }
            }
            _ => {}
        }
        // `Error` is non-exhaustive: a variant this build does not know yet is raised as the
        // base class, but still with the toolkit's own code rather than "other".
        if class_name(&e) == "ComputerUseError" {
            inst.setattr("code", e.code())?;
        }
        Ok(PyErr::from_value(inst))
    };
    // If the Python package is missing (e.g. the extension imported on its own), still raise.
    build().unwrap_or_else(|_| PyRuntimeError::new_err(format!("{}: {message}", e.code())))
}

/// `?`-friendly conversion of toolkit results into Python results.
pub trait OrRaise<T> {
    fn or_raise(self) -> PyResult<T>;
}

impl<T> OrRaise<T> for cu_core::Result<T> {
    #[inline]
    fn or_raise(self) -> PyResult<T> {
        self.map_err(|e| Python::attach(|py| to_py_err(py, e)))
    }
}

/// The result of toolkit work run through [`crate::gil::detach`]: the outer error is a caught
/// panic (already a Python exception), the inner one a toolkit error.
impl<T> OrRaise<T> for PyResult<cu_core::Result<T>> {
    #[inline]
    fn or_raise(self) -> PyResult<T> {
        self?.or_raise()
    }
}

/// Build one error of every kind, for `_native._raise_for_tests`.
pub fn sample(kind: &str) -> Option<Error> {
    Some(match kind {
        "permission_denied" => Error::PermissionDenied(Permission::ScreenRecording),
        "permission_denied:accessibility" => Error::PermissionDenied(Permission::Accessibility),
        "permission_denied:input_monitoring" => Error::PermissionDenied(Permission::InputMonitoring),
        "permission_denied:automation" => Error::PermissionDenied(Permission::Automation),
        "not_found" => Error::NotFound("sample".into()),
        "timeout" => Error::Timeout(std::time::Duration::from_millis(1500), "sample".into()),
        "unsupported" => Error::Unsupported("sample".into()),
        "invalid_argument" => Error::InvalidArgument("sample".into()),
        "stale_element" => Error::StaleElement("sample".into()),
        "blocked" => Error::Blocked("sample".into()),
        "cancelled" => Error::Cancelled("sample".into()),
        "platform" => Error::platform(-25204, "sample"),
        "io" => Error::Io(std::io::Error::from_raw_os_error(2)),
        "io:no_errno" => Error::Io(std::io::Error::other("sample")),
        "other" => Error::other("sample"),
        _ => return None,
    })
}

/// Shorthand for an `InvalidArgumentError`.
pub fn invalid(message: impl Into<String>) -> PyErr {
    Python::attach(|py| to_py_err(py, Error::InvalidArgument(message.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_has_a_class() {
        let cases = [
            (Error::PermissionDenied(Permission::Accessibility), "PermissionDeniedError"),
            (Error::NotFound("x".into()), "NotFoundError"),
            (Error::Timeout(std::time::Duration::from_secs(1), "x".into()), "TimedOutError"),
            (Error::Unsupported("x".into()), "UnsupportedError"),
            (Error::InvalidArgument("x".into()), "InvalidArgumentError"),
            (Error::StaleElement("x".into()), "StaleElementError"),
            (Error::Blocked("x".into()), "BlockedError"),
            (Error::Cancelled("x".into()), "CancelledError"),
            (Error::platform(1, "x"), "PlatformError"),
            (Error::Io(std::io::Error::other("x")), "ComputerUseIOError"),
            (Error::other("x"), "ComputerUseError"),
        ];
        for (e, name) in cases {
            assert_eq!(class_name(&e), name);
        }
        assert_eq!(permission_name(Permission::ScreenRecording), "screen_recording");
    }
}
