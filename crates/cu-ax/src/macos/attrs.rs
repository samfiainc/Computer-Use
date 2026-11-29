//! Attribute requests: which attributes are asked for together, and how a reply is decoded.
//!
//! A [`Request`] is an ordered list of attributes plus the matching CFArray of names, built once
//! per process. Which request is used for an element is the walker's main lever on speed: every
//! attribute in it is something the application has to compute (or refuse) while this side waits.

use std::sync::OnceLock;

use cu_core::{Element, Rect};
use objc2_core_foundation::{CFArray, CFRetained, CFString};

use super::sys::{self, AxElement};
use crate::config::RoleClass;
use crate::value::{truncate_chars, AxValue};

/// One attribute of the batched element read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr {
    Role,
    Subrole,
    Title,
    Value,
    Description,
    Identifier,
    Position,
    Size,
    /// `AXFrame`: position and size in one value, at about half the cost of asking for both.
    Frame,
    Enabled,
    Focused,
    Selected,
    Children,
}

impl Attr {
    pub const fn name(self) -> &'static str {
        match self {
            Attr::Role => "AXRole",
            Attr::Subrole => "AXSubrole",
            Attr::Title => "AXTitle",
            Attr::Value => "AXValue",
            Attr::Description => "AXDescription",
            Attr::Identifier => "AXIdentifier",
            Attr::Position => "AXPosition",
            Attr::Size => "AXSize",
            Attr::Frame => "AXFrame",
            Attr::Enabled => "AXEnabled",
            Attr::Focused => "AXFocused",
            Attr::Selected => "AXSelected",
            Attr::Children => "AXChildren",
        }
    }
}

use Attr::*;

/// Everything an [`Element`] holds, plus its children.
const NODE: &[Attr] = &[
    Role,
    Subrole,
    Title,
    Value,
    Description,
    Identifier,
    Position,
    Size,
    Enabled,
    Focused,
    Selected,
    Children,
];
/// What the walker needs to decide whether to keep an element and where to go next.
const STRUCTURE: &[Attr] = &[Role, Position, Size, Children];
/// What a structural read leaves out.
const DETAILS: &[Attr] = &[Subrole, Title, Value, Description, Identifier, Enabled, Focused, Selected];
const TEXT: &[Attr] = &[Role, Value, Description, Identifier, Position, Size, Children];
const TEXT_DETAILS: &[Attr] = &[Value, Description, Identifier];
const CONTAINER: &[Attr] =
    &[Role, Subrole, Title, Description, Identifier, Position, Size, Selected, Children];
const CONTAINER_DETAILS: &[Attr] = &[Subrole, Title, Description, Identifier, Selected];

/// How an element's frame is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Geometry {
    /// `AXFrame`. Measured in-process against AppKit, position and size together are half the
    /// cost of a full element read and `AXFrame` is half of that; elements that lack it are
    /// asked again for position and size.
    Frame,
    /// `AXPosition` and `AXSize`, for applications that turned out not to support `AXFrame`.
    PositionAndSize,
}

/// An ordered attribute list with its CFArray of names.
pub struct Request {
    attrs: Vec<Attr>,
    names: CFRetained<CFArray<CFString>>,
}

// SAFETY: the array is an immutable CoreFoundation array of constant strings; CF guarantees
// those are safe to read and retain/release from any thread.
unsafe impl Send for Request {}
// SAFETY: as above.
unsafe impl Sync for Request {}

impl Request {
    fn new(attrs: &[Attr], geometry: Geometry) -> Self {
        let attrs: Vec<Attr> = attrs
            .iter()
            .filter_map(|a| match (geometry, a) {
                (Geometry::Frame, Position) => Some(Frame),
                (Geometry::Frame, Size) => None,
                _ => Some(*a),
            })
            .collect();
        let strings: Vec<CFRetained<CFString>> =
            attrs.iter().map(|a| CFString::from_static_str(a.name())).collect();
        let refs: Vec<&CFString> = strings.iter().map(|s| &**s).collect();
        Self { attrs, names: CFArray::from_objects(&refs) }
    }

    pub fn names(&self) -> &CFArray {
        self.names.as_ref()
    }

    pub fn attrs(&self) -> &[Attr] {
        &self.attrs
    }

    /// Whether this request asks for everything an [`Element`] holds.
    #[cfg(test)]
    pub fn is_complete(&self) -> bool {
        DETAILS.iter().all(|a| self.attrs.contains(a))
    }
}

/// A request with and without `AXChildren` (the latter for elements whose child list is read
/// separately, in part).
pub struct Pair {
    pub with_children: Request,
    pub bare: Request,
}

impl Pair {
    fn new(with_children: &[Attr], geometry: Geometry) -> Self {
        // Every list that includes children has them last.
        let (last, bare) = with_children.split_last().expect("non-empty request");
        debug_assert_eq!(*last, Children);
        Self { with_children: Request::new(with_children, geometry), bare: Request::new(bare, geometry) }
    }

    pub fn pick(&self, with_children: bool) -> &Request {
        if with_children {
            &self.with_children
        } else {
            &self.bare
        }
    }
}

/// Every request the backend makes, created once.
pub struct Requests {
    pub node: Pair,
    pub structure: Pair,
    pub details: Request,
    text: Pair,
    text_details: Request,
    container: Pair,
    container_details: Request,
}

impl Requests {
    /// The single-pass request for an element whose role class is already known.
    pub fn node_for(&self, class: Option<RoleClass>) -> &Pair {
        match class {
            Some(RoleClass::Text) => &self.text,
            Some(RoleClass::Container) => &self.container,
            Some(RoleClass::Control) | None => &self.node,
        }
    }

    /// The detail request for an element whose structure (and so role) has been read.
    pub fn details_for(&self, class: Option<RoleClass>) -> &Request {
        match class {
            Some(RoleClass::Text) => &self.text_details,
            Some(RoleClass::Container) => &self.container_details,
            Some(RoleClass::Control) | None => &self.details,
        }
    }
}

pub fn requests(geometry: Geometry) -> &'static Requests {
    static FRAME: OnceLock<Requests> = OnceLock::new();
    static POSITION_AND_SIZE: OnceLock<Requests> = OnceLock::new();
    let cell = match geometry {
        Geometry::Frame => &FRAME,
        Geometry::PositionAndSize => &POSITION_AND_SIZE,
    };
    cell.get_or_init(|| Requests {
        node: Pair::new(NODE, geometry),
        structure: Pair::new(STRUCTURE, geometry),
        details: Request::new(DETAILS, geometry),
        text: Pair::new(TEXT, geometry),
        text_details: Request::new(TEXT_DETAILS, geometry),
        container: Pair::new(CONTAINER, geometry),
        container_details: Request::new(CONTAINER_DETAILS, geometry),
    })
}

/// Attribute-name strings and small request arrays outside the per-element batch.
pub struct Names {
    /// `AXVisibleChildren`, `AXRows`, `AXVisibleRows`: asked of collections when culling.
    pub visible_subset: CFRetained<CFArray<CFString>>,
    /// `AXVisibleChildren`, `AXVisibleRows`, `AXHeader`: the same for collections too large to
    /// list in full (no `AXRows`).
    pub visible_of_large: CFRetained<CFArray<CFString>>,
    /// `AXWindows`, `AXChildren` of an application.
    pub app_windows: CFRetained<CFArray<CFString>>,
    /// `AXFocusedWindow`, `AXMainWindow`, `AXFocusedUIElement` of an application.
    pub app_focus: CFRetained<CFArray<CFString>>,
    /// `AXPosition`, `AXSize`.
    pub frame: CFRetained<CFArray<CFString>>,
    pub minimized: CFRetained<CFString>,
    pub role: CFRetained<CFString>,
    pub title: CFRetained<CFString>,
    pub value: CFRetained<CFString>,
    pub children: CFRetained<CFString>,
    pub parent: CFRetained<CFString>,
    pub focused: CFRetained<CFString>,
    pub selected: CFRetained<CFString>,
    pub focused_application: CFRetained<CFString>,
    pub focused_ui_element: CFRetained<CFString>,
    pub extras_menu_bar: CFRetained<CFString>,
}

// SAFETY: every field is an immutable CoreFoundation object (constant strings and immutable
// arrays of them); CF guarantees those are safe to read and retain/release from any thread.
unsafe impl Send for Names {}
// SAFETY: as above.
unsafe impl Sync for Names {}

pub fn names() -> &'static Names {
    static NAMES: OnceLock<Names> = OnceLock::new();
    NAMES.get_or_init(|| {
        let s = CFString::from_static_str;
        let array = |names: &[&'static str]| {
            let strings: Vec<CFRetained<CFString>> = names.iter().map(|n| s(n)).collect();
            let refs: Vec<&CFString> = strings.iter().map(|s| &**s).collect();
            CFArray::from_objects(&refs)
        };
        Names {
            visible_subset: array(&["AXVisibleChildren", "AXRows", "AXVisibleRows"]),
            visible_of_large: array(&["AXVisibleChildren", "AXVisibleRows", "AXHeader"]),
            app_windows: array(&["AXWindows", "AXChildren"]),
            app_focus: array(&["AXFocusedWindow", "AXMainWindow", "AXFocusedUIElement"]),
            frame: array(&["AXPosition", "AXSize"]),
            minimized: s("AXMinimized"),
            role: s("AXRole"),
            title: s("AXTitle"),
            value: s("AXValue"),
            children: s("AXChildren"),
            parent: s("AXParent"),
            focused: s("AXFocused"),
            selected: s("AXSelected"),
            focused_application: s("AXFocusedApplication"),
            focused_ui_element: s("AXFocusedUIElement"),
            extras_menu_bar: s("AXExtrasMenuBar"),
        }
    })
}

fn text(value: &objc2_core_foundation::CFType) -> Option<String> {
    sys::decode(value).map(AxValue::into_string)
}

/// A frame from an `AXPosition` / `AXSize` pair.
pub fn frame_from(
    position: Option<&objc2_core_foundation::CFType>,
    size: Option<&objc2_core_foundation::CFType>,
) -> Option<Rect> {
    match (position.and_then(sys::decode), size.and_then(sys::decode)) {
        (Some(AxValue::Point { x, y }), Some(AxValue::Size { width, height })) => {
            Some(Rect::new(x, y, width, height))
        }
        _ => None,
    }
}

/// The elements in entry `index` of a batched reply.
pub fn element_list(values: &CFArray, index: isize) -> Option<Vec<AxElement>> {
    sys::item(values, index).and_then(sys::elements)
}

/// The element in entry `index` of a batched reply.
pub fn element_at(values: &CFArray, index: isize) -> Option<AxElement> {
    sys::item(values, index).and_then(AxElement::from_cf)
}

/// Decode the reply to `request` into `element`, returning the children if the request asked
/// for them. Attributes the request did not ask for are left as they are in `element`.
pub fn decode_into(
    request: &Request,
    values: &CFArray,
    element: &mut Element,
    max_value_chars: Option<usize>,
) -> Option<Vec<AxElement>> {
    let mut children = None;
    let (mut position, mut size) = (None, None);
    for (index, attr) in request.attrs.iter().enumerate() {
        let Some(value) = sys::item(values, index as isize) else { continue };
        let non_empty = || text(value).filter(|s| !s.is_empty());
        let flag = || sys::decode(value).and_then(|v| v.as_bool());
        match attr {
            Role => element.role = non_empty().unwrap_or_else(|| "AXUnknown".to_owned()),
            Subrole => element.subrole = non_empty(),
            Title => element.title = non_empty(),
            Value => {
                element.value = text(value).map(|v| match max_value_chars {
                    Some(max) => truncate_chars(v, max),
                    None => v,
                });
            }
            Description => element.description = non_empty(),
            Identifier => element.identifier = non_empty(),
            Position => position = Some(value),
            Size => size = Some(value),
            Frame => {
                element.frame = match sys::decode(value) {
                    Some(AxValue::Rect(rect)) => Some(rect),
                    _ => None,
                };
            }
            Enabled => element.enabled = flag().unwrap_or(true),
            Focused => element.focused = flag().unwrap_or(false),
            Selected => element.selected = flag().unwrap_or(false),
            Children => children = sys::elements(value),
        }
    }
    if position.is_some() || size.is_some() {
        element.frame = frame_from(position, size);
    }
    children
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_application_services::{AXValue as CfAxValue, AXValueType};
    use objc2_core_foundation::{CFBoolean, CFNumber, CFType, CGPoint, CGRect, CGSize};
    use std::ptr::NonNull;

    fn ax_value<T>(kind: AXValueType, mut raw: T) -> CFRetained<CFType> {
        // SAFETY: `raw` is the struct `kind` describes; AXValueCreate copies it.
        unsafe { CfAxValue::new(kind, NonNull::from(&mut raw).cast()) }.expect("AXValueCreate").into()
    }

    /// A reply as the application would send it for `request`: `fill` provides a value per
    /// attribute, anything else is the "missing attribute" marker.
    fn reply(request: &Request, fill: impl Fn(Attr) -> Option<CFRetained<CFType>>) -> CFRetained<CFArray> {
        let missing = || ax_value(AXValueType::AXError, crate::error::code::ATTRIBUTE_UNSUPPORTED);
        let values: Vec<CFRetained<CFType>> =
            request.attrs().iter().map(|a| fill(*a).unwrap_or_else(missing)).collect();
        let refs: Vec<&CFType> = values.iter().map(|v| &**v).collect();
        let array = CFArray::from_objects(&refs);
        let untyped: &CFArray = array.as_ref();
        untyped.into()
    }

    fn button(attr: Attr) -> Option<CFRetained<CFType>> {
        let s = |text: &str| -> CFRetained<CFType> { CFString::from_str(text).into() };
        Some(match attr {
            Role => s("AXButton"),
            Title => s("OK"),
            Value => CFNumber::new_i64(1).into(),
            Description => s(""),
            Position => ax_value(AXValueType::CGPoint, CGPoint { x: 10.0, y: 20.0 }),
            Size => ax_value(AXValueType::CGSize, CGSize { width: 80.0, height: 24.0 }),
            Frame => ax_value(
                AXValueType::CGRect,
                CGRect { origin: CGPoint { x: 10.0, y: 20.0 }, size: CGSize { width: 80.0, height: 24.0 } },
            ),
            Enabled => CFRetained::<CFBoolean>::from(CFBoolean::new(false)).into(),
            Focused => CFRetained::<CFBoolean>::from(CFBoolean::new(true)).into(),
            Children => {
                let kids = CFArray::from_objects(&[
                    AxElement::application(1).as_cf(),
                    AxElement::application(2).as_cf(),
                ]);
                let untyped: &CFArray = kids.as_ref();
                CFRetained::<CFArray>::from(untyped).into()
            }
            Subrole | Identifier | Selected => return None,
        })
    }

    #[test]
    fn both_geometries_decode_to_the_same_element() {
        let (frame, legacy) = (requests(Geometry::Frame), requests(Geometry::PositionAndSize));
        assert_eq!(frame.node.with_children.attrs().len(), 11, "one attribute fewer per element");
        assert_eq!(legacy.node.with_children.attrs().len(), 12);
        assert_eq!(frame.structure.bare.attrs(), [Role, Frame]);
        let (mut a, mut b) = (Element::default(), Element::default());
        for (requests, element) in [(frame, &mut a), (legacy, &mut b)] {
            let request = &requests.node.with_children;
            decode_into(request, &reply(request, button), element, None);
        }
        assert_eq!(a, b);
        assert_eq!(a.frame, Some(Rect::new(10.0, 20.0, 80.0, 24.0)));
        // An element without `AXFrame` simply has no frame yet; the caller asks again.
        let request = &frame.structure.bare;
        let mut element = Element::new("");
        decode_into(
            request,
            &reply(request, |a| if a == Frame { None } else { button(a) }),
            &mut element,
            None,
        );
        assert_eq!((element.role.as_str(), element.frame), ("AXButton", None));
    }

    #[test]
    fn a_full_reply_decodes_into_an_element() {
        let r = requests(Geometry::PositionAndSize);
        let mut element = Element::default();
        let children =
            decode_into(&r.node.with_children, &reply(&r.node.with_children, button), &mut element, None);
        assert_eq!(element.role, "AXButton");
        assert_eq!(element.title.as_deref(), Some("OK"));
        assert_eq!(element.value.as_deref(), Some("1"));
        assert_eq!(element.description, None, "empty strings are dropped");
        assert_eq!((element.subrole.as_deref(), element.identifier.as_deref()), (None, None));
        assert_eq!(element.frame, Some(Rect::new(10.0, 20.0, 80.0, 24.0)));
        assert!(!element.enabled && element.focused && !element.selected);
        assert_eq!(children.map(|c| c.len()), Some(2));
        // The bare variant is the same without children.
        let mut bare = Element::default();
        assert!(decode_into(&r.node.bare, &reply(&r.node.bare, button), &mut bare, None).is_none());
        assert_eq!(bare, element);
        assert!(r.node.with_children.is_complete() && r.node.bare.is_complete());
    }

    #[test]
    fn structure_plus_details_equals_the_full_read() {
        let r = requests(Geometry::PositionAndSize);
        let mut full = Element::default();
        decode_into(&r.node.with_children, &reply(&r.node.with_children, button), &mut full, Some(8));

        let mut two = Element::new("");
        let children = decode_into(
            &r.structure.with_children,
            &reply(&r.structure.with_children, button),
            &mut two,
            Some(8),
        );
        assert_eq!((two.role.as_str(), two.title.as_deref()), ("AXButton", None));
        assert_eq!(two.frame, full.frame);
        assert_eq!(children.map(|c| c.len()), Some(2));
        assert!(!r.structure.with_children.is_complete());
        assert!(decode_into(&r.details, &reply(&r.details, button), &mut two, Some(8)).is_none());
        assert_eq!(two, full);

        // Structure and details together cover exactly the full request.
        let mut covered: Vec<Attr> = STRUCTURE.iter().chain(DETAILS).copied().collect();
        covered.sort_by_key(|a| NODE.iter().position(|n| n == a));
        assert_eq!(covered, NODE);
    }

    #[test]
    fn tailored_requests_ask_for_less_and_keep_defaults_for_the_rest() {
        let r = requests(Geometry::PositionAndSize);
        for class in [RoleClass::Text, RoleClass::Container] {
            let pair = r.node_for(Some(class));
            assert!(pair.with_children.attrs().len() < NODE.len());
            assert!(!pair.with_children.is_complete());
            // Whatever class: role, frame and children are always there.
            for needed in STRUCTURE {
                assert!(pair.with_children.attrs().contains(needed), "{class:?} {needed:?}");
            }
            // The two-phase detail request plus the structure covers the single-pass request.
            let mut two: Vec<&str> =
                STRUCTURE.iter().chain(r.details_for(Some(class)).attrs()).map(|a| a.name()).collect();
            let mut one: Vec<&str> = pair.with_children.attrs().iter().map(|a| a.name()).collect();
            two.sort_unstable();
            one.sort_unstable();
            assert_eq!(two, one, "{class:?}");
        }
        assert_eq!(r.node_for(Some(RoleClass::Control)).with_children.attrs(), NODE);
        assert_eq!(r.node_for(None).with_children.attrs(), NODE);
        assert_eq!(r.details_for(None).attrs(), DETAILS);

        // A text element read with the text request: no title asked, enabled stays the default.
        let text = |attr: Attr| match attr {
            Role => Some(CFString::from_str("AXStaticText").into()),
            Value => Some(CFString::from_str("hello").into()),
            _ => None,
        };
        let request = &r.node_for(Some(RoleClass::Text)).with_children;
        let mut element = Element::new("");
        decode_into(request, &reply(request, text), &mut element, None);
        assert_eq!((element.role.as_str(), element.value.as_deref()), ("AXStaticText", Some("hello")));
        assert!(element.enabled && !element.focused && element.frame.is_none());
    }

    #[test]
    fn names_are_built_once() {
        assert!(std::ptr::eq(names(), names()));
        assert_eq!(names().visible_subset.len(), 3);
        assert_eq!(names().app_focus.len(), 3);
        assert_eq!(requests(Geometry::PositionAndSize).node.with_children.names().count(), 12);
        assert_eq!(requests(Geometry::PositionAndSize).structure.bare.names().count(), 3);
        assert_eq!(requests(Geometry::Frame).structure.bare.names().count(), 2);
    }
}
