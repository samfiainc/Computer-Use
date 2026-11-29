//! One generic N-API async task: run a closure on the libuv thread pool, resolve a Promise.

use napi::bindgen_prelude::{AsyncTask, ToNapiValue, TypeName};
use napi::{Env, Task};

use crate::error::{to_napi, Result};

type Work<T> = Box<dyn FnOnce() -> Result<T> + Send>;

/// A unit of blocking work whose result converts straight to a JavaScript value.
pub struct Job<T>(Option<Work<T>>);

impl<T: ToNapiValue + TypeName + Send + 'static> Job<T> {
    /// Queue `work` on the thread pool; the returned task becomes a Promise.
    pub fn spawn(work: impl FnOnce() -> Result<T> + Send + 'static) -> AsyncTask<Job<T>> {
        AsyncTask::new(Job(Some(Box::new(work))))
    }
}

impl<T: ToNapiValue + TypeName + Send + 'static> Task for Job<T> {
    type Output = T;
    type JsValue = T;

    fn compute(&mut self) -> napi::Result<T> {
        let work = self.0.take().ok_or_else(|| napi::Error::from_reason("task polled twice"))?;
        // A panic must reject the Promise, not unwind into libuv.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err(to_napi(cu_core::Error::other("native task panicked"))))
    }

    fn resolve(&mut self, _env: Env, output: T) -> napi::Result<T> {
        Ok(output)
    }
}
