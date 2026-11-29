//! The things an action can be aimed at, and what they resolve to.

use std::fmt;

use cu_core::{Element, ElementId, Error, Key, KeyChord, Pid, Point, Rect, Result};
use cu_query::ElementPath;

/// Where an action goes. Every pointer and element method on
/// [`Computer`](crate::Computer) takes `impl Into<Target>`, so all of these work:
///
/// ```
/// use computer_use::{Computer, Target};
/// let computer = Computer::mock();
/// computer.click((320.0, 410.0))?;                 // a point, in global logical points
/// computer.click(r#"button[title="OK"]"#)?;        // a cu-query selector
/// computer.click(Target::text("OK"))?;             // text found on screen by OCR
/// computer.observe();
/// computer.click(Target::mark(2))?;                // a mark from the last observation
/// # Ok::<(), computer_use::core::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A location in global logical points (origin top-left of the main display, y down).
    Point(Point),
    /// A `cu-query` selector, matched against the accessibility tree. Must match exactly one
    /// element when used for an action.
    Selector(String),
    /// A numbered mark from the most recent [`Computer::observe`](crate::Computer::observe).
    Mark(u32),
    /// An element handle from a tree, a query or an observation.
    Element(ElementId),
    /// Text on screen, found by OCR (case-insensitive, tolerant of small recognition errors).
    Text(String),
}

impl Target {
    /// A mark from the most recent observation.
    pub fn mark(index: u32) -> Self {
        Target::Mark(index)
    }

    /// Text on screen, found by OCR.
    pub fn text(text: impl Into<String>) -> Self {
        Target::Text(text.into())
    }

    /// A `cu-query` selector.
    pub fn selector(selector: impl Into<String>) -> Self {
        Target::Selector(selector.into())
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Point(p) => write!(f, "point ({}, {})", p.x, p.y),
            Target::Selector(s) => write!(f, "selector `{s}`"),
            Target::Mark(n) => write!(f, "mark {n}"),
            Target::Element(id) => write!(f, "element {id}"),
            Target::Text(t) => write!(f, "text {t:?}"),
        }
    }
}

impl From<Point> for Target {
    fn from(p: Point) -> Self {
        Target::Point(p)
    }
}

impl From<(f64, f64)> for Target {
    fn from((x, y): (f64, f64)) -> Self {
        Target::Point(Point::new(x, y))
    }
}

impl From<(i32, i32)> for Target {
    fn from((x, y): (i32, i32)) -> Self {
        Target::Point(Point::new(f64::from(x), f64::from(y)))
    }
}

/// The centre of the rectangle.
impl From<Rect> for Target {
    fn from(r: Rect) -> Self {
        Target::Point(r.center())
    }
}

/// A selector.
impl From<&str> for Target {
    fn from(s: &str) -> Self {
        Target::Selector(s.to_string())
    }
}

/// A selector.
impl From<String> for Target {
    fn from(s: String) -> Self {
        Target::Selector(s)
    }
}

/// A selector.
impl From<&String> for Target {
    fn from(s: &String) -> Self {
        Target::Selector(s.clone())
    }
}

impl From<ElementId> for Target {
    fn from(id: ElementId) -> Self {
        Target::Element(id)
    }
}

impl From<&ElementId> for Target {
    fn from(id: &ElementId) -> Self {
        Target::Element(id.clone())
    }
}

impl From<&TextHit> for Target {
    fn from(hit: &TextHit) -> Self {
        Target::Point(hit.point)
    }
}

impl From<&Target> for Target {
    fn from(t: &Target) -> Self {
        t.clone()
    }
}

/// What a [`Target`] resolved to at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    /// Where a click on the target lands, when it has a position.
    pub point: Option<Point>,
    /// The target's frame in global points, when known.
    pub frame: Option<Rect>,
    /// The element handle, for targets that are elements.
    pub element: Option<ElementId>,
    /// Whether the element supports `AXPress` (always false for points and text).
    pub pressable: bool,
    /// A short human description: `button "OK"`, `text "Submit"`, `point (10, 20)`.
    pub description: String,
}

impl Located {
    /// The click point, or an error naming the target when it has no position on screen.
    pub fn require_point(&self) -> Result<Point> {
        self.point.ok_or_else(|| Error::NotFound(format!("{} has no position on screen", self.description)))
    }

    /// The element handle, or an error explaining that this kind of target is not an element.
    pub fn require_element(&self) -> Result<&ElementId> {
        self.element.as_ref().ok_or_else(|| {
            Error::InvalidArgument(format!(
                "{} is not an accessibility element; use a selector, a mark or an element id",
                self.description
            ))
        })
    }
}

/// An element found by a selector: a copy of the element (without its children) and where it
/// sits in the tree it was found in.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The matched element. `children` is empty; query the tree again to descend.
    pub element: Element,
    /// Index path from the root of the queried tree.
    pub path: ElementPath,
    /// The application the tree belongs to.
    pub pid: Pid,
}

impl Found {
    pub(crate) fn new(element: &Element, path: ElementPath, pid: Pid) -> Self {
        Self { element: shallow(element), path, pid }
    }

    /// The element handle, when the backend minted one.
    pub fn id(&self) -> Option<&ElementId> {
        self.element.id.as_ref()
    }

    /// Title, description or value, whichever is present first.
    pub fn label(&self) -> Option<&str> {
        self.element.label()
    }

    /// The element's frame in global points.
    pub fn frame(&self) -> Option<Rect> {
        self.element.frame
    }

    /// The centre of the element's frame: where a click on it goes.
    pub fn center(&self) -> Option<Point> {
        self.element.frame.filter(|f| !f.is_empty()).map(|f| f.center())
    }

    /// A target for acting on this element: its handle when it has one, otherwise the centre
    /// of its frame. Fails for an element with neither.
    pub fn target(&self) -> Result<Target> {
        match (&self.element.id, self.center()) {
            (Some(id), _) => Ok(Target::Element(id.clone())),
            (None, Some(point)) => Ok(Target::Point(point)),
            (None, None) => Err(Error::NotFound(format!(
                "{} has neither an element handle nor a frame to act on",
                self.describe()
            ))),
        }
    }

    /// One line: role, label, identifier and frame.
    pub fn describe(&self) -> String {
        cu_query::describe(&self.element)
    }
}

/// `element` without its subtree.
pub(crate) fn shallow(element: &Element) -> Element {
    Element {
        id: element.id.clone(),
        role: element.role.clone(),
        subrole: element.subrole.clone(),
        title: element.title.clone(),
        value: element.value.clone(),
        description: element.description.clone(),
        identifier: element.identifier.clone(),
        frame: element.frame,
        enabled: element.enabled,
        focused: element.focused,
        selected: element.selected,
        actions: element.actions.clone(),
        children: Vec::new(),
    }
}

/// Text found on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct TextHit {
    /// The matched text as recognised.
    pub text: String,
    /// The whole line the match sits in.
    pub line: String,
    /// Bounds of the match in global points.
    pub bounds: Rect,
    /// Where to click to hit the match.
    pub point: Point,
    /// Recognition confidence, `0.0..=1.0`.
    pub confidence: f32,
}

/// An application, by process id or by name / bundle id / path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppRef {
    /// A process id.
    Pid(Pid),
    /// An app name (`"Safari"`, case-insensitive), bundle id (`"com.apple.Safari"`) or path.
    Name(String),
}

impl From<Pid> for AppRef {
    fn from(pid: Pid) -> Self {
        AppRef::Pid(pid)
    }
}

impl From<&str> for AppRef {
    fn from(name: &str) -> Self {
        AppRef::Name(name.to_string())
    }
}

impl From<String> for AppRef {
    fn from(name: String) -> Self {
        AppRef::Name(name)
    }
}

impl From<&cu_core::AppInfo> for AppRef {
    fn from(app: &cu_core::AppInfo) -> Self {
        AppRef::Pid(app.pid)
    }
}

/// Anything that names a key press: a [`KeyChord`], a [`Key`], or text such as `"cmd+shift+t"`,
/// `"Return"` or `"ctrl+c"`.
pub trait IntoChord {
    /// Parse or convert into a chord. Unknown key and modifier names are
    /// [`Error::InvalidArgument`].
    fn into_chord(self) -> Result<KeyChord>;
}

impl IntoChord for KeyChord {
    fn into_chord(self) -> Result<KeyChord> {
        Ok(self)
    }
}

impl IntoChord for Key {
    fn into_chord(self) -> Result<KeyChord> {
        Ok(self.into())
    }
}

impl IntoChord for &str {
    fn into_chord(self) -> Result<KeyChord> {
        self.parse()
    }
}

impl IntoChord for &String {
    fn into_chord(self) -> Result<KeyChord> {
        self.parse()
    }
}

impl IntoChord for String {
    fn into_chord(self) -> Result<KeyChord> {
        self.parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Modifiers;

    #[test]
    fn conversions() {
        assert_eq!(Target::from((10.0, 20.0)), Target::Point(Point::new(10.0, 20.0)));
        assert_eq!(Target::from((10, 20)), Target::Point(Point::new(10.0, 20.0)));
        assert_eq!(Target::from(Rect::new(0.0, 0.0, 10.0, 20.0)), Target::Point(Point::new(5.0, 10.0)));
        assert_eq!(Target::from("button"), Target::Selector("button".into()));
        assert_eq!(Target::from(ElementId::new("e")), Target::Element(ElementId::new("e")));
        assert_eq!(Target::mark(3).to_string(), "mark 3");
        assert_eq!(Target::text("Save").to_string(), "text \"Save\"");
    }

    #[test]
    fn found_targets_prefer_the_handle() {
        let mut el = Element::new("AXButton");
        el.frame = Some(Rect::new(0.0, 0.0, 10.0, 10.0));
        el.children.push(Element::new("AXStaticText"));
        let found = Found::new(&el, ElementPath::root(), 1);
        assert!(found.element.children.is_empty());
        assert_eq!(found.center(), Some(Point::new(5.0, 5.0)));
        assert_eq!(found.target().unwrap(), Target::Point(Point::new(5.0, 5.0)));
        el.id = Some(ElementId::new("b"));
        let with_id = Found::new(&el, ElementPath::root(), 1);
        assert_eq!(with_id.target().unwrap(), Target::Element(ElementId::new("b")));
        assert!(Found::new(&Element::new("AXGroup"), ElementPath::root(), 1).target().is_err());
    }

    #[test]
    fn chords() {
        assert_eq!("cmd+c".into_chord().unwrap(), KeyChord::new(Key::Char('c'), Modifiers::CMD));
        assert_eq!(Key::Return.into_chord().unwrap().key, Key::Return);
        assert!(matches!("hyper+x".into_chord(), Err(Error::InvalidArgument(_))));
    }
}
