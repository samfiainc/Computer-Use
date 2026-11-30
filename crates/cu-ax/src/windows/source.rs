//! The walker's [`Source`] over UI Automation.
//!
//! Elements arrive with every property already cached, so reading one is in-process work;
//! what costs a cross-process round trip is listing children:
//!
//! * [`Kids::Subtree`]: one `BuildUpdatedCache` with `TreeScope_Subtree` fetches the element's
//!   whole control-view subtree with every property — the entire window in one round trip.
//!   Its descendants are then [`Kids::Cached`] and cost nothing more.
//! * [`Kids::Fetch`]: one `BuildUpdatedCache` with `TreeScope_Children` per expanded element,
//!   so depth / node limits and culling stop reading early (used for small budgets and for
//!   applications whose trees are too large to fetch whole).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ::windows::Win32::UI::Accessibility::IUIAutomationElement;
use cu_core::{Element, Pid, Result};

use super::com::{self, Agile, Uia};
use super::AxBackend;
use crate::uia::{self, control, Context, Monitor};
use crate::walk::{Child, FetchContext, Fetched, Source};
use crate::{id, ActionMode};

/// [`Child::hint`]: the element's parent is a menu bar.
pub const HINT_MENU_BAR: u8 = 1;

/// How an element's children are obtained.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kids {
    /// They are in the element's cache (its subtree was fetched with it).
    Cached,
    /// Ask for the children, one round trip.
    Fetch,
    /// Ask for the whole subtree, one round trip; descendants are then `Cached`.
    Subtree,
}

/// A walker handle.
#[derive(Clone)]
pub enum Node {
    /// The application: a synthetic `AXApplication` element whose children are the process's
    /// top-level windows (UI Automation has no application element).
    App {
        pid: Pid,
        kids: Kids,
    },
    Element {
        element: Agile<IUIAutomationElement>,
        kids: Kids,
    },
}

pub struct UiaSource<'a> {
    pub backend: &'a AxBackend,
    pub uia: &'a Uia,
    pub pid: Pid,
    pub app_name: String,
    pub monitors: Vec<Monitor>,
    /// The foreground window (raw `HWND`), read first by a prioritised walk.
    pub foreground: isize,
    /// Elements listed by the provider during this walk.
    pub listed: AtomicUsize,
}

impl UiaSource<'_> {
    fn timeout(&self) -> Duration {
        self.backend.config.messaging_timeout
    }

    fn cap(&self) -> usize {
        match self.backend.config.max_children {
            0 => usize::MAX,
            n => n,
        }
    }

    fn children(
        &self,
        elements: Vec<IUIAutomationElement>,
        kids: Kids,
        hint: u8,
    ) -> (Vec<Child<Node>>, bool) {
        self.listed.fetch_add(elements.len(), Ordering::Relaxed);
        let cap = self.cap();
        let partial = elements.len() > cap;
        let children = elements
            .into_iter()
            .take(cap)
            .enumerate()
            .map(|(i, element)| Child {
                handle: Node::Element { element: Agile(element), kids },
                index: Some(i as u32),
                hint,
            })
            .collect();
        (children, partial)
    }

    /// The element for a cached UIA element (no id, no children).
    pub fn element_of(&self, props: &uia::UiaProps, context: Context) -> Element {
        let monitors = &self.monitors;
        let config = &self.backend.config;
        let mut e =
            props.to_element(context, |r| uia::to_logical_rect(monitors, r), false, config.max_value_chars);
        if config.actions != ActionMode::None {
            let (role, _) = uia::role_for(props, context);
            if config.actions.wants(role) {
                e.actions = uia::actions_for(props).into_iter().map(str::to_owned).collect();
            }
        }
        e
    }
}

impl Source for UiaSource<'_> {
    type Handle = Node;

    fn fetch(&self, handle: &Node, remaining: Option<Duration>) -> Result<Fetched<Node>> {
        self.fetch_with(handle, &FetchContext { remaining, ..FetchContext::default() })
    }

    fn fetch_with(&self, handle: &Node, context: &FetchContext) -> Result<Fetched<Node>> {
        com::ensure_mta();
        let what = "read element";
        match handle {
            Node::App { pid, kids } => {
                let mut app = Element::new("AXApplication");
                app.title = (!self.app_name.is_empty()).then(|| self.app_name.clone());
                if context.skip_children {
                    return Ok(Fetched::new(app, Vec::new()));
                }
                let (request, child_kids) = match kids {
                    Kids::Subtree | Kids::Cached => (&self.uia.subtree, Kids::Cached),
                    Kids::Fetch => (&self.uia.element, Kids::Fetch),
                };
                let windows =
                    self.uia.windows_of(*pid, request).map_err(|e| com::error(&e, what, self.timeout()))?;
                let (children, partial) = self.children(windows, child_kids, 0);
                Ok(Fetched { partial, ..Fetched::new(app, children) })
            }
            Node::Element { element, kids } => {
                let props = com::props(element);
                let ctx = if context.hint == HINT_MENU_BAR { Context::MenuBar } else { Context::Normal };
                let out = self.element_of(&props, ctx);
                let hint = if props.control_type == control::MENU_BAR { HINT_MENU_BAR } else { 0 };
                let (children, partial) = if context.skip_children {
                    (Vec::new(), false)
                } else {
                    match kids {
                        Kids::Cached => self.children(com::cached_children(element), Kids::Cached, hint),
                        Kids::Fetch | Kids::Subtree => {
                            let (request, child_kids) = if *kids == Kids::Fetch {
                                (&self.uia.children, Kids::Fetch)
                            } else {
                                (&self.uia.subtree, Kids::Cached)
                            };
                            // SAFETY: plain COM call on live interfaces.
                            let updated = unsafe { element.BuildUpdatedCache(request) }
                                .map_err(|e| com::error(&e, what, self.timeout()))?;
                            self.children(com::cached_children(&updated), child_kids, hint)
                        }
                    }
                };
                Ok(Fetched { hidden: props.offscreen, partial, ..Fetched::new(out, children) })
            }
        }
    }

    fn finish(&self, handle: &Node, element: &mut Element, path: Option<&str>) {
        element.id = Some(match handle {
            Node::App { pid, .. } => {
                id::encode(*pid, None, Some((id::role_hash(&element.role), path.unwrap_or(""))))
            }
            Node::Element { element: e, .. } => {
                let pid = match com::process_id(e) {
                    0 => self.pid,
                    p => p,
                };
                self.backend.mint_id(pid, e, &element.role, path)
            }
        });
    }

    fn rank(&self, handle: &Node) -> u8 {
        match handle {
            Node::Element { element, .. }
                if self.foreground != 0 && com::native_window(element) == self.foreground =>
            {
                0
            }
            _ => 1,
        }
    }
}
