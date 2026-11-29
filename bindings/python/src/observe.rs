//! `Observation`: a compact, LLM-ready snapshot with numbered marks.

use std::sync::Arc;

use cu_core::{Backend, Frame};
use cu_observe::{Coords, DeltaRenderOptions, Format, RenderOptions};
use pyo3::prelude::*;

use crate::convert::to_py;
use crate::errors::{invalid, OrRaise};
use crate::gil::detach;
use crate::screenshot::Screenshot;

/// The result of `Computer.observe()`: the focused app, its windows, and the interactive
/// elements ("marks") numbered so an agent can say "click 12".
///
/// `str(obs)` is the default outline text; `obs.text(...)` picks another format or a token
/// budget. Marks are plain dicts (`index`, `role`, `label`, `value`, `frame`, `point`, `id`,
/// ...).
#[pyclass(frozen, module = "computer_use._native")]
pub struct Observation {
    pub obs: Arc<cu_observe::Observation>,
    backend: Backend,
    frame: Option<Frame>,
}

impl Observation {
    pub fn new(obs: cu_observe::Observation, backend: Backend, frame: Option<Frame>) -> Self {
        Self { obs: Arc::new(obs), backend, frame }
    }
}

pub fn format_from(name: &str) -> PyResult<Format> {
    Format::ALL
        .into_iter()
        .find(|f| f.name() == name)
        .ok_or_else(|| invalid(format!("unknown format {name:?} (outline, compact, markdown, json, html)")))
}

fn coords_from(name: &str) -> PyResult<Coords> {
    Ok(match name {
        "none" => Coords::None,
        "point" => Coords::Point,
        "frame" => Coords::Frame,
        other => return Err(invalid(format!("unknown coords {other:?} (none, point, frame)"))),
    })
}

fn render_options(
    format: &str,
    budget: Option<usize>,
    coords: &str,
    extra: Option<&Bound<'_, PyAny>>,
) -> PyResult<RenderOptions> {
    let mut options = RenderOptions::new(format_from(format)?).with_coords(coords_from(coords)?);
    // Token budgets beyond u32 are "unlimited" in practice; clamping keeps the renderer's
    // internal fixed-point arithmetic (budget * 100) far from overflow.
    options.token_budget = budget.map(|b| b.min(u32::MAX as usize));
    let Some(extra) = extra.filter(|e| !e.is_none()) else {
        return Ok(options);
    };
    // A dict of the toolkit's render options: the format's defaults, then the arguments that
    // were given explicitly, then the dict.
    let mut patch = crate::json::json_from(extra)?;
    let Some(map) = patch.as_object_mut() else {
        return Err(invalid("`options` must be a dict of render options"));
    };
    if !map.contains_key("format") {
        map.insert("format".into(), format.into());
    }
    if !map.contains_key("coords") && coords != "none" {
        map.insert("coords".into(), coords.into());
    }
    if !map.contains_key("token_budget") {
        if let Some(budget) = options.token_budget {
            map.insert("token_budget".into(), budget.into());
        }
    }
    cu_bridge::render_options(&patch).or_raise()
}

impl Observation {
    fn require_mark(&self, index: u32) -> PyResult<&cu_observe::Mark> {
        self.obs.mark(index).ok_or_else(|| {
            Python::attach(|py| {
                crate::errors::to_py_err(py, cu_core::Error::NotFound(format!("no mark [{index}]")))
            })
        })
    }

    /// Perform the best "click" for a mark (shared with `Computer.click_mark`).
    pub fn click_mark(&self, py: Python<'_>, index: u32) -> PyResult<()> {
        let mark = self.require_mark(index)?;
        let action = mark
            .click_action()
            .ok_or_else(|| invalid(format!("mark [{index}] ({}) cannot be clicked", mark.describe())))?;
        let backend = &self.backend;
        detach(py, || backend.perform(&action)).or_raise()
    }
}

#[pymethods]
impl Observation {
    /// Render as text. `format`: outline (default), compact, markdown, json, html.
    /// `budget` caps the size in (estimated) tokens; `coords`: none, point, frame. `options`
    /// is a dict of further render options (`max_elements`, `max_label`, `include_text`,
    /// `affordances`, ...; its `format` / `coords` / `token_budget` win over the arguments).
    #[pyo3(signature = (format="outline", *, budget=None, coords="none", options=None))]
    fn text(
        &self,
        py: Python<'_>,
        format: &str,
        budget: Option<usize>,
        coords: &str,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<String> {
        let options = render_options(format, budget, coords, options)?;
        let obs = &self.obs;
        detach(py, || obs.render(&options).text)
    }

    /// Like `text()` but returns `{text, tokens, marks_shown, marks_total, omitted}`.
    #[pyo3(signature = (format="outline", *, budget=None, coords="none", options=None))]
    fn render<'py>(
        &self,
        py: Python<'py>,
        format: &str,
        budget: Option<usize>,
        coords: &str,
        options: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = render_options(format, budget, coords, options)?;
        let obs = &self.obs;
        let rendered = detach(py, || obs.render(&options))?;
        to_py(py, &rendered)
    }

    /// All marks as dicts, in index order.
    #[getter]
    fn marks<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.marks)
    }

    /// The mark with this index as a dict, or `None`.
    fn mark<'py>(&self, py: Python<'py>, index: u32) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.obs.mark(index).map(|m| to_py(py, m)).transpose()
    }

    /// The mark whose label best matches `text` (case-insensitive, fuzzy), or `None`.
    fn find_mark<'py>(&self, py: Python<'py>, text: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        cu_observe::marks::find_by_text(&self.obs.marks, text).map(|m| to_py(py, m)).transpose()
    }

    /// Click mark `index`: an accessibility press when supported (no mouse movement),
    /// otherwise a click at its point, otherwise focus for text inputs.
    fn click(&self, py: Python<'_>, index: u32) -> PyResult<()> {
        self.click_mark(py, index)
    }

    /// The action `click(index)` would perform, as an action dict, or `None`.
    fn click_action<'py>(&self, py: Python<'py>, index: u32) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.require_mark(index)?.click_action().map(|a| to_py(py, &a)).transpose()
    }

    /// Frontmost app summary `{pid, name, bundle_id}`, or `None`.
    #[getter]
    fn app<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.app)
    }

    /// On-screen windows, front to back.
    #[getter]
    fn windows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.windows)
    }

    /// The focused element summary, or `None`.
    #[getter]
    fn focused<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.focused)
    }

    /// Why parts are missing (permissions, errors) and other caveats.
    #[getter]
    fn notes(&self) -> Vec<String> {
        self.obs.notes.clone()
    }

    /// Per-stage timings in microseconds.
    #[getter]
    fn timings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.timings)
    }

    /// Node and mark counts.
    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.stats)
    }

    /// The screenshot taken with the observation (`observe(screenshot=True)`), or `None`.
    #[getter]
    fn screenshot(&self) -> PyResult<Option<Screenshot>> {
        self.frame.clone().map(|f| Screenshot::new(f).or_raise()).transpose()
    }

    /// Mark boxes for a set-of-marks overlay: `{index, rect, label, source}` in points.
    fn overlay<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &self.obs.overlay())
    }

    /// What changed since `previous`, as compact text.
    fn diff(&self, py: Python<'_>, previous: PyRef<'_, Observation>) -> PyResult<String> {
        let (now, prev) = (&self.obs, &previous.obs);
        detach(py, || now.diff(prev).render(&DeltaRenderOptions::default()))
    }

    /// What changed since `previous`, as a dict.
    fn delta<'py>(&self, py: Python<'py>, previous: PyRef<'_, Observation>) -> PyResult<Bound<'py, PyAny>> {
        let (now, prev) = (&self.obs, &previous.obs);
        let delta = detach(py, || now.diff(prev))?;
        to_py(py, &delta)
    }

    /// The whole observation as dicts.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &*self.obs)
    }

    fn __len__(&self) -> usize {
        self.obs.marks.len()
    }

    fn __str__(&self, py: Python<'_>) -> PyResult<String> {
        let obs = &self.obs;
        detach(py, || obs.render(&RenderOptions::default()).text)
    }

    fn __repr__(&self) -> String {
        let app = self.obs.app.as_ref().map(|a| a.name.as_str()).unwrap_or("none");
        format!("<Observation app={app:?} marks={}>", self.obs.marks.len())
    }
}
