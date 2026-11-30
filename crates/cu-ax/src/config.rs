//! Tuning knobs for [`AxBackend`](crate::AxBackend).

use std::time::Duration;

use crate::walk::Phases;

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

/// Which attributes are read for an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttributeProfile {
    /// Every attribute an [`Element`](cu_core::Element) has, for every element.
    #[default]
    Full,
    /// Only the attributes that mean something for the element's role, once that role is
    /// known (from the structural pass of a two-phase walk, or from an earlier snapshot of the
    /// same element): static text is asked for its value but not for a title, an enabled or a
    /// focused state; containers are not asked for a value. Every attribute left out is one the
    /// application does not have to compute or refuse. An unusual application that, say, gives
    /// a group a value will not show it.
    Tailored,
}

/// The role classes [`AttributeProfile::Tailored`] distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleClass {
    /// Read-only text: value, description, identifier.
    Text,
    /// Structure (groups, rows, cells, scroll areas, …): no value, no enabled / focused state.
    Container,
    /// Anything a user operates, and every role this crate does not know: everything.
    Control,
}

impl RoleClass {
    pub fn of(role: &str) -> Self {
        match role {
            "AXStaticText" | "AXHeading" => RoleClass::Text,
            "AXApplication" | "AXBrowser" | "AXCell" | "AXColumn" | "AXGroup" | "AXGrowArea" | "AXImage"
            | "AXLayoutArea" | "AXLayoutItem" | "AXList" | "AXMatte" | "AXMenuBar" | "AXOutline"
            | "AXRow" | "AXRuler" | "AXScrollArea" | "AXSplitGroup" | "AXSplitter" | "AXTabGroup"
            | "AXTable" | "AXToolbar" | "AXUnknown" | "AXWebArea" => RoleClass::Container,
            _ => RoleClass::Control,
        }
    }

    /// A small non-zero number for this class, and back.
    pub fn tag(self) -> u8 {
        match self {
            RoleClass::Text => 1,
            RoleClass::Container => 2,
            RoleClass::Control => 3,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(RoleClass::Text),
            2 => Some(RoleClass::Container),
            3 => Some(RoleClass::Control),
            _ => None,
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
    /// Threads used to walk a tree (including the caller). `0` (the default) adapts: up to
    /// four, as many as the measured latency of the application warrants (see
    /// [`threads_for_latency`](crate::walk::threads_for_latency)); `1` walks on the calling
    /// thread only; any other number is used as given.
    pub threads: usize,
    /// Which elements get their action names read during tree snapshots.
    pub actions: ActionMode,
    /// Reuse an element's action names read within this long, instead of asking again, in
    /// tree snapshots (single-element reads always ask, and refresh what is remembered).
    ///
    /// Action names are a separate round trip per element, and the application answers it on
    /// its main thread like everything else: measured, a third of a Finder snapshot and two
    /// thirds of a Chromium one. They belong to the element object and in practice never
    /// change while it lives (0 of ~30 000 re-reads across Finder, Dia, Discord, Messages and
    /// System Settings differed); new UI comes with new element objects, which are always
    /// asked. An element of a different role is asked again. The default is 10 seconds, so an
    /// observe-act-observe loop pays for the actions of what it has seen once; `None` asks
    /// every time.
    pub action_max_age: Option<Duration>,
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
    /// When to read an element's structure (role, frame, children) and its details in two
    /// requests, so that elements culled by `visible_only` never have their details read.
    /// The default, [`Phases::Auto`](crate::walk::Phases), does so inside scrolling containers
    /// once most of what it finds there is being culled.
    pub phases: Phases,
    /// Which attributes are read per element.
    pub attributes: AttributeProfile,
    /// The most children read from a single element when everything is asked for (`0` = no
    /// cap). A table with a hundred thousand rows would otherwise take minutes; the tree is
    /// reported as truncated when the cap cuts a list. With `visible_only`, large collections
    /// are read through their visible rows instead and the cap rarely matters.
    pub max_children: usize,
    /// When a snapshot has a time or node limit, read the focused window first and work
    /// outwards from the focused element, so what the limit cuts is what matters least.
    pub prioritise: bool,
    /// How long `element_at` / `focused_element` may spend finding out where the element sits
    /// (walking up through `AXParent`), so the id they return survives the registry forgetting
    /// the element. Elements already seen in a snapshot get their path for free; `ZERO` never
    /// spends anything beyond that.
    pub path_budget: Duration,
    /// Consecutive unanswered requests after which an application's circuit opens and further
    /// requests fail immediately (see [`breaker`](crate::breaker)); `0` disables it.
    pub breaker_threshold: u32,
    /// First cool-down of an open circuit; doubles on every failed probe, up to
    /// [`breaker_max_cooldown`](Self::breaker_max_cooldown).
    pub breaker_cooldown: Duration,
    pub breaker_max_cooldown: Duration,
    /// Read an element's frame as the single `AXFrame` attribute instead of `AXPosition` plus
    /// `AXSize`. Measured against AppKit, geometry is half of what a full element read costs
    /// and `AXFrame` halves that. An element without `AXFrame` is asked for position and size
    /// after all, and an application that turns out not to support it at all is remembered
    /// and read the old way from then on, so this only needs switching off to compare.
    pub frame_attribute: bool,
    /// Include the application's status items (`AXExtrasMenuBar`, the right-hand side of the
    /// menu bar) as a child of the application element. Off by default: it is not part of
    /// `AXChildren`, so ids below it carry no path.
    pub menu_extras: bool,
    /// Windows only: how a snapshot reads the UI Automation tree. `Some(true)` fetches each
    /// window's whole subtree in one round trip, `Some(false)` reads level by level (one round
    /// trip per expanded element, so limits stop reading early); `None` (the default) picks
    /// per snapshot from the node budget and the application's last measured size. Ignored on
    /// macOS.
    pub whole_subtree: Option<bool>,
}

impl Default for AxConfig {
    fn default() -> Self {
        Self {
            messaging_timeout: Duration::from_secs(1),
            threads: 0,
            actions: ActionMode::All,
            action_max_age: Some(Duration::from_secs(10)),
            registry_capacity: 1 << 16,
            closed_menus: false,
            max_value_chars: None,
            cache_max_age: None,
            phases: Phases::Auto,
            attributes: AttributeProfile::Full,
            max_children: 5000,
            prioritise: true,
            path_budget: Duration::from_millis(2),
            breaker_threshold: 2,
            breaker_cooldown: Duration::from_millis(500),
            breaker_max_cooldown: Duration::from_secs(30),
            frame_attribute: true,
            menu_extras: false,
            whole_subtree: None,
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

/// Where a snapshot came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotSource {
    /// The tree was walked.
    Walked,
    /// The application reported no change since the cached snapshot was taken.
    Cached,
    /// The cached snapshot was brought up to date by re-reading the changed subtrees.
    Patched,
}

/// How a snapshot was produced; see
/// [`AxBackend::tree_with_stats`](crate::AxBackend::tree_with_stats).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotStats {
    pub source: SnapshotSource,
    /// Reads made for this snapshot (all of the walk's, or only those of the patch).
    pub walk: crate::walk::WalkStats,
    /// Wall-clock time of the call.
    pub elapsed: Duration,
    /// Subtrees re-read by a patch.
    pub subtrees: u32,
    /// Single elements re-read by a patch.
    pub nodes: u32,
}

impl SnapshotStats {
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub(crate) fn of(source: SnapshotSource) -> Self {
        Self { source, walk: Default::default(), elapsed: Duration::ZERO, subtrees: 0, nodes: 0 }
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
    fn role_classes() {
        assert_eq!(RoleClass::of("AXStaticText"), RoleClass::Text);
        assert_eq!(RoleClass::of("AXGroup"), RoleClass::Container);
        assert_eq!(RoleClass::of("AXRow"), RoleClass::Container);
        for control in ["AXButton", "AXTextField", "AXCheckBox", "AXSlider", "AXWindow", "AXSomethingNew", ""]
        {
            assert_eq!(RoleClass::of(control), RoleClass::Control, "{control}");
        }
        for class in [RoleClass::Text, RoleClass::Container, RoleClass::Control] {
            assert_ne!(class.tag(), 0);
            assert_eq!(RoleClass::from_tag(class.tag()), Some(class));
        }
        assert_eq!(RoleClass::from_tag(0), None);
    }

    #[test]
    fn thread_defaults() {
        let auto = AxConfig::default().effective_threads();
        assert!((1..=4).contains(&auto));
        assert_eq!(AxConfig { threads: 3, ..Default::default() }.effective_threads(), 3);
        assert_eq!(AxConfig { threads: 1000, ..Default::default() }.effective_threads(), 32);
    }
}
