//! The walker's [`Source`] over `AXUIElement`: which request each element gets, how its
//! children are chosen, and what is filled in once the walker has decided to keep it.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use cu_core::{Element, Error, Pid, Result};
use objc2_core_foundation::CFArray;

use super::attrs::{self, decode_into, names, requests, Geometry, Request};
use super::sys::{self, AxElement};
use super::{lock, AxBackend};
use crate::config::{AttributeProfile, RoleClass};
use crate::cull;
use crate::error::code;
use crate::walk::{Child, FetchContext, Fetched, Source};

/// [`Child::hint`]: the element may have an enormous child list, so its children are read
/// separately from its attributes, a bounded number at a time.
pub const HINT_CAREFUL: u8 = 1;

/// Child counts above this make a list "large": it is never read in full when only visible
/// elements are wanted, and capped by `AxConfig::max_children` otherwise.
pub const LARGE: usize = 512;

pub struct AxSource<'a> {
    pub backend: &'a AxBackend,
    pub pid: Pid,
    pub visible_only: bool,
    /// The application's focused and main windows, when the walk is prioritised.
    pub focus_window: Option<AxElement>,
    pub main_window: Option<AxElement>,
    /// How frames are asked for, and what this walk has learnt about that.
    pub geometry: Geometry,
    pub frames: FrameStats,
}

/// How often `AXFrame` answered and how often position and size had to be asked for instead.
#[derive(Default)]
pub struct FrameStats {
    pub answered: AtomicBool,
    pub fallbacks: AtomicU32,
}

impl FrameStats {
    /// The application does not support `AXFrame`: it never answered, and position and size
    /// did, repeatedly.
    pub fn unsupported(&self) -> bool {
        !self.answered.load(Ordering::Relaxed) && self.fallbacks.load(Ordering::Relaxed) >= 3
    }
}

/// The first children of an element and whether there are more than [`LARGE`] of them.
struct Listing {
    children: Vec<AxElement>,
    large: bool,
}

impl AxSource<'_> {
    fn read(
        &self,
        handle: &AxElement,
        request: &Request,
        timeout: Duration,
    ) -> Result<objc2_core_foundation::CFRetained<CFArray>> {
        handle.copy_multiple(request.names()).map_err(|c| match self.backend.error(c, "read element") {
            Error::Timeout(_, what) => Error::Timeout(timeout, what),
            e => e,
        })
    }

    /// Read at most `LARGE + 1` children, so an enormous list costs no more than a large one.
    fn first_children(&self, handle: &AxElement) -> Listing {
        match handle.copy_values(&names().children, 0, LARGE + 1) {
            Ok(values) => {
                let children: Vec<AxElement> = sys::items(&values).filter_map(AxElement::from_cf).collect();
                Listing { large: children.len() > LARGE, children }
            }
            Err(code::NO_VALUE | code::ATTRIBUTE_UNSUPPORTED) => {
                Listing { children: Vec::new(), large: false }
            }
            // The ranged call is rarely exercised by applications; fall back to the plain one.
            Err(_) => {
                let children = handle
                    .copy_attribute(&names().children)
                    .ok()
                    .and_then(|v| sys::elements(&v))
                    .unwrap_or_default();
                Listing { large: children.len() > LARGE, children }
            }
        }
    }

    /// The children to descend into for an element with more than [`LARGE`] of them, of which
    /// `first` are the leading `LARGE + 1` (or all of them, if they were read in one go).
    /// Returns the children and whether some were left out.
    fn children_of_large(
        &self,
        handle: &AxElement,
        role: &str,
        first: Vec<AxElement>,
    ) -> (Vec<Child<AxElement>>, bool) {
        let cap = match self.backend.config.max_children {
            0 => usize::MAX,
            n => n,
        };
        // Ask only for what is on screen. `AXRows` is deliberately not requested: for a table
        // with a hundred thousand rows it is as expensive as `AXChildren`.
        let visible = (self.visible_only && cull::reports_visible_subset(role))
            .then(|| handle.copy_multiple(names().visible_of_large.as_ref()).ok())
            .flatten();
        let part = |index| visible.as_deref().and_then(|values| attrs::element_list(values, index));
        let (visible_children, visible_rows) = (part(0), part(1));
        let header = visible.as_deref().and_then(|values| attrs::element_at(values, 2));
        let reported = visible_children.as_ref().is_some_and(|v| !v.is_empty())
            || visible_rows.as_ref().is_some_and(|v| !v.is_empty());

        // Without a visible subset, read up to the cap (one ranged request).
        let mut leading = first;
        let mut more = false;
        if !reported {
            if cap == usize::MAX {
                if let Some(all) =
                    handle.copy_attribute(&names().children).ok().and_then(|v| sys::elements(&v))
                {
                    leading = all;
                }
            } else if cap > leading.len() {
                if let Ok(values) = handle.copy_values(&names().children, 0, cap + 1) {
                    leading = sys::items(&values).filter_map(AxElement::from_cf).collect();
                }
            }
            more = leading.len() > cap;
        }
        let (chosen, cut) =
            cull::select_from_large(leading, more, visible_children, visible_rows, header, cap);
        // Anything in a list this long may itself be long (a column next to its rows); rows
        // that came from the visible subset are known not to be.
        let hint = if reported { 0 } else { HINT_CAREFUL };
        (chosen.into_iter().map(|(handle, index)| Child { hint, ..Child::new(handle, index) }).collect(), cut)
    }

    /// After a read that asked for `AXFrame`: note that it answered, or ask for position and
    /// size instead (some elements, and some whole applications, only have those).
    fn settle_frame(&self, handle: &AxElement, element: &mut Element) {
        if self.geometry != Geometry::Frame {
            return;
        }
        if element.frame.is_some() {
            if !self.frames.answered.load(Ordering::Relaxed) {
                self.frames.answered.store(true, Ordering::Relaxed);
            }
        } else if element.role != "AXApplication" {
            element.frame = self.backend.frame_of(handle);
            if element.frame.is_some() {
                self.frames.fallbacks.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn flag(&self, handle: &AxElement, name: &objc2_core_foundation::CFString) -> Option<bool> {
        handle.copy_attribute(name).ok().and_then(|v| sys::decode(&v)).and_then(|v| v.as_bool())
    }
}

impl Source for AxSource<'_> {
    type Handle = AxElement;

    // Real applications do hand out trees with loops: AppKit itself lists the application
    // element as its own child when none of the process's windows are on the active Space
    // (or the screen is locked).
    const DETECTS_CYCLES: bool = true;

    fn same_element(&self, a: &AxElement, b: &AxElement) -> bool {
        a == b
    }

    fn fetch(&self, handle: &AxElement, remaining: Option<Duration>) -> Result<Fetched<AxElement>> {
        self.fetch_with(handle, &FetchContext { remaining, ..FetchContext::default() })
    }

    fn fetch_with(&self, handle: &AxElement, context: &FetchContext) -> Result<Fetched<AxElement>> {
        let config = &self.backend.config;
        // Never wait on one element longer than the walk has left.
        let timeout = context.remaining.map_or(config.messaging_timeout, |r| r.min(config.messaging_timeout));
        handle.set_messaging_timeout(timeout.max(Duration::from_millis(5)).as_secs_f32());

        // "Careful" elements have their children listed separately, a bounded number at a
        // time; when the children are not wanted at all they are simply not asked for.
        let careful = context.hint & HINT_CAREFUL != 0 || context.skip_children;
        let reqs = requests(self.geometry);
        // With tailored attributes, an element seen before is asked only for what its kind has.
        let assumed = (!context.structure_only && config.attributes == AttributeProfile::Tailored)
            .then(|| RoleClass::from_tag(lock(&self.backend.registry).tag_of(handle)))
            .flatten();
        let mut request = if context.structure_only {
            reqs.structure.pick(!careful)
        } else {
            reqs.node_for(assumed).pick(!careful)
        };
        let mut element = Element::new("");
        let values = self.read(handle, request, timeout)?;
        let mut listed = decode_into(request, &values, &mut element, config.max_value_chars);
        if assumed.is_some_and(|class| RoleClass::of(&element.role) != class) {
            // It is a different kind of element now: read everything after all.
            request = reqs.node.pick(!careful);
            element = Element::new("");
            let values = self.read(handle, request, timeout)?;
            listed = decode_into(request, &values, &mut element, config.max_value_chars);
        }
        self.settle_frame(handle, &mut element);

        let mut hidden = false;
        let mut partial = false;
        let children: Vec<Child<AxElement>> = if context.skip_children {
            if self.visible_only && element.role == "AXWindow" {
                hidden = self.flag(handle, &names().minimized) == Some(true);
            }
            Vec::new()
        } else if self.visible_only
            && element.role == "AXMenuBarItem"
            && !config.closed_menus
            && !(if request.attrs().contains(&attrs::Attr::Selected) {
                element.selected
            } else {
                self.flag(handle, &names().selected) == Some(true)
            })
        {
            // A menu that is not open: its items exist but nobody can see them.
            Vec::new()
        } else {
            if self.visible_only && element.role == "AXWindow" {
                hidden = self.flag(handle, &names().minimized) == Some(true);
            }
            let listing = if careful {
                self.first_children(handle)
            } else {
                let children = listed.unwrap_or_default();
                Listing { large: children.len() > LARGE, children }
            };
            if listing.large {
                let (children, cut) = self.children_of_large(handle, &element.role, listing.children);
                partial = cut;
                children
            } else {
                let all = listing.children;
                // Children of a scroll area are where the enormous lists live.
                let hint = if element.role == "AXScrollArea" { HINT_CAREFUL } else { 0 };
                // Collections can say which children are on screen; one more round trip for
                // them saves reading every off-screen row.
                let subset = (self.visible_only
                    && !hidden
                    && !all.is_empty()
                    && cull::reports_visible_subset(&element.role))
                .then(|| handle.copy_multiple(names().visible_subset.as_ref()).ok())
                .flatten();
                match subset {
                    Some(values) => {
                        let part = |index| attrs::element_list(&values, index);
                        cull::select_children(all, part(0), part(1), part(2))
                            .into_iter()
                            .map(|(handle, index)| Child { hint, ..Child::new(handle, index) })
                            .collect()
                    }
                    None => all
                        .into_iter()
                        .enumerate()
                        .map(|(i, handle)| Child { hint, ..Child::new(handle, Some(i as u32)) })
                        .collect(),
                }
            }
        };
        let mut children = children;
        if config.menu_extras && element.role == "AXApplication" {
            // Status items hang off a separate attribute, not `AXChildren`.
            let extras = handle.copy_attribute(&names().extras_menu_bar).ok();
            if let Some(extras) = extras.as_deref().and_then(AxElement::from_cf) {
                children.push(Child::new(extras, None));
            }
        }
        Ok(Fetched {
            hidden,
            partial,
            needs_details: context.structure_only,
            ..Fetched::new(element, children)
        })
    }

    fn complete(&self, handle: &AxElement, element: &mut Element, remaining: Option<Duration>) -> Result<()> {
        let config = &self.backend.config;
        let timeout = remaining.map_or(config.messaging_timeout, |r| r.min(config.messaging_timeout));
        handle.set_messaging_timeout(timeout.max(Duration::from_millis(5)).as_secs_f32());
        let class = (config.attributes == AttributeProfile::Tailored).then(|| RoleClass::of(&element.role));
        let request = requests(self.geometry).details_for(class);
        let values = self.read(handle, request, timeout)?;
        decode_into(request, &values, element, config.max_value_chars);
        Ok(())
    }

    fn finish(&self, handle: &AxElement, element: &mut Element, path: Option<&str>) {
        // Mint first: remembered actions live in the element's registry entry.
        element.id = Some(self.backend.mint_id(self.pid, handle, &element.role, path));
        if self.backend.config.actions.wants(&element.role) {
            element.actions =
                self.backend.actions_of(handle, &element.role, self.backend.config.action_max_age);
        }
    }

    fn rank(&self, handle: &AxElement) -> u8 {
        if self.focus_window.as_ref() == Some(handle) {
            0
        } else if self.main_window.as_ref() == Some(handle) {
            1
        } else {
            2
        }
    }
}
