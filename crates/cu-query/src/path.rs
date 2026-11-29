//! Index paths: a stable way to refer back to an element found in a tree.

use std::fmt;
use std::str::FromStr;

use cu_core::Element;
use serde::{Deserialize, Serialize};

/// The child indices leading from the root to an element. The root itself is the empty path.
///
/// Unlike a reference, a path can be stored, serialized and re-resolved against a later snapshot
/// of the same UI (where it finds whatever now sits at that position).
///
/// Displays as `/` for the root and `/0/2/1` otherwise; [`FromStr`] accepts the same form.
/// Serializes as a JSON array of indices.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ElementPath(pub Vec<usize>);

impl ElementPath {
    /// The path of the root element.
    pub const fn root() -> Self {
        Self(Vec::new())
    }

    /// The child indices, outermost first.
    pub fn indices(&self) -> &[usize] {
        &self.0
    }

    /// Number of steps below the root.
    pub fn depth(&self) -> usize {
        self.0.len()
    }

    /// The path of this element's parent, or `None` for the root.
    pub fn parent(&self) -> Option<ElementPath> {
        self.0.split_last().map(|(_, rest)| ElementPath(rest.to_vec()))
    }

    /// Follow the path down from `root`. `None` if any index is out of range.
    pub fn resolve<'t>(&self, root: &'t Element) -> Option<&'t Element> {
        self.0.iter().try_fold(root, |el, &i| el.children.get(i))
    }

    /// Like [`resolve`](Self::resolve), for mutation.
    pub fn resolve_mut<'t>(&self, root: &'t mut Element) -> Option<&'t mut Element> {
        self.0.iter().try_fold(root, |el, &i| el.children.get_mut(i))
    }
}

impl From<Vec<usize>> for ElementPath {
    fn from(v: Vec<usize>) -> Self {
        Self(v)
    }
}

impl fmt::Display for ElementPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("/");
        }
        self.0.iter().try_for_each(|i| write!(f, "/{i}"))
    }
}

impl FromStr for ElementPath {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let body =
            s.trim().strip_prefix('/').ok_or_else(|| format!("element path {s:?} must start with `/`"))?;
        if body.is_empty() {
            return Ok(Self::root());
        }
        body.split('/')
            .map(|part| {
                part.parse::<usize>().map_err(|_| format!("bad index {part:?} in element path {s:?}"))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

/// Anything with a root [`Element`]: an element itself, a [`cu_core::Tree`], or any type that
/// implements `AsRef<Element>` (references, boxes, your own snapshot types).
pub trait AsRoot {
    /// The element queries start from.
    fn as_root(&self) -> &Element;
}

impl<T: AsRef<Element> + ?Sized> AsRoot for T {
    fn as_root(&self) -> &Element {
        self.as_ref()
    }
}

/// One element found by a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Match<'t> {
    /// The matched element, borrowed from the queried tree.
    pub element: &'t Element,
    /// Where it sits in that tree.
    pub path: ElementPath,
}
