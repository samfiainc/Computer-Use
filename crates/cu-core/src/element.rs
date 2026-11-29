//! Accessibility elements and trees, plus display / window / app descriptors.

use serde::{Deserialize, Serialize};

use crate::Rect;

pub type Pid = i32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisplayId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WindowId(pub u32);

/// An opaque handle to a UI element, minted by an [`Accessibility`](crate::Accessibility) backend.
/// Only meaningful to the backend that produced it, and only until the UI changes underneath it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ElementId(pub String);

impl ElementId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ElementId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Element {
    pub id: Option<ElementId>,
    /// Accessibility role, e.g. `AXButton`.
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Developer-assigned identifier (`AXIdentifier`), the most stable thing to select on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// Frame in global points, if the element has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Rect>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub selected: bool,
    /// Supported accessibility actions, e.g. `AXPress`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Element>,
}

fn yes() -> bool {
    true
}

impl Element {
    pub fn new(role: impl Into<String>) -> Self {
        Self { role: role.into(), enabled: true, ..Default::default() }
    }

    /// The best human-readable label: title, then description, then value.
    pub fn label(&self) -> Option<&str> {
        [&self.title, &self.description, &self.value]
            .into_iter()
            .filter_map(|s| s.as_deref())
            .find(|s| !s.is_empty())
    }

    /// Depth-first, pre-order traversal including `self`.
    pub fn iter(&self) -> ElementIter<'_> {
        ElementIter { stack: vec![(self, 0)] }
    }

    /// Number of elements in this subtree, including `self`.
    pub fn count(&self) -> usize {
        self.iter().count()
    }

    pub fn find(&self, mut pred: impl FnMut(&Element) -> bool) -> Option<&Element> {
        self.iter().map(|(e, _)| e).find(|e| pred(e))
    }

    pub fn find_by_id(&self, id: &ElementId) -> Option<&Element> {
        self.find(|e| e.id.as_ref() == Some(id))
    }

    /// The deepest element whose frame contains `p`, preferring later (front-most) siblings.
    pub fn hit_test(&self, p: crate::Point) -> Option<&Element> {
        for child in self.children.iter().rev() {
            if let Some(hit) = child.hit_test(p) {
                return Some(hit);
            }
        }
        self.frame.is_some_and(|f| f.contains(p)).then_some(self)
    }
}

/// Yields `(element, depth)` pairs.
pub struct ElementIter<'a> {
    stack: Vec<(&'a Element, usize)>,
}

impl<'a> Iterator for ElementIter<'a> {
    type Item = (&'a Element, usize);

    fn next(&mut self) -> Option<Self::Item> {
        let (el, depth) = self.stack.pop()?;
        self.stack.extend(el.children.iter().rev().map(|c| (c, depth + 1)));
        Some((el, depth))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeTarget {
    /// The frontmost application.
    #[default]
    FocusedApp,
    App(Pid),
    Window(WindowId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeOptions {
    #[serde(default)]
    pub target: TreeTarget,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub max_nodes: Option<u32>,
    /// Skip elements entirely outside their window or the screen.
    #[serde(default)]
    pub visible_only: bool,
    /// Give up and return a partial tree after this long (0 = no limit).
    #[serde(default)]
    pub timeout_ms: u32,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            target: TreeTarget::FocusedApp,
            max_depth: None,
            max_nodes: None,
            visible_only: true,
            timeout_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    pub pid: Pid,
    pub app_name: String,
    pub root: Element,
    /// True when a depth, node, or time limit cut the walk short.
    #[serde(default)]
    pub truncated: bool,
}

impl AsRef<Element> for Tree {
    fn as_ref(&self) -> &Element {
        &self.root
    }
}

impl AsRef<Element> for Element {
    fn as_ref(&self) -> &Element {
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: DisplayId,
    /// Bounds in global points.
    pub bounds: Rect,
    /// Pixels per point (2.0 on Retina).
    pub scale: f64,
    pub is_main: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowId,
    pub pid: Pid,
    pub app_name: String,
    pub title: String,
    pub bounds: Rect,
    /// Window layer; 0 is the normal application layer.
    pub layer: i32,
    pub on_screen: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppInfo {
    pub pid: Pid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub active: bool,
    pub hidden: bool,
}

/// A run of text found on screen by OCR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextRegion {
    pub text: String,
    /// Bounds in global points.
    pub bounds: Rect,
    /// 0.0..=1.0
    pub confidence: f32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    fn sample() -> Element {
        let mut root = Element::new("AXWindow");
        root.frame = Some(Rect::new(0.0, 0.0, 100.0, 100.0));
        let mut group = Element::new("AXGroup");
        group.frame = Some(Rect::new(0.0, 0.0, 50.0, 50.0));
        let mut button = Element::new("AXButton");
        button.id = Some(ElementId::new("b"));
        button.title = Some("OK".into());
        button.frame = Some(Rect::new(10.0, 10.0, 20.0, 20.0));
        group.children.push(button);
        root.children.push(group);
        root.children.push(Element::new("AXStaticText"));
        root
    }

    #[test]
    fn traversal_and_hit_test() {
        let root = sample();
        let roles: Vec<_> = root.iter().map(|(e, d)| (e.role.as_str(), d)).collect();
        assert_eq!(roles, [("AXWindow", 0), ("AXGroup", 1), ("AXButton", 2), ("AXStaticText", 1)]);
        assert_eq!(root.hit_test(Point::new(15.0, 15.0)).unwrap().role, "AXButton");
        assert_eq!(root.hit_test(Point::new(40.0, 40.0)).unwrap().role, "AXGroup");
        assert_eq!(root.hit_test(Point::new(90.0, 90.0)).unwrap().role, "AXWindow");
        assert!(root.hit_test(Point::new(200.0, 0.0)).is_none());
        assert_eq!(root.find_by_id(&ElementId::new("b")).unwrap().label(), Some("OK"));
    }
}
