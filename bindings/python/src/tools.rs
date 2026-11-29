//! `ToolExecutor`: run LLM provider computer-use tool calls (as dicts) through cu-agent.

use std::sync::Mutex;
use std::time::Duration;

use cu_agent::{anthropic, gemini, Executor, ExecutorConfig, ScalePolicy, Settle, ToolCall};
use cu_core::Backend;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use serde_json::{json, Value};

use crate::convert::{from_py, to_py};
use crate::errors::{invalid, OrRaise};
use crate::gil::detach;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Anthropic,
    OpenAi,
    Gemini,
}

/// Executes provider tool calls against a computer and returns provider-shaped results.
///
/// Keep one executor for a whole conversation: model coordinates are interpreted against the
/// last screenshot it returned (scaled to the provider's image limits, mapped back to points).
#[pyclass(frozen, module = "computer_use._native")]
pub struct ToolExecutor {
    executor: Mutex<Executor>,
    provider: Provider,
    model: Option<String>,
}

fn settle_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Settle> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(Settle::default());
    };
    if let Ok(b) = obj.extract::<bool>() {
        return Ok(if b { Settle::default() } else { Settle::None });
    }
    let secs: f64 = obj.extract()?;
    if !secs.is_finite() || secs < 0.0 {
        return Err(invalid("settle must be a bool or a non-negative number of seconds"));
    }
    Ok(Settle::Fixed(Duration::from_secs_f64(secs)))
}

impl ToolExecutor {
    pub fn create(
        backend: Backend,
        provider: &str,
        model: Option<String>,
        settle: Option<&Bound<'_, PyAny>>,
        show_cursor: bool,
        screenshot_after_actions: bool,
    ) -> PyResult<Self> {
        let (provider, policy) = match provider.to_ascii_lowercase().as_str() {
            "anthropic" | "claude" => (
                Provider::Anthropic,
                model.as_deref().map_or(ScalePolicy::anthropic_high_res(), anthropic::scale_policy_for_model),
            ),
            "openai" => (Provider::OpenAi, ScalePolicy::openai()),
            "gemini" | "google" => (Provider::Gemini, ScalePolicy::gemini()),
            other => return Err(invalid(format!("unknown provider {other:?} (anthropic, openai, gemini)"))),
        };
        let config = ExecutorConfig {
            settle: settle_from(settle)?,
            show_cursor,
            screenshot_after_actions,
            ..ExecutorConfig::with_policy(policy)
        };
        Ok(Self { executor: Mutex::new(Executor::new(backend, config)), provider, model })
    }

    fn parse(&self, call: &Bound<'_, PyAny>) -> PyResult<ToolCall> {
        Ok(match self.provider {
            Provider::Anthropic => ToolCall::Anthropic(from_py(call)?),
            Provider::OpenAi => {
                let kind = call.get_item("type").ok().and_then(|t| t.extract::<String>().ok());
                if kind.as_deref() == Some("function_call") {
                    ToolCall::OpenAiFunction(from_py(call)?)
                } else {
                    ToolCall::OpenAi(from_py(call)?)
                }
            }
            Provider::Gemini => ToolCall::Gemini(from_py(call)?),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Executor> {
        self.executor.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[pymethods]
impl ToolExecutor {
    /// The provider name: `"anthropic"`, `"openai"` or `"gemini"`.
    #[getter]
    fn provider(&self) -> &'static str {
        match self.provider {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::Gemini => "gemini",
        }
    }

    /// Execute one tool call and return the result dict to send back to the model
    /// (Anthropic `tool_result`, OpenAI `computer_call_output` / `function_call_output`,
    /// Gemini `function_result`). Failures become error results, never exceptions, so the
    /// model can read them and replan; only a malformed call raises `InvalidArgumentError`.
    ///
    /// Calls carrying safety checks / confirmation requests are declined unless
    /// `safety_acknowledged=True` (pass it only after a human approved them).
    #[pyo3(signature = (call, *, safety_acknowledged=false))]
    fn execute<'py>(
        &self,
        py: Python<'py>,
        call: &Bound<'py, PyAny>,
        safety_acknowledged: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let call = self.parse(call)?;
        let output = detach(py, || self.lock().execute(&call, safety_acknowledged).to_json())?;
        to_py(py, &output)
    }

    /// Like `execute`, but returns `{"result": <result dict>, "error": <text or None>}`. Use it
    /// for OpenAI, whose computer-call output has no error field: send `error` to the model
    /// as an extra message when it is set.
    #[pyo3(signature = (call, *, safety_acknowledged=false))]
    fn execute_detailed<'py>(
        &self,
        py: Python<'py>,
        call: &Bound<'py, PyAny>,
        safety_acknowledged: bool,
    ) -> PyResult<Bound<'py, PyDict>> {
        let call = self.parse(call)?;
        let (result, error) = detach(py, || {
            let output = self.lock().execute(&call, safety_acknowledged);
            (output.to_json(), output.error)
        })?;
        let d = PyDict::new(py);
        d.set_item("result", to_py(py, &result)?)?;
        d.set_item("error", error)?;
        Ok(d)
    }

    /// Execute a whole turn's calls in order, stopping at the first failure and answering the
    /// rest as skipped. For Anthropic, a fresh screenshot is attached to the last result when
    /// the turn did not end with one. Calls with safety checks are declined.
    fn execute_batch<'py>(&self, py: Python<'py>, calls: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
        let calls = calls.try_iter()?.map(|c| self.parse(&c?)).collect::<PyResult<Vec<_>>>()?;
        let outputs: Vec<Value> =
            detach(py, || self.lock().execute_batch(&calls).iter().map(|o| o.to_json()).collect())?;
        PyList::new(py, outputs.iter().map(|o| to_py(py, o)).collect::<PyResult<Vec<_>>>()?)
    }

    /// The `tools` entry to put in the request for this provider. For Anthropic it follows
    /// `model` (the GA toolset for current models; legacy versions need the screenshot size,
    /// which costs one capture to learn). `zoom` enables Anthropic's zoom action.
    #[pyo3(signature = (*, zoom=false))]
    fn tool_definition<'py>(&self, py: Python<'py>, zoom: bool) -> PyResult<Bound<'py, PyAny>> {
        let value = match self.provider {
            Provider::Anthropic => {
                let version = anthropic::ComputerToolVersion::for_model(
                    self.model.as_deref().unwrap_or(anthropic::DEFAULT_MODEL),
                );
                let size = match version {
                    anthropic::ComputerToolVersion::Toolset20260801 => cu_agent::ImageSize::new(0, 0),
                    _ => detach(py, || self.lock().coord_map()).or_raise()?.space,
                };
                serde_json::to_value(anthropic::ToolDefinition::computer(version, size, zoom))
                    .unwrap_or(Value::Null)
            }
            Provider::OpenAi => json!({"type": "computer"}),
            Provider::Gemini => {
                serde_json::to_value(gemini::ComputerUseTool::new(gemini::Environment::Desktop))
                    .unwrap_or(Value::Null)
            }
        };
        to_py(py, &value)
    }

    /// The `anthropic-beta` header value the tool version needs, or `None`.
    #[getter]
    fn beta_header(&self) -> Option<&'static str> {
        match self.provider {
            Provider::Anthropic => anthropic::ComputerToolVersion::for_model(
                self.model.as_deref().unwrap_or(anthropic::DEFAULT_MODEL),
            )
            .beta_header(),
            _ => None,
        }
    }

    /// The current mapping from model coordinates to global points:
    /// `{"bounds": (x, y, w, h), "image_size": (w, h)}`. Captures once if no screenshot has
    /// been returned yet.
    fn coordinate_space<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let map = detach(py, || self.lock().coord_map()).or_raise()?;
        let d = PyDict::new(py);
        d.set_item("bounds", (map.bounds.x, map.bounds.y, map.bounds.width, map.bounds.height))?;
        d.set_item("image_size", (map.space.width, map.space.height))?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("<ToolExecutor provider={}>", self.provider())
    }
}
