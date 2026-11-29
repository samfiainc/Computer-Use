//! Tuning knobs for [`AxBackend`](crate::AxBackend).

use std::time::Duration;

/// Which elements get their action names read (one extra IPC round trip each).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActionMode {
    /// Read action names for every element in a tree snapshot.
    #[default]
    All,
    /// Skip roles that are pure structure or static content (groups, rows, static text, …).
    /// Faster, but an unusual app that attaches actions to such elements will not show them.
    Interactive,
    /// Never read action names during tree snapshots. Single-element reads
    /// (`element`, `element_at`, `focused_element`) still include them.
    None,
}

impl ActionMode {
    /// Whether an element with this role gets its actions read during a tree snapshot.
    pub fn wants(self, role: &str) -> bool {
        match self {
            ActionMode::All => true,
            ActionMode::None => false,
            ActionMode::Interactive => !matches!(
                role,
                "AXApplication"
                    | "AXBrowser"
                    | "AXCell"
                    | "AXColumn"
                    | "AXGroup"
                    | "AXGrowArea"
                    | "AXHeading"
                    | "AXLayoutArea"
                    | "AXLayoutItem"
                    | "AXList"
                    | "AXMatte"
                    | "AXMenuBar"
                    | "AXOutline"
                    | "AXRow"
                    | "AXRuler"
                    | "AXScrollArea"
                    | "AXSplitGroup"
                    | "AXStaticText"
                    | "AXTabGroup"
                    | "AXTable"
                    | "AXToolbar"
                    | "AXUnknown"
                    | "AXValueIndicator"
                    | "AXWebArea"
            ),
        }
    }
}

/// Configuration for [`AxBackend`](crate::AxBackend). `AxConfig::default()` is tuned for speed
/// with complete output.
#[derive(Debug, Clone, PartialEq)]
pub struct AxConfig {
    /// How long one request to an application may take before it counts as unresponsive.
    /// Applied process-wide through the system-wide element and per element while walking.
    pub messaging_timeout: Duration,
    /// Threads used to walk a tree (including the caller). `0` picks a default from the number
    /// of CPUs; `1` walks on the calling thread only.
    pub threads: usize,
    /// Which elements get their action names read during tree snapshots.
    pub actions: ActionMode,
    /// How many elements the id registry keeps retained before evicting the least recently used.
    pub registry_capacity: usize,
    /// With `visible_only`, also descend into menus that are not currently open. Off by default:
    /// an application's menu bar is typically hundreds to thousands of elements nobody can see.
    pub closed_menus: bool,
    /// Truncate `value` strings to this many characters (a `…` marks the cut).
    pub max_value_chars: Option<usize>,
    /// Enable the notification-driven snapshot cache: a snapshot is reused when the application
    /// has posted no accessibility notification since it was taken *and* it is younger than
    /// this. `None` (the default) disables caching, because not every application posts a
    /// notification for every change; the age bound limits how stale such a miss can be.
    pub cache_max_age: Option<Duration>,
}

impl Default for AxConfig {
    fn default() -> Self {
        Self {
            messaging_timeout: Duration::from_secs(1),
            threads: 0,
            actions: ActionMode::All,
            registry_capacity: 1 << 16,
            closed_menus: false,
            max_value_chars: None,
            cache_max_age: None,
        }
    }
}

impl AxConfig {
    /// The walker thread count after resolving `0` to a default.
    pub fn effective_threads(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4),
            n => n.min(32),
        }
    }
}

/// What reading one attribute of one element costs; see
/// [`AxBackend::profile_attributes`](crate::AxBackend::profile_attributes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeCost {
    pub attribute: String,
    /// Whether the element has the attribute at all (an unsupported one still costs a round trip).
    pub supported: bool,
    /// Mean time of one read.
    pub mean: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_modes() {
        assert!(ActionMode::All.wants("AXGroup"));
        assert!(!ActionMode::None.wants("AXButton"));
        assert!(ActionMode::Interactive.wants("AXButton"));
        assert!(ActionMode::Interactive.wants("AXMenuItem"));
        assert!(ActionMode::Interactive.wants("AXSomethingNew"));
        assert!(!ActionMode::Interactive.wants("AXStaticText"));
        assert!(!ActionMode::Interactive.wants("AXGroup"));
    }

    #[test]
    fn thread_defaults() {
        let auto = AxConfig::default().effective_threads();
        assert!((1..=4).contains(&auto));
        assert_eq!(AxConfig { threads: 3, ..Default::default() }.effective_threads(), 3);
        assert_eq!(AxConfig { threads: 1000, ..Default::default() }.effective_threads(), 32);
    }
}
