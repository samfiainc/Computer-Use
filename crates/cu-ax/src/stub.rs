//! Non-macOS build: the same public surface, every operation `Error::Unsupported`.

use std::sync::Arc;

use cu_core::{Accessibility, Element, ElementId, Error, Pid, Point, Result, Tree, TreeOptions};

use crate::AxConfig;

fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("the AXUIElement accessibility backend requires macOS".into()))
}

/// Accessibility backend. On this platform every operation returns `Error::Unsupported`.
#[derive(Debug, Default)]
pub struct AxBackend {
    config: AxConfig,
}

/// Guard returned by [`AxBackend::enable_enhanced_ui`]; never constructed on this platform.
#[derive(Debug)]
pub struct EnhancedUi(());

impl EnhancedUi {
    pub fn attribute(&self) -> &'static str {
        ""
    }

    pub fn restores_on_drop(&self) -> bool {
        false
    }
}

impl AxBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: AxConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &AxConfig {
        &self.config
    }

    pub fn tree_shared(&self, _options: &TreeOptions) -> Result<Arc<Tree>> {
        unsupported()
    }

    pub fn enable_enhanced_ui(&self, _pid: Pid) -> Result<EnhancedUi> {
        unsupported()
    }

    pub fn subtree(&self, _root: &ElementId, _options: &TreeOptions) -> Result<Tree> {
        unsupported()
    }

    /// # Safety
    /// Nothing is dereferenced on this platform.
    pub unsafe fn adopt_element(&self, _element: *const std::ffi::c_void) -> Result<ElementId> {
        unsupported()
    }

    pub fn attribute_names(&self, _id: &ElementId) -> Result<Vec<String>> {
        unsupported()
    }

    pub fn profile_attributes(
        &self,
        _id: &ElementId,
        _attributes: &[&str],
        _iterations: u32,
    ) -> Result<Vec<crate::AttributeCost>> {
        unsupported()
    }

    pub fn profile_batch(
        &self,
        _id: &ElementId,
        _attributes: &[&str],
        _iterations: u32,
    ) -> Result<std::time::Duration> {
        unsupported()
    }

    pub fn element_at_in_app(&self, _pid: Pid, _point: Point) -> Result<Element> {
        unsupported()
    }

    pub fn registry_len(&self) -> usize {
        0
    }

    pub fn forget_elements(&self) {}
}

impl Accessibility for AxBackend {
    fn is_trusted(&self) -> bool {
        false
    }

    fn tree(&self, _options: &TreeOptions) -> Result<Tree> {
        unsupported()
    }

    fn element_at(&self, _point: Point) -> Result<Element> {
        unsupported()
    }

    fn focused_element(&self) -> Result<Element> {
        unsupported()
    }

    fn element(&self, _id: &ElementId) -> Result<Element> {
        unsupported()
    }

    fn perform_action(&self, _id: &ElementId, _action: &str) -> Result<()> {
        unsupported()
    }

    fn set_value(&self, _id: &ElementId, _value: &str) -> Result<()> {
        unsupported()
    }

    fn focus(&self, _id: &ElementId) -> Result<()> {
        unsupported()
    }

    /// Ids are plain text, so this works on every platform.
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        crate::id::pid_of(id).map(Some)
    }
}
