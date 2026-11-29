//! [`Accessibility`] over the guest's AT-SPI tree.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Accessibility, Element, ElementId, Error, Pid, Point, Result, Tree, TreeOptions, TreeTarget};
use serde_json::{json, Value};

use crate::atspi::{parse_tree, Pick};
use crate::guest::Guest;

/// How long a tree is reused when nothing was sent to the guest in between. Reading the tree
/// costs 0.2-1.5 s in the guest; callers that read twice to confirm the UI has settled get the
/// second read for free.
const DEFAULT_TTL: Duration = Duration::from_millis(1200);

struct Cached {
    options: TreeOptions,
    generation: u64,
    at: Instant,
    tree: Tree,
}

/// The guest's accessibility tree, read through the in-guest helper.
pub struct GuestAccessibility {
    guest: Arc<Guest>,
    ttl: Duration,
    cache: Mutex<Option<Cached>>,
}

impl std::fmt::Debug for GuestAccessibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestAccessibility").field("ttl", &self.ttl).finish_non_exhaustive()
    }
}

/// The helper request for a tree read.
pub fn tree_request(options: &TreeOptions) -> Value {
    let target = match options.target {
        TreeTarget::FocusedApp => json!("active"),
        TreeTarget::App(pid) => json!({ "pid": pid }),
        TreeTarget::Window(id) => json!({ "window": id.0 }),
    };
    json!({
        "op": "tree",
        "target": target,
        "visible_only": options.visible_only,
        "max_depth": options.max_depth,
        "max_nodes": options.max_nodes,
        "timeout": if options.timeout_ms == 0 { 20.0 } else { f64::from(options.timeout_ms) / 1000.0 },
    })
}

/// The deepest focused element of a tree.
pub fn focused(root: &Element) -> Option<&Element> {
    root.iter().filter(|(e, _)| e.focused).max_by_key(|(_, depth)| *depth).map(|(e, _)| e)
}

fn leaf(e: &Element) -> Element {
    Element { children: Vec::new(), ..e.clone() }
}

impl GuestAccessibility {
    pub fn new(guest: Arc<Guest>) -> Self {
        Self { guest, ttl: DEFAULT_TTL, cache: Mutex::new(None) }
    }

    /// How long an unchanged tree may be reused (0 disables the cache).
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    fn act(&self, op: Value) -> Result<Value> {
        self.guest.touch();
        let result = self.guest.call_one(op);
        self.guest.touch();
        result
    }
}

impl Accessibility for GuestAccessibility {
    fn is_trusted(&self) -> bool {
        true
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        let generation = self.guest.generation();
        if !self.ttl.is_zero() {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = cache.as_ref() {
                if c.options == *options && c.generation == generation && c.at.elapsed() <= self.ttl {
                    return Ok(c.tree.clone());
                }
            }
        }
        let xml = self.guest.call_one(tree_request(options))?;
        let xml = xml.as_str().ok_or_else(|| Error::other("guest returned a malformed tree"))?;
        let tree = parse_tree(xml, Pick::Active, false)?;
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Cached { options: *options, generation, at: Instant::now(), tree: tree.clone() });
        Ok(tree)
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        let tree = self.tree(&TreeOptions::default())?;
        tree.root
            .hit_test(point)
            .map(leaf)
            .ok_or_else(|| Error::NotFound(format!("no element at ({:.0}, {:.0})", point.x, point.y)))
    }

    fn focused_element(&self) -> Result<Element> {
        let tree = self.tree(&TreeOptions::default())?;
        focused(&tree.root).map(leaf).ok_or_else(|| Error::NotFound("no element has keyboard focus".into()))
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        let pid = self
            .element_pid(id)?
            .ok_or_else(|| Error::InvalidArgument(format!("malformed element id {id}")))?;
        let options = TreeOptions { target: TreeTarget::App(pid), ..TreeOptions::default() };
        let tree = self.tree(&options)?;
        tree.root.find_by_id(id).map(leaf).ok_or_else(|| Error::StaleElement(id.to_string()))
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        self.act(json!({ "op": "action", "element": id.as_str(), "action": action })).map(|_| ())
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        self.act(json!({ "op": "set_value", "element": id.as_str(), "value": value })).map(|_| ())
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        self.act(json!({ "op": "focus", "element": id.as_str() })).map(|_| ())
    }

    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        Ok(id.as_str().split_once(':').and_then(|(pid, _)| pid.parse().ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::WindowId;

    #[test]
    fn requests() {
        let r = tree_request(&TreeOptions::default());
        assert_eq!(r["target"], json!("active"));
        assert_eq!(r["visible_only"], json!(true));
        assert_eq!(r["timeout"], json!(20.0));
        let o = TreeOptions {
            target: TreeTarget::Window(WindowId(77)),
            max_nodes: Some(50),
            timeout_ms: 1500,
            ..TreeOptions::default()
        };
        let r = tree_request(&o);
        assert_eq!(r["target"], json!({ "window": 77 }));
        assert_eq!((r["max_nodes"].as_u64(), r["timeout"].as_f64()), (Some(50), Some(1.5)));
        assert_eq!(
            tree_request(&TreeOptions { target: TreeTarget::App(9), ..o })["target"],
            json!({ "pid": 9 })
        );
    }

    #[test]
    fn focus_and_hit_test_on_the_recorded_tree() {
        let tree = parse_tree(include_str!("../tests/fixtures/calc_tree.xml"), Pick::Active, false).unwrap();
        // LibreOffice reports the sheet as focused while a cell is being navigated.
        let f = focused(&tree.root).expect("something is focused");
        assert_eq!(f.role, "AXTable");
        // The cell typed into during recording sits where its frame says.
        let cell = tree.root.find(|e| e.title.as_deref() == Some("C11")).unwrap();
        let hit = tree.root.hit_test(cell.frame.unwrap().center()).unwrap();
        assert_eq!(hit.title.as_deref(), Some("C11"));
        assert!(leaf(&tree.root).children.is_empty());
    }

    #[test]
    fn pid_from_id() {
        let a = GuestAccessibility::new(Arc::new(Guest::new("http://127.0.0.1:1")));
        assert_eq!(a.element_pid(&ElementId::new("3575:/1/0/2")).unwrap(), Some(3575));
        assert_eq!(a.element_pid(&ElementId::new("nonsense")).unwrap(), None);
        assert!(a.is_trusted());
    }
}
