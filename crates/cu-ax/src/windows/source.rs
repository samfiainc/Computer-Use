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
//! * [`Kids::Classic`]: a window whose children are plain child windows: they are listed
//!   from Win32 and classic controls are built without UI Automation (see
//!   [`classic`](super::classic)); they become [`Node::Win32`] leaves.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ::windows::Win32::Foundation::{HWND, POINT};
use ::windows::Win32::UI::Accessibility::IUIAutomationElement;
use cu_core::{Element, Error, Pid, Result};

use super::classic;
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
    /// The element is a window whose children are its child windows: list them from Win32
    /// (falling back to `Subtree` when the window turns out not to qualify).
    Classic,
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
    /// A classic control built from Win32 alone: no UI Automation element was read for it.
    Win32 {
        hwnd: isize,
        props: Arc<uia::UiaProps>,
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
    /// Read classic windows' children from Win32 ([`Kids::Classic`]).
    pub classic: bool,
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
        self.nodes(
            elements.into_iter().map(|element| Node::Element { element: Agile(element), kids }).collect(),
            hint,
        )
    }

    fn nodes(&self, nodes: Vec<Node>, hint: u8) -> (Vec<Child<Node>>, bool) {
        self.listed.fetch_add(nodes.len(), Ordering::Relaxed);
        let cap = self.cap();
        let partial = nodes.len() > cap;
        let children = nodes
            .into_iter()
            .take(cap)
            .enumerate()
            .map(|(i, handle)| Child { handle, index: Some(i as u32), hint })
            .collect();
        (children, partial)
    }

    /// Whether a top-level window's children are read the classic way.
    pub fn classic_window(&self, hwnd: HWND) -> bool {
        self.classic && classic::container(&classic::Window::of(hwnd), true, self.timeout()).is_some()
    }

    /// The children of a window read the classic way (see [`classic`]), or `None` when it does
    /// not qualify after all and UI Automation must list them.
    fn classic_children(&self, element: &IUIAutomationElement) -> Result<Option<Vec<Node>>> {
        let hwnd = HWND(com::native_window(element) as *mut std::ffi::c_void);
        if hwnd.0.is_null() {
            return Ok(None);
        }
        let window = classic::Window::of(hwnd);
        let top_level = window.style & uia::classic::WS_CHILD == 0;
        // A nested window was judged with its parent (which repays its round trips).
        let qualifies = if top_level {
            classic::container(&window, true, self.timeout())
        } else {
            classic::nested(&window, self.timeout())
        };
        let Some(non_client) = qualifies else { return Ok(None) };
        // The non-client elements first: if they cannot be hit-tested, nothing is wasted.
        let mut trailing = Vec::new();
        if non_client.title_bar {
            let Some(bar) = self.hit(hwnd, classic::title_bar_point(hwnd), uia::control::TITLE_BAR)? else {
                return Ok(None);
            };
            trailing.push(bar);
        }
        if non_client.menu_bar {
            let Some(bar) = self.hit(hwnd, classic::menu_bar_point(hwnd), uia::control::MENU_BAR)? else {
                return Ok(None);
            };
            trailing.push(bar);
        }
        let focus = classic::focus();
        let mut nodes = Vec::new();
        for child in classic::children(hwnd) {
            let child = classic::Window::of(child);
            if child.style & uia::classic::WS_VISIBLE == 0 {
                continue;
            }
            let Some(plan) = classic::child_plan(&child, self.timeout(), 1) else { return Ok(None) };
            if plan == classic::ChildPlan::Leaf {
                if let Some(props) = classic::leaf(&child, self.pid, focus, self.timeout()) {
                    nodes.push(Node::Win32 { hwnd: child.hwnd.0 as isize, props: Arc::new(props) });
                    continue;
                }
            }
            let nested = plan == classic::ChildPlan::Nested;
            let request = if nested { &self.uia.classic_element } else { &self.uia.classic_subtree };
            // SAFETY: plain COM call on live interfaces; a window gone meanwhile is an error.
            let read = unsafe { self.uia.automation.ElementFromHandleBuildCache(child.hwnd, request) };
            let element = match read {
                Ok(element) => element,
                Err(e) => match com::error(&e, "read window", self.timeout()) {
                    e @ Error::Timeout(..) => return Err(e),
                    _ => return Ok(None),
                },
            };
            if !com::is_control_element(&element) {
                return Ok(None);
            }
            let kids = if nested { Kids::Classic } else { Kids::Cached };
            nodes.push(Node::Element { element: Agile(element), kids });
        }
        nodes.extend(trailing);
        Ok(Some(nodes))
    }

    /// A non-client element of `hwnd` of control type `wanted`, with its subtree: the element
    /// at `point` or its parent (a menu bar is hit through its first item).
    fn hit(&self, hwnd: HWND, point: Option<POINT>, wanted: i32) -> Result<Option<Node>> {
        let Some(point) = point else { return Ok(None) };
        let request = &self.uia.classic_subtree;
        // SAFETY: plain COM calls on live interfaces.
        let hit = unsafe { self.uia.automation.ElementFromPointBuildCache(point, request) };
        let mut element = match hit {
            Ok(e) => e,
            Err(e) => {
                return match com::error(&e, "hit-test", self.timeout()) {
                    e @ Error::Timeout(..) => Err(e),
                    _ => Ok(None),
                }
            }
        };
        if com::control_type(&element) != wanted {
            // SAFETY: as above.
            match unsafe { self.uia.walker.GetParentElementBuildCache(&element, request) } {
                Ok(parent) => element = parent,
                Err(_) => return Ok(None),
            }
        }
        let rid = com::runtime_id(&element);
        let ours = rid.len() > 2 && rid[0] == 42 && rid[1] == hwnd.0 as isize as i32;
        if com::control_type(&element) != wanted || !ours || com::native_window(&element) != 0 {
            return Ok(None);
        }
        Ok(Some(Node::Element { element: Agile(element), kids: Kids::Cached }))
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
                // Classic windows must not be read whole: ask for the windows alone then.
                let classic: Vec<isize> = if self.classic {
                    super::sys::top_level_state(*pid)
                        .into_iter()
                        .map(|w| w.hwnd())
                        .filter(|&h| self.classic_window(HWND(h as *mut std::ffi::c_void)))
                        .collect()
                } else {
                    Vec::new()
                };
                let (request, child_kids) = match kids {
                    Kids::Fetch => (&self.uia.element, Kids::Fetch),
                    _ if !classic.is_empty() => (&self.uia.classic_element, Kids::Subtree),
                    _ => (&self.uia.subtree, Kids::Cached),
                };
                let windows =
                    self.uia.windows_of(*pid, request).map_err(|e| com::error(&e, what, self.timeout()))?;
                let nodes = windows
                    .into_iter()
                    .map(|element| {
                        let kids = if classic.contains(&com::native_window(&element)) {
                            Kids::Classic
                        } else {
                            child_kids
                        };
                        Node::Element { element: Agile(element), kids }
                    })
                    .collect();
                let (children, partial) = self.nodes(nodes, 0);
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
                    let classic = match kids {
                        Kids::Classic => self.classic_children(element)?,
                        _ => None,
                    };
                    match kids {
                        _ if classic.is_some() => self.nodes(classic.unwrap_or_default(), hint),
                        Kids::Cached => self.children(com::cached_children(element), Kids::Cached, hint),
                        Kids::Fetch | Kids::Subtree | Kids::Classic => {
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
            Node::Win32 { props, .. } => {
                self.backend.win32_built.fetch_add(1, Ordering::Relaxed);
                let out = self.element_of(props, Context::Normal);
                Ok(Fetched { hidden: props.offscreen, ..Fetched::new(out, Vec::new()) })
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
            Node::Win32 { hwnd, .. } => self.backend.mint_hwnd(self.pid, *hwnd, &element.role, path),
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
