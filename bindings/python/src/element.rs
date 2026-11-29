//! `Tree` and `Element`: lazy Python views over an accessibility snapshot.
//!
//! A snapshot is shared (`Arc`) by every view into it; an `Element` is the snapshot plus an index
//! path, so creating one costs a small `Vec` and attributes are read on access.

use std::sync::Arc;

use cu_core::{Backend, ElementId, Modifiers, MouseButton};
use cu_query::{ElementPath, QueryError};
use pyo3::prelude::*;

use crate::convert::{button_from, rect_tuple, to_py, RectTuple};
use crate::errors::{invalid, OrRaise};
use crate::gil::detach;

type Snapshot = Arc<cu_core::Tree>;

/// An accessibility tree snapshot of one application.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Tree {
    snapshot: Snapshot,
    backend: Backend,
}

/// One UI element in a snapshot.
///
/// Attributes reflect the moment the snapshot was taken; call `refresh()` to re-read the live
/// element. Actions (`press`, `set_value`, `focus`, `click`) go to the computer the snapshot
/// came from.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Element {
    snapshot: Snapshot,
    path: Vec<usize>,
    backend: Backend,
}

impl Tree {
    pub fn new(tree: cu_core::Tree, backend: Backend) -> Self {
        Self { snapshot: Arc::new(tree), backend }
    }

    pub fn root_element(&self) -> Element {
        Element { snapshot: self.snapshot.clone(), path: Vec::new(), backend: self.backend.clone() }
    }
}

impl Element {
    /// Wrap a lone element (from `element_at`, `focused_element`, `refresh`).
    pub fn detached(element: cu_core::Element, backend: Backend) -> Self {
        let tree = cu_core::Tree { pid: 0, app_name: String::new(), root: element, truncated: false };
        Self { snapshot: Arc::new(tree), path: Vec::new(), backend }
    }

    pub fn get(&self) -> &cu_core::Element {
        let mut e = &self.snapshot.root;
        for &i in &self.path {
            e = &e.children[i];
        }
        e
    }

    fn child(&self, rel: &[usize]) -> Element {
        let mut path = Vec::with_capacity(self.path.len() + rel.len());
        path.extend_from_slice(&self.path);
        path.extend_from_slice(rel);
        Element { snapshot: self.snapshot.clone(), path, backend: self.backend.clone() }
    }

    fn handle(&self) -> PyResult<ElementId> {
        self.get()
            .id
            .clone()
            .ok_or_else(|| invalid(format!("{} has no accessibility handle", self.describe())))
    }

    fn describe(&self) -> String {
        let e = self.get();
        match e.label() {
            Some(l) => format!("{} {:?}", e.role, l),
            None => e.role.clone(),
        }
    }

    /// Run `f` over this element's subtree with the GIL released; returns relative paths.
    fn query<T: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&cu_core::Element) -> Result<T, QueryError> + Send,
    ) -> PyResult<T> {
        let snapshot = self.snapshot.clone();
        let path = self.path.clone();
        detach(py, move || {
            let mut e = &snapshot.root;
            for &i in &path {
                e = &e.children[i];
            }
            f(e).map_err(cu_core::Error::from)
        })
        .or_raise()
    }

    pub fn find_all_paths(&self, py: Python<'_>, selector: &str) -> PyResult<Vec<Element>> {
        let paths = self.query(py, |root| {
            Ok(cu_query::select_all(root, selector)?.into_iter().map(|m| m.path.0).collect::<Vec<_>>())
        })?;
        Ok(paths.iter().map(|p| self.child(p)).collect())
    }

    pub fn find_one_path(&self, py: Python<'_>, selector: &str) -> PyResult<Element> {
        let path = self.query(py, |root| Ok(cu_query::select_one(root, selector)?.path.0))?;
        Ok(self.child(&path))
    }

    pub fn find_first_path(&self, py: Python<'_>, selector: &str) -> PyResult<Option<Element>> {
        let path = self.query(py, |root| Ok(cu_query::select_first(root, selector)?.map(|m| m.path.0)))?;
        Ok(path.map(|p| self.child(&p)))
    }

    pub fn find_best_paths(
        &self,
        py: Python<'_>,
        query: &str,
        limit: usize,
    ) -> PyResult<Vec<(Element, f32)>> {
        let options = cu_query::FuzzyOptions { limit, ..Default::default() };
        let found = self.query(py, |root| {
            Ok(cu_query::find_best_with(root, query, &options)
                .into_iter()
                .map(|c| (c.path.0, c.score))
                .collect::<Vec<_>>())
        })?;
        Ok(found.into_iter().map(|(p, s)| (self.child(&p), s)).collect())
    }

    fn walk_into(&self, out: &mut Vec<Element>) {
        // Iterative pre-order walk, building paths as we go.
        let mut stack: Vec<Vec<usize>> = vec![Vec::new()];
        while let Some(rel) = stack.pop() {
            let el = self.child(&rel);
            let n = el.get().children.len();
            for i in (0..n).rev() {
                let mut p = rel.clone();
                p.push(i);
                stack.push(p);
            }
            out.push(el);
        }
    }
}

#[pymethods]
impl Tree {
    /// Process id of the application.
    #[getter]
    fn pid(&self) -> i32 {
        self.snapshot.pid
    }

    /// Application name.
    #[getter]
    fn app_name(&self) -> &str {
        &self.snapshot.app_name
    }

    /// True when a depth, node or time limit cut the walk short.
    #[getter]
    fn truncated(&self) -> bool {
        self.snapshot.truncated
    }

    /// The root element (usually the `AXApplication`).
    #[getter(root)]
    fn root_py(&self) -> Element {
        self.root_element()
    }

    /// Every element matching a cu-query selector, in document order.
    fn find(&self, py: Python<'_>, selector: &str) -> PyResult<Vec<Element>> {
        self.root_element().find_all_paths(py, selector)
    }

    /// The only element matching `selector`. Raises `NotFoundError` if none matches and
    /// `InvalidArgumentError` if several do (the message lists them with unique selectors).
    fn find_one(&self, py: Python<'_>, selector: &str) -> PyResult<Element> {
        self.root_element().find_one_path(py, selector)
    }

    /// The first element matching `selector`, or `None`.
    fn find_first(&self, py: Python<'_>, selector: &str) -> PyResult<Option<Element>> {
        self.root_element().find_first_path(py, selector)
    }

    /// Rank elements against a loose description such as `"save button"`, best first, as
    /// `(element, score)` pairs with scores in 0..1.
    #[pyo3(signature = (query, limit=10))]
    fn find_best(&self, py: Python<'_>, query: &str, limit: usize) -> PyResult<Vec<(Element, f32)>> {
        self.root_element().find_best_paths(py, query, limit)
    }

    /// All elements, depth-first pre-order.
    fn walk(&self) -> Vec<Element> {
        let mut out = Vec::new();
        self.root_element().walk_into(&mut out);
        out
    }

    /// The whole snapshot as nested dicts (the toolkit's JSON shape).
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        to_py(py, &*self.snapshot)
    }

    fn __len__(&self) -> usize {
        self.snapshot.root.count()
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let list = pyo3::types::PyList::new(py, self.walk())?;
        Ok(list.try_iter()?.into_any().unbind())
    }

    fn __repr__(&self) -> String {
        format!(
            "<Tree {:?} pid={} elements={}{}>",
            self.snapshot.app_name,
            self.snapshot.pid,
            self.snapshot.root.count(),
            if self.snapshot.truncated { " truncated" } else { "" }
        )
    }
}

#[pymethods]
impl Element {
    /// Opaque accessibility handle, or `None` for elements that cannot be acted on.
    #[getter]
    fn id(&self) -> Option<&str> {
        self.get().id.as_ref().map(|i| i.as_str())
    }

    /// Accessibility role, e.g. `"AXButton"`.
    #[getter]
    fn role(&self) -> &str {
        &self.get().role
    }

    #[getter]
    fn subrole(&self) -> Option<&str> {
        self.get().subrole.as_deref()
    }

    #[getter]
    fn title(&self) -> Option<&str> {
        self.get().title.as_deref()
    }

    #[getter]
    fn value(&self) -> Option<&str> {
        self.get().value.as_deref()
    }

    #[getter]
    fn description(&self) -> Option<&str> {
        self.get().description.as_deref()
    }

    /// Developer-assigned `AXIdentifier`, the most stable attribute to select on.
    #[getter]
    fn identifier(&self) -> Option<&str> {
        self.get().identifier.as_deref()
    }

    /// The best human-readable label: title, then description, then value.
    #[getter]
    fn label(&self) -> Option<&str> {
        self.get().label()
    }

    /// Frame in global points `(x, y, width, height)`, or `None`.
    #[getter]
    fn frame(&self) -> Option<RectTuple> {
        self.get().frame.map(rect_tuple)
    }

    /// Centre of the frame `(x, y)`, or `None`.
    #[getter]
    fn center(&self) -> Option<(f64, f64)> {
        self.get().frame.map(|f| {
            let c = f.center();
            (c.x, c.y)
        })
    }

    #[getter]
    fn enabled(&self) -> bool {
        self.get().enabled
    }

    #[getter]
    fn focused(&self) -> bool {
        self.get().focused
    }

    #[getter]
    fn selected(&self) -> bool {
        self.get().selected
    }

    /// Supported accessibility actions, e.g. `["AXPress"]`.
    #[getter]
    fn actions(&self) -> Vec<String> {
        self.get().actions.clone()
    }

    /// Child elements.
    #[getter]
    fn children(&self) -> Vec<Element> {
        (0..self.get().children.len()).map(|i| self.child(&[i])).collect()
    }

    /// Index path from the snapshot root, e.g. `"/0/1"`.
    #[getter]
    fn path(&self) -> String {
        ElementPath(self.path.clone()).to_string()
    }

    /// A cu-query selector that matches only this element within its snapshot, if one exists.
    fn selector(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let snapshot = self.snapshot.clone();
        let path = ElementPath(self.path.clone());
        detach(py, move || cu_query::selector_for(&*snapshot, &path).map(|s| s.to_string()))
    }

    /// Descendants matching a selector (searching this element's subtree, itself included).
    fn find(&self, py: Python<'_>, selector: &str) -> PyResult<Vec<Element>> {
        self.find_all_paths(py, selector)
    }

    /// The only descendant matching `selector` (see `Tree.find_one`).
    fn find_one(&self, py: Python<'_>, selector: &str) -> PyResult<Element> {
        self.find_one_path(py, selector)
    }

    /// The first descendant matching `selector`, or `None`.
    fn find_first(&self, py: Python<'_>, selector: &str) -> PyResult<Option<Element>> {
        self.find_first_path(py, selector)
    }

    /// Rank descendants against a loose description (see `Tree.find_best`).
    #[pyo3(signature = (query, limit=10))]
    fn find_best(&self, py: Python<'_>, query: &str, limit: usize) -> PyResult<Vec<(Element, f32)>> {
        self.find_best_paths(py, query, limit)
    }

    /// This element and all descendants, depth-first pre-order.
    fn walk(&self) -> Vec<Element> {
        let mut out = Vec::new();
        self.walk_into(&mut out);
        out
    }

    /// Perform an accessibility action (default `AXPress`) without moving the mouse.
    #[pyo3(signature = (action=None))]
    fn press(&self, py: Python<'_>, action: Option<&str>) -> PyResult<()> {
        let id = self.handle()?;
        let action = action.unwrap_or("AXPress");
        let ax = &self.backend.accessibility;
        detach(py, || ax.perform_action(&id, action)).or_raise()
    }

    /// Set the element's value through accessibility (text fields, sliders, ...).
    fn set_value(&self, py: Python<'_>, value: &str) -> PyResult<()> {
        let id = self.handle()?;
        let ax = &self.backend.accessibility;
        detach(py, || ax.set_value(&id, value)).or_raise()
    }

    /// Give the element keyboard focus through accessibility.
    fn focus(&self, py: Python<'_>) -> PyResult<()> {
        let id = self.handle()?;
        let ax = &self.backend.accessibility;
        detach(py, || ax.focus(&id)).or_raise()
    }

    /// Click the centre of the element's frame with synthetic mouse input.
    #[pyo3(signature = (button="left", clicks=1))]
    fn click(&self, py: Python<'_>, button: &str, clicks: u8) -> PyResult<()> {
        let at = self
            .get()
            .frame
            .ok_or_else(|| invalid(format!("{} has no frame to click", self.describe())))?
            .center();
        let button: MouseButton = button_from(button)?;
        let input = &self.backend.input;
        detach(py, || input.click(at, button, clicks.max(1), Modifiers::NONE)).or_raise()
    }

    /// Re-read the live element by handle. Raises `StaleElementError` if it is gone.
    fn refresh(&self, py: Python<'_>) -> PyResult<Element> {
        let id = self.handle()?;
        let ax = &self.backend.accessibility;
        let fresh = detach(py, || ax.element(&id)).or_raise()?;
        Ok(Element::detached(fresh, self.backend.clone()))
    }

    /// This element (and, with `recursive=True`, its subtree) as dicts.
    #[pyo3(signature = (recursive=true))]
    fn to_dict<'py>(&self, py: Python<'py>, recursive: bool) -> PyResult<Bound<'py, PyAny>> {
        let e = self.get();
        if recursive {
            to_py(py, e)
        } else {
            to_py(py, &cu_core::Element { children: Vec::new(), ..e.clone() })
        }
    }

    fn __len__(&self) -> usize {
        self.get().children.len()
    }

    fn __getitem__(&self, index: isize) -> PyResult<Element> {
        let n = self.get().children.len() as isize;
        let i = if index < 0 { index + n } else { index };
        if !(0..n).contains(&i) {
            return Err(pyo3::exceptions::PyIndexError::new_err("child index out of range"));
        }
        Ok(self.child(&[i as usize]))
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other.cast::<Element>().is_ok_and(|o| {
            let o = o.get();
            Arc::ptr_eq(&self.snapshot, &o.snapshot) && self.path == o.path
                || (self.get().id.is_some() && self.get().id == o.get().id)
        })
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        match &self.get().id {
            Some(id) => id.hash(&mut h),
            None => (Arc::as_ptr(&self.snapshot) as usize, &self.path).hash(&mut h),
        }
        h.finish()
    }

    fn __repr__(&self) -> String {
        let e = self.get();
        let mut s = format!("<Element {}", e.role);
        if let Some(l) = e.label() {
            s.push_str(&format!(" {l:?}"));
        }
        if let Some(id) = &e.id {
            s.push_str(&format!(" id={}", id.as_str()));
        }
        s.push('>');
        s
    }
}
