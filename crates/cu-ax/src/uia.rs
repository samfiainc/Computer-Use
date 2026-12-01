//! UI Automation (Windows) vocabulary, platform-free so it is unit-tested everywhere.
//!
//! The Windows backend reads every element with one cache request and hands the raw property
//! values to [`UiaProps::to_element`], which turns them into the same [`Element`] shape the
//! macOS backend produces: roles are spelled the AX way (`AXButton`, `AXTextField`, …) so that
//! selectors such as `button[title="Save"]` work unchanged on both platforms.
//!
//! # Role mapping
//!
//! | UIA control type | role | subrole / note |
//! |---|---|---|
//! | Button | `AXButton` | `AXCloseButton` / `AXMinimizeButton` / `AXZoomButton` for title-bar buttons |
//! | CheckBox | `AXCheckBox` | |
//! | ComboBox | `AXComboBox` (editable) / `AXPopUpButton` (pick-only) | editable = writable Value pattern |
//! | Edit | `AXTextField` | `AXSecureTextField` for passwords |
//! | Document | `AXTextArea` (writable Value pattern) / `AXWebArea` | |
//! | Hyperlink | `AXLink` | |
//! | Image | `AXImage` | |
//! | List / ListItem | `AXList` / `AXRow` | |
//! | DataGrid / DataItem / Table | `AXTable` / `AXRow` (`AXTableRow`) / `AXTable` | |
//! | Tree / TreeItem | `AXOutline` / `AXRow` (`AXOutlineRow`) | |
//! | Menu / MenuBar / MenuItem | `AXMenu` / `AXMenuBar` / `AXMenuItem` | `AXMenuBarItem` directly below a menu bar |
//! | ProgressBar / Slider / ScrollBar / Spinner / Thumb | `AXProgressIndicator` / `AXSlider` / `AXScrollBar` / `AXIncrementor` / `AXValueIndicator` | |
//! | RadioButton | `AXRadioButton` | |
//! | Tab / TabItem | `AXTabGroup` / `AXRadioButton` (`AXTabButton`) | as AppKit exposes tabs |
//! | Text | `AXStaticText` | the text is the **value**, as in AppKit |
//! | ToolBar / AppBar | `AXToolbar` | |
//! | ToolTip | `AXHelpTag` | |
//! | SplitButton | `AXMenuButton` | |
//! | HeaderItem | `AXButton` (`AXSortButton`) | |
//! | Window | `AXWindow` | `AXDialog` for `#32770` dialogs |
//! | Pane / Group / Custom / … | `AXGroup`, or `AXScrollArea` when it has the Scroll pattern | |
//! | Separator | `AXSeparator` | |
//! | anything else | `AXUnknown` | |
//!
//! # Attribute mapping
//!
//! | Element field | UIA source |
//! |---|---|
//! | `title` | `Name` (not for `AXStaticText`) |
//! | `value` | Text: `Name`; CheckBox: ToggleState `0`/`1`/`2`; RadioButton / tab: IsSelected `0`/`1`; range controls: RangeValue.Value; otherwise Value.Value (never for passwords) |
//! | `description` | `FullDescription`, else `HelpText` |
//! | `identifier` | `AutomationId` |
//! | `frame` | `BoundingRectangle` (physical pixels) converted to global logical points |
//! | `enabled` / `focused` / `selected` | `IsEnabled` / `HasKeyboardFocus` / SelectionItem.IsSelected |
//! | `actions` | from pattern availability: see [`actions_for`] |

use std::time::Duration;

use cu_core::{Element, Error, Permission, Point, Rect};

use crate::value::format_number;

/// UIA control type ids (`UIA_*ControlTypeId`).
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CALENDAR: i32 = 50001;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const LIST: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const MENU_BAR: i32 = 50010;
    pub const MENU_ITEM: i32 = 50011;
    pub const PROGRESS_BAR: i32 = 50012;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SCROLL_BAR: i32 = 50014;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const STATUS_BAR: i32 = 50017;
    pub const TAB: i32 = 50018;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TOOL_BAR: i32 = 50021;
    pub const TOOL_TIP: i32 = 50022;
    pub const TREE: i32 = 50023;
    pub const TREE_ITEM: i32 = 50024;
    pub const CUSTOM: i32 = 50025;
    pub const GROUP: i32 = 50026;
    pub const THUMB: i32 = 50027;
    pub const DATA_GRID: i32 = 50028;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
    pub const HEADER: i32 = 50034;
    pub const HEADER_ITEM: i32 = 50035;
    pub const TABLE: i32 = 50036;
    pub const TITLE_BAR: i32 = 50037;
    pub const SEPARATOR: i32 = 50038;
    pub const SEMANTIC_ZOOM: i32 = 50039;
    pub const APP_BAR: i32 = 50040;
}

/// UIA property ids (`UIA_*PropertyId`) this crate reads.
pub mod property {
    pub const RUNTIME_ID: i32 = 30000;
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const PROCESS_ID: i32 = 30002;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const LOCALIZED_CONTROL_TYPE: i32 = 30004;
    pub const NAME: i32 = 30005;
    pub const HAS_KEYBOARD_FOCUS: i32 = 30008;
    pub const IS_KEYBOARD_FOCUSABLE: i32 = 30009;
    pub const IS_ENABLED: i32 = 30010;
    pub const AUTOMATION_ID: i32 = 30011;
    pub const CLASS_NAME: i32 = 30012;
    pub const HELP_TEXT: i32 = 30013;
    pub const IS_CONTROL_ELEMENT: i32 = 30017;
    pub const IS_PASSWORD: i32 = 30019;
    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    pub const IS_OFFSCREEN: i32 = 30022;
    pub const IS_EXPAND_COLLAPSE_PATTERN_AVAILABLE: i32 = 30028;
    pub const IS_INVOKE_PATTERN_AVAILABLE: i32 = 30031;
    pub const IS_RANGE_VALUE_PATTERN_AVAILABLE: i32 = 30033;
    pub const IS_SCROLL_PATTERN_AVAILABLE: i32 = 30034;
    pub const IS_SCROLL_ITEM_PATTERN_AVAILABLE: i32 = 30035;
    pub const IS_SELECTION_ITEM_PATTERN_AVAILABLE: i32 = 30036;
    pub const IS_TOGGLE_PATTERN_AVAILABLE: i32 = 30041;
    pub const IS_VALUE_PATTERN_AVAILABLE: i32 = 30043;
    pub const IS_WINDOW_PATTERN_AVAILABLE: i32 = 30044;
    pub const VALUE_VALUE: i32 = 30045;
    pub const VALUE_IS_READ_ONLY: i32 = 30046;
    pub const RANGE_VALUE_VALUE: i32 = 30047;
    pub const RANGE_VALUE_IS_READ_ONLY: i32 = 30048;
    pub const EXPAND_COLLAPSE_STATE: i32 = 30070;
    pub const SELECTION_ITEM_IS_SELECTED: i32 = 30079;
    pub const TOGGLE_STATE: i32 = 30086;
    pub const IS_LEGACY_IACCESSIBLE_PATTERN_AVAILABLE: i32 = 30090;
    pub const LEGACY_IACCESSIBLE_DEFAULT_ACTION: i32 = 30100;
    pub const FULL_DESCRIPTION: i32 = 30159;
}

/// UIA control pattern ids (`UIA_*PatternId`).
pub mod pattern {
    pub const INVOKE: i32 = 10000;
    pub const VALUE: i32 = 10002;
    pub const RANGE_VALUE: i32 = 10003;
    pub const EXPAND_COLLAPSE: i32 = 10005;
    pub const WINDOW: i32 = 10009;
    pub const SELECTION_ITEM: i32 = 10010;
    pub const TOGGLE: i32 = 10015;
    pub const SCROLL_ITEM: i32 = 10017;
    pub const LEGACY_IACCESSIBLE: i32 = 10018;
}

/// UIA event ids (`UIA_*EventId`) this crate listens for.
pub mod event {
    pub const TOOL_TIP_OPENED: i32 = 20000;
    pub const STRUCTURE_CHANGED: i32 = 20002;
    pub const MENU_OPENED: i32 = 20003;
    pub const FOCUS_CHANGED: i32 = 20005;
    pub const ASYNC_CONTENT_LOADED: i32 = 20006;
    pub const MENU_CLOSED: i32 = 20007;
    pub const LAYOUT_INVALIDATED: i32 = 20008;
    pub const INVOKED: i32 = 20009;
    pub const ELEMENT_SELECTED: i32 = 20012;
    pub const SELECTION_INVALIDATED: i32 = 20013;
    pub const TEXT_CHANGED: i32 = 20015;
    pub const WINDOW_OPENED: i32 = 20016;
    pub const WINDOW_CLOSED: i32 = 20017;
    pub const MENU_MODE_START: i32 = 20018;
    pub const MENU_MODE_END: i32 = 20019;
    pub const LIVE_REGION_CHANGED: i32 = 20024;
}

/// `StructureChangeType` values.
pub mod structure {
    pub const CHILD_ADDED: i32 = 0;
    pub const CHILD_REMOVED: i32 = 1;
    pub const CHILDREN_INVALIDATED: i32 = 2;
    pub const CHILDREN_BULK_ADDED: i32 = 3;
    pub const CHILDREN_BULK_REMOVED: i32 = 4;
    pub const CHILDREN_REORDERED: i32 = 5;
}

/// Control patterns an element supports, as read from the `Is*PatternAvailable` properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Patterns(pub u16);

impl Patterns {
    pub const INVOKE: Patterns = Patterns(1);
    pub const TOGGLE: Patterns = Patterns(1 << 1);
    pub const VALUE: Patterns = Patterns(1 << 2);
    pub const RANGE_VALUE: Patterns = Patterns(1 << 3);
    pub const EXPAND_COLLAPSE: Patterns = Patterns(1 << 4);
    pub const SELECTION_ITEM: Patterns = Patterns(1 << 5);
    pub const SCROLL_ITEM: Patterns = Patterns(1 << 6);
    pub const LEGACY: Patterns = Patterns(1 << 7);
    pub const WINDOW: Patterns = Patterns(1 << 8);
    pub const SCROLL: Patterns = Patterns(1 << 9);

    /// Each pattern with the availability property that announces it.
    pub const AVAILABILITY: [(Patterns, i32); 10] = [
        (Patterns::INVOKE, property::IS_INVOKE_PATTERN_AVAILABLE),
        (Patterns::TOGGLE, property::IS_TOGGLE_PATTERN_AVAILABLE),
        (Patterns::VALUE, property::IS_VALUE_PATTERN_AVAILABLE),
        (Patterns::RANGE_VALUE, property::IS_RANGE_VALUE_PATTERN_AVAILABLE),
        (Patterns::EXPAND_COLLAPSE, property::IS_EXPAND_COLLAPSE_PATTERN_AVAILABLE),
        (Patterns::SELECTION_ITEM, property::IS_SELECTION_ITEM_PATTERN_AVAILABLE),
        (Patterns::SCROLL_ITEM, property::IS_SCROLL_ITEM_PATTERN_AVAILABLE),
        (Patterns::LEGACY, property::IS_LEGACY_IACCESSIBLE_PATTERN_AVAILABLE),
        (Patterns::WINDOW, property::IS_WINDOW_PATTERN_AVAILABLE),
        (Patterns::SCROLL, property::IS_SCROLL_PATTERN_AVAILABLE),
    ];

    pub fn contains(self, other: Patterns) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    pub fn insert(&mut self, other: Patterns) {
        self.0 |= other.0;
    }

    pub fn with(mut self, other: Patterns) -> Self {
        self.insert(other);
        self
    }
}

/// Every property one element read asks for, in the order the Windows backend adds them to
/// its cache request. Values that an element does not support come back as "not supported"
/// and cost the provider nothing extra in the same round trip.
pub const ELEMENT_PROPERTIES: &[i32] = &[
    property::RUNTIME_ID,
    property::PROCESS_ID,
    property::CONTROL_TYPE,
    property::NAME,
    property::AUTOMATION_ID,
    property::CLASS_NAME,
    property::HELP_TEXT,
    property::FULL_DESCRIPTION,
    property::BOUNDING_RECTANGLE,
    property::IS_ENABLED,
    property::HAS_KEYBOARD_FOCUS,
    property::IS_OFFSCREEN,
    property::IS_PASSWORD,
    property::NATIVE_WINDOW_HANDLE,
    property::VALUE_VALUE,
    property::VALUE_IS_READ_ONLY,
    property::RANGE_VALUE_VALUE,
    property::RANGE_VALUE_IS_READ_ONLY,
    property::TOGGLE_STATE,
    property::EXPAND_COLLAPSE_STATE,
    property::SELECTION_ITEM_IS_SELECTED,
    property::LEGACY_IACCESSIBLE_DEFAULT_ACTION,
    property::IS_INVOKE_PATTERN_AVAILABLE,
    property::IS_TOGGLE_PATTERN_AVAILABLE,
    property::IS_VALUE_PATTERN_AVAILABLE,
    property::IS_RANGE_VALUE_PATTERN_AVAILABLE,
    property::IS_EXPAND_COLLAPSE_PATTERN_AVAILABLE,
    property::IS_SELECTION_ITEM_PATTERN_AVAILABLE,
    property::IS_SCROLL_ITEM_PATTERN_AVAILABLE,
    property::IS_LEGACY_IACCESSIBLE_PATTERN_AVAILABLE,
    property::IS_WINDOW_PATTERN_AVAILABLE,
    property::IS_SCROLL_PATTERN_AVAILABLE,
];

/// UIA property names (as in `UIA_<Name>PropertyId`) of the properties this crate knows.
pub const PROPERTY_NAMES: &[(i32, &str)] = &[
    (property::RUNTIME_ID, "RuntimeId"),
    (property::BOUNDING_RECTANGLE, "BoundingRectangle"),
    (property::PROCESS_ID, "ProcessId"),
    (property::CONTROL_TYPE, "ControlType"),
    (property::LOCALIZED_CONTROL_TYPE, "LocalizedControlType"),
    (property::NAME, "Name"),
    (property::HAS_KEYBOARD_FOCUS, "HasKeyboardFocus"),
    (property::IS_KEYBOARD_FOCUSABLE, "IsKeyboardFocusable"),
    (property::IS_ENABLED, "IsEnabled"),
    (property::AUTOMATION_ID, "AutomationId"),
    (property::CLASS_NAME, "ClassName"),
    (property::HELP_TEXT, "HelpText"),
    (property::IS_PASSWORD, "IsPassword"),
    (property::NATIVE_WINDOW_HANDLE, "NativeWindowHandle"),
    (property::IS_OFFSCREEN, "IsOffscreen"),
    (property::IS_EXPAND_COLLAPSE_PATTERN_AVAILABLE, "IsExpandCollapsePatternAvailable"),
    (property::IS_INVOKE_PATTERN_AVAILABLE, "IsInvokePatternAvailable"),
    (property::IS_RANGE_VALUE_PATTERN_AVAILABLE, "IsRangeValuePatternAvailable"),
    (property::IS_SCROLL_PATTERN_AVAILABLE, "IsScrollPatternAvailable"),
    (property::IS_SCROLL_ITEM_PATTERN_AVAILABLE, "IsScrollItemPatternAvailable"),
    (property::IS_SELECTION_ITEM_PATTERN_AVAILABLE, "IsSelectionItemPatternAvailable"),
    (property::IS_TOGGLE_PATTERN_AVAILABLE, "IsTogglePatternAvailable"),
    (property::IS_VALUE_PATTERN_AVAILABLE, "IsValuePatternAvailable"),
    (property::IS_WINDOW_PATTERN_AVAILABLE, "IsWindowPatternAvailable"),
    (property::VALUE_VALUE, "ValueValue"),
    (property::VALUE_IS_READ_ONLY, "ValueIsReadOnly"),
    (property::RANGE_VALUE_VALUE, "RangeValueValue"),
    (property::RANGE_VALUE_IS_READ_ONLY, "RangeValueIsReadOnly"),
    (property::EXPAND_COLLAPSE_STATE, "ExpandCollapseExpandCollapseState"),
    (property::SELECTION_ITEM_IS_SELECTED, "SelectionItemIsSelected"),
    (property::TOGGLE_STATE, "ToggleToggleState"),
    (property::IS_LEGACY_IACCESSIBLE_PATTERN_AVAILABLE, "IsLegacyIAccessiblePatternAvailable"),
    (property::LEGACY_IACCESSIBLE_DEFAULT_ACTION, "LegacyIAccessibleDefaultAction"),
    (property::FULL_DESCRIPTION, "FullDescription"),
];

/// The name of a property id (see [`PROPERTY_NAMES`]).
pub fn property_name(id: i32) -> Option<&'static str> {
    PROPERTY_NAMES.iter().find(|(p, _)| *p == id).map(|(_, n)| *n)
}

/// The id of a property name: `Name`, `UIA_NamePropertyId` (case-insensitive), or a number.
pub fn property_id(name: &str) -> Option<i32> {
    let bare = name.strip_prefix("UIA_").unwrap_or(name);
    let bare = bare.strip_suffix("PropertyId").unwrap_or(bare);
    PROPERTY_NAMES
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(bare))
        .map(|(p, _)| *p)
        .or_else(|| name.parse().ok())
}

/// Where an element sits, as far as its role depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Context {
    #[default]
    Normal,
    /// A direct child of a menu bar (`MenuItem` there is `AXMenuBarItem`).
    MenuBar,
}

/// The raw UIA properties of one element, decoded from its cache.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UiaProps {
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    pub help_text: String,
    pub full_description: String,
    /// `BoundingRectangle` in physical virtual-screen pixels `(left, top, width, height)`.
    pub bounds: Option<Rect>,
    pub enabled: bool,
    pub focused: bool,
    pub offscreen: bool,
    pub password: bool,
    pub value: Option<String>,
    pub value_read_only: bool,
    pub range_value: Option<f64>,
    pub range_read_only: bool,
    /// `ToggleState`: 0 off, 1 on, 2 indeterminate.
    pub toggle_state: Option<i32>,
    /// `ExpandCollapseState`: 0 collapsed, 1 expanded, 2 partially, 3 leaf.
    pub expand_state: Option<i32>,
    pub selected: Option<bool>,
    pub default_action: String,
    pub patterns: Patterns,
}

/// The AX role (and subrole) for a UIA control type.
pub fn role_for(props: &UiaProps, context: Context) -> (&'static str, Option<&'static str>) {
    use control::*;
    let writable_value = props.patterns.contains(Patterns::VALUE) && !props.value_read_only;
    match props.control_type {
        BUTTON => {
            let sub = match props.automation_id.as_str() {
                "Close" => Some("AXCloseButton"),
                "Minimize" => Some("AXMinimizeButton"),
                "Maximize" | "Restore" => Some("AXZoomButton"),
                _ => None,
            };
            ("AXButton", sub)
        }
        CHECK_BOX => ("AXCheckBox", None),
        COMBO_BOX if writable_value => ("AXComboBox", None),
        COMBO_BOX => ("AXPopUpButton", None),
        EDIT if props.password => ("AXTextField", Some("AXSecureTextField")),
        EDIT => ("AXTextField", None),
        DOCUMENT if writable_value => ("AXTextArea", None),
        DOCUMENT => ("AXWebArea", None),
        HYPERLINK => ("AXLink", None),
        IMAGE => ("AXImage", None),
        LIST => ("AXList", None),
        LIST_ITEM => ("AXRow", None),
        DATA_GRID | TABLE => ("AXTable", None),
        DATA_ITEM => ("AXRow", Some("AXTableRow")),
        TREE => ("AXOutline", None),
        TREE_ITEM => ("AXRow", Some("AXOutlineRow")),
        MENU => ("AXMenu", None),
        MENU_BAR => ("AXMenuBar", None),
        MENU_ITEM if context == Context::MenuBar => ("AXMenuBarItem", None),
        MENU_ITEM => ("AXMenuItem", None),
        PROGRESS_BAR => ("AXProgressIndicator", None),
        RADIO_BUTTON => ("AXRadioButton", None),
        SCROLL_BAR => ("AXScrollBar", None),
        SLIDER => ("AXSlider", None),
        SPINNER => ("AXIncrementor", None),
        THUMB => ("AXValueIndicator", None),
        TAB => ("AXTabGroup", None),
        TAB_ITEM => ("AXRadioButton", Some("AXTabButton")),
        TEXT => ("AXStaticText", None),
        TOOL_BAR | APP_BAR => ("AXToolbar", None),
        TOOL_TIP => ("AXHelpTag", None),
        SPLIT_BUTTON => ("AXMenuButton", None),
        HEADER_ITEM => ("AXButton", Some("AXSortButton")),
        WINDOW if props.class_name == "#32770" => ("AXWindow", Some("AXDialog")),
        WINDOW => ("AXWindow", None),
        SEPARATOR => ("AXSeparator", None),
        PANE | GROUP | CUSTOM | CALENDAR | STATUS_BAR | HEADER | TITLE_BAR | SEMANTIC_ZOOM
            if props.patterns.contains(Patterns::SCROLL) =>
        {
            ("AXScrollArea", None)
        }
        PANE | GROUP | CUSTOM | CALENDAR | STATUS_BAR | HEADER | TITLE_BAR | SEMANTIC_ZOOM => {
            ("AXGroup", None)
        }
        _ => ("AXUnknown", None),
    }
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

impl UiaProps {
    /// The element's `value` as the macOS backend would report it (see the module docs).
    pub fn value_string(&self) -> Option<String> {
        use control::*;
        match self.control_type {
            TEXT => non_empty(&self.name).or_else(|| self.value.clone().filter(|v| !v.is_empty())),
            CHECK_BOX => self.toggle_state.map(|s| s.clamp(0, 2).to_string()),
            RADIO_BUTTON | TAB_ITEM => self.selected.map(|s| if s { "1" } else { "0" }.to_owned()),
            _ if self.password => None,
            SLIDER | PROGRESS_BAR | SCROLL_BAR | SPINNER if self.range_value.is_some() => {
                self.range_value.map(format_number)
            }
            _ => match (&self.value, self.range_value) {
                (Some(v), _) if !v.is_empty() || self.patterns.contains(Patterns::VALUE) => Some(v.clone()),
                (_, Some(r)) => Some(format_number(r)),
                _ => None,
            },
        }
    }

    /// Whether a press can do anything: any of the patterns [`press_plan`] uses.
    pub fn pressable(&self) -> bool {
        !press_plan(self.patterns, !self.default_action.is_empty()).is_empty()
    }

    /// Build the [`Element`] (no id, no children). `to_logical` converts a physical pixel
    /// rectangle to global logical points; `max_value_chars` truncates long values.
    pub fn to_element(
        &self,
        context: Context,
        to_logical: impl Fn(Rect) -> Rect,
        with_actions: bool,
        max_value_chars: Option<usize>,
    ) -> Element {
        let (role, subrole) = role_for(self, context);
        let mut e = Element::new(role);
        e.subrole = subrole.map(str::to_owned);
        if self.control_type != control::TEXT {
            e.title = non_empty(&self.name);
        }
        e.value = self.value_string().map(|v| match max_value_chars {
            Some(max) => crate::value::truncate_chars(v, max),
            None => v,
        });
        e.description = non_empty(&self.full_description).or_else(|| non_empty(&self.help_text));
        e.identifier = non_empty(&self.automation_id);
        e.frame = self.bounds.filter(|b| !(b.is_empty() && b.x == 0.0 && b.y == 0.0)).map(to_logical);
        e.enabled = self.enabled;
        e.focused = self.focused;
        e.selected = self.selected.unwrap_or(false);
        if with_actions {
            e.actions = actions_for(self).into_iter().map(str::to_owned).collect();
        }
        e
    }
}

/// The action names an element offers, derived from its patterns. `AXPress` stands for the
/// whole press fallback chain (see [`press_plan`]); the others name one pattern each.
pub fn actions_for(props: &UiaProps) -> Vec<&'static str> {
    let p = props.patterns;
    let mut out = Vec::new();
    if props.pressable() {
        out.push("AXPress");
    }
    if p.contains(Patterns::RANGE_VALUE) && !props.range_read_only {
        out.extend(["AXIncrement", "AXDecrement"]);
    }
    if p.contains(Patterns::TOGGLE) {
        out.push("AXToggle");
    }
    if p.contains(Patterns::EXPAND_COLLAPSE) && props.expand_state != Some(3) {
        out.extend(["AXExpand", "AXCollapse"]);
    }
    if p.contains(Patterns::SELECTION_ITEM) {
        out.push("AXPick");
    }
    if p.contains(Patterns::SCROLL_ITEM) {
        out.push("AXScrollToVisible");
    }
    if p.contains(Patterns::WINDOW) {
        out.push("AXRaise");
    }
    out
}

/// One way of carrying out a press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressStep {
    Invoke,
    Toggle,
    Select,
    /// Expand when collapsed, collapse otherwise.
    ExpandCollapse,
    DefaultAction,
}

/// The ways a press can be carried out on an element with these patterns, best first:
/// Invoke, else Toggle, else SelectionItem.Select, else ExpandCollapse, else the legacy
/// default action (only when the element names one).
pub fn press_plan(patterns: Patterns, has_default_action: bool) -> Vec<PressStep> {
    let mut plan = Vec::with_capacity(5);
    for (p, step) in [
        (Patterns::INVOKE, PressStep::Invoke),
        (Patterns::TOGGLE, PressStep::Toggle),
        (Patterns::SELECTION_ITEM, PressStep::Select),
        (Patterns::EXPAND_COLLAPSE, PressStep::ExpandCollapse),
    ] {
        if patterns.contains(p) {
            plan.push(step);
        }
    }
    if patterns.contains(Patterns::LEGACY) && has_default_action {
        plan.push(PressStep::DefaultAction);
    }
    plan
}

/// An element action a caller can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaAction {
    /// `AXPress` / `AXConfirm` / `invoke` / `click`: the press fallback chain.
    Press,
    Toggle,
    Expand,
    Collapse,
    /// `AXPick` / `select`.
    Select,
    /// `AXScrollToVisible` / `scrollintoview`.
    ScrollIntoView,
    Increment,
    Decrement,
    /// `AXRaise`: bring a window forward (focus it).
    Raise,
    Focus,
    /// `AXShowMenu`: open a drop-down or split button's menu.
    ShowMenu,
    /// The legacy `IAccessible` default action.
    DefaultAction,
}

impl UiaAction {
    /// Parse an action name: AX names (`AXPress`) and UIA-ish names (`invoke`, `toggle`,
    /// `expand`, `select`, `scrollIntoView`, …), case-insensitive, with or without `AX`.
    pub fn parse(name: &str) -> Option<Self> {
        let bare = match name.as_bytes() {
            [a, x, _, ..] if a.eq_ignore_ascii_case(&b'A') && x.eq_ignore_ascii_case(&b'X') => &name[2..],
            _ => name,
        };
        let key: String =
            bare.chars().filter(|c| !matches!(c, '-' | '_' | ' ')).collect::<String>().to_lowercase();
        Some(match key.as_str() {
            "press" | "confirm" | "invoke" | "click" | "activate" => UiaAction::Press,
            "toggle" => UiaAction::Toggle,
            "expand" | "open" => UiaAction::Expand,
            "collapse" | "close" => UiaAction::Collapse,
            "pick" | "select" => UiaAction::Select,
            "scrolltovisible" | "scrollintoview" => UiaAction::ScrollIntoView,
            "increment" => UiaAction::Increment,
            "decrement" => UiaAction::Decrement,
            "raise" => UiaAction::Raise,
            "focus" | "setfocus" => UiaAction::Focus,
            "showmenu" => UiaAction::ShowMenu,
            "defaultaction" | "dodefaultaction" => UiaAction::DefaultAction,
            _ => return None,
        })
    }
}

/// Well-known failing `HRESULT`s.
pub mod hresult {
    pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
    pub const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
    pub const E_POINTER: i32 = 0x8000_4003_u32 as i32;
    pub const E_FAIL: i32 = 0x8000_4005_u32 as i32;
    pub const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
    pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
    pub const RPC_E_CALL_REJECTED: i32 = 0x8001_0001_u32 as i32;
    pub const RPC_E_DISCONNECTED: i32 = 0x8001_0108_u32 as i32;
    pub const RPC_E_SERVERCALL_RETRYLATER: i32 = 0x8001_010A_u32 as i32;
    pub const RPC_S_SERVER_UNAVAILABLE: i32 = 0x8007_06BA_u32 as i32;
    pub const RPC_S_CALL_FAILED: i32 = 0x8007_06BE_u32 as i32;
    pub const CO_E_OBJNOTCONNECTED: i32 = 0x8004_01FD_u32 as i32;
    pub const HRESULT_TIMEOUT: i32 = 0x8007_05B4_u32 as i32;
    pub const UIA_E_ELEMENTNOTENABLED: i32 = 0x8004_0200_u32 as i32;
    pub const UIA_E_ELEMENTNOTAVAILABLE: i32 = 0x8004_0201_u32 as i32;
    pub const UIA_E_NOCLICKABLEPOINT: i32 = 0x8004_0202_u32 as i32;
    pub const UIA_E_PROXYASSEMBLYNOTLOADED: i32 = 0x8004_0203_u32 as i32;
    pub const UIA_E_NOTSUPPORTED: i32 = 0x8004_0204_u32 as i32;
    pub const UIA_E_TIMEOUT: i32 = 0x8013_1505_u32 as i32;
    pub const UIA_E_INVALIDOPERATION: i32 = 0x8013_1509_u32 as i32;
}

/// Map a failing `HRESULT` from UI Automation to a [`cu_core::Error`].
///
/// Access denied (UIPI: the target runs at a higher integrity level) is
/// `PermissionDenied(Accessibility)`; a vanished element or provider is `StaleElement`; a
/// provider that did not answer within the transaction timeout is `Timeout(timeout)`.
pub fn hresult_error(code: i32, what: &str, timeout: Duration) -> Error {
    use hresult::*;
    match code {
        E_ACCESSDENIED => Error::PermissionDenied(Permission::Accessibility),
        UIA_E_ELEMENTNOTAVAILABLE | RPC_E_DISCONNECTED | RPC_S_SERVER_UNAVAILABLE | CO_E_OBJNOTCONNECTED => {
            Error::StaleElement(format!("{what}: the element is no longer available"))
        }
        UIA_E_TIMEOUT | HRESULT_TIMEOUT | RPC_E_CALL_REJECTED | RPC_E_SERVERCALL_RETRYLATER => {
            Error::Timeout(timeout, format!("{what}: application did not respond"))
        }
        UIA_E_NOTSUPPORTED | UIA_E_INVALIDOPERATION | E_NOTIMPL | E_NOINTERFACE => {
            Error::Unsupported(format!("{what}: not supported by this element"))
        }
        UIA_E_ELEMENTNOTENABLED => Error::InvalidArgument(format!("{what}: the element is disabled")),
        UIA_E_NOCLICKABLEPOINT => Error::NotFound(format!("{what}: no clickable point")),
        E_INVALIDARG => Error::InvalidArgument(format!("{what}: invalid argument")),
        c => Error::platform(c, format!("{what}: HRESULT {:#010x}", c as u32)),
    }
}

/// The AX notification name a UIA property change is reported as, given the sender's
/// control type. `None` for properties this crate does not report.
pub fn property_notification(property_id: i32, control_type: i32) -> Option<&'static str> {
    Some(match property_id {
        property::NAME if control_type == control::TEXT => "AXValueChanged",
        property::NAME => "AXTitleChanged",
        property::VALUE_VALUE | property::RANGE_VALUE_VALUE | property::TOGGLE_STATE => "AXValueChanged",
        property::EXPAND_COLLAPSE_STATE => "AXExpandedChanged",
        property::IS_ENABLED => "AXEnabledChanged",
        property::SELECTION_ITEM_IS_SELECTED => "AXSelectedChildrenChanged",
        property::IS_OFFSCREEN => "AXLayoutChanged",
        _ => return None,
    })
}

/// Properties a watch subscribes to (each maps through [`property_notification`]).
pub const WATCHED_PROPERTIES: &[i32] = &[
    property::NAME,
    property::VALUE_VALUE,
    property::RANGE_VALUE_VALUE,
    property::TOGGLE_STATE,
    property::EXPAND_COLLAPSE_STATE,
    property::IS_ENABLED,
    property::SELECTION_ITEM_IS_SELECTED,
    property::IS_OFFSCREEN,
];

/// The AX notification name for a `StructureChangeType`.
pub fn structure_notification(change_type: i32) -> &'static str {
    match change_type {
        structure::CHILD_ADDED => "AXCreated",
        structure::CHILD_REMOVED => "AXUIElementDestroyed",
        _ => "AXLayoutChanged",
    }
}

/// The AX notification name for a UIA automation event, `None` for events not reported.
pub fn event_notification(event_id: i32) -> Option<&'static str> {
    Some(match event_id {
        event::WINDOW_OPENED => "AXWindowCreated",
        event::WINDOW_CLOSED => "AXUIElementDestroyed",
        event::MENU_OPENED | event::MENU_MODE_START => "AXMenuOpened",
        event::MENU_CLOSED | event::MENU_MODE_END => "AXMenuClosed",
        event::ELEMENT_SELECTED | event::SELECTION_INVALIDATED => "AXSelectedChildrenChanged",
        event::TEXT_CHANGED => "AXValueChanged",
        event::LAYOUT_INVALIDATED => "AXLayoutChanged",
        event::ASYNC_CONTENT_LOADED => "AXLoadComplete",
        event::LIVE_REGION_CHANGED => "AXLiveRegionChanged",
        event::TOOL_TIP_OPENED => "AXCreated",
        _ => return None,
    })
}

/// Automation events a watch subscribes to on each window (each maps through
/// [`event_notification`]). Window-opened is subscribed on the desktop separately.
pub const WATCHED_EVENTS: &[i32] = &[
    event::MENU_OPENED,
    event::MENU_CLOSED,
    event::WINDOW_CLOSED,
    event::ELEMENT_SELECTED,
    event::SELECTION_INVALIDATED,
    event::TEXT_CHANGED,
    event::LAYOUT_INVALIDATED,
    event::ASYNC_CONTENT_LOADED,
    event::LIVE_REGION_CHANGED,
];

/// One monitor in physical virtual-screen pixels, with its scale (`dpi / 96`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub physical: Rect,
    pub scale: f64,
}

impl Monitor {
    /// The monitor's rectangle in global logical points.
    pub fn logical(&self) -> Rect {
        let s = self.scale;
        Rect::new(self.physical.x / s, self.physical.y / s, self.physical.width / s, self.physical.height / s)
    }
}

fn distance_to(r: &Rect, p: Point) -> f64 {
    let dx = (r.x - p.x).max(p.x - r.right()).max(0.0);
    let dy = (r.y - p.y).max(p.y - r.bottom()).max(0.0);
    dx.hypot(dy)
}

fn pick(monitors: &[Monitor], p: Point, rect_of: impl Fn(&Monitor) -> Rect) -> f64 {
    monitors
        .iter()
        .find(|m| rect_of(m).contains(p))
        .or_else(|| {
            monitors.iter().min_by(|a, b| distance_to(&rect_of(a), p).total_cmp(&distance_to(&rect_of(b), p)))
        })
        .map_or(1.0, |m| if m.scale > 0.0 { m.scale } else { 1.0 })
}

/// Physical pixels → logical points: divide by the scale of the monitor containing the point
/// (else the nearest one).
pub fn to_logical_point(monitors: &[Monitor], p: Point) -> Point {
    let s = pick(monitors, p, |m| m.physical);
    Point::new(p.x / s, p.y / s)
}

/// Logical points → physical pixels: multiply by the scale of the monitor whose logical
/// rectangle contains the point (else the nearest one).
pub fn to_physical_point(monitors: &[Monitor], p: Point) -> Point {
    let s = pick(monitors, p, Monitor::logical);
    Point::new(p.x * s, p.y * s)
}

/// A physical rectangle in logical points, scaled by the monitor containing its centre.
pub fn to_logical_rect(monitors: &[Monitor], r: Rect) -> Rect {
    let s = pick(monitors, r.center(), |m| m.physical);
    Rect::new(r.x / s, r.y / s, r.width / s, r.height / s)
}

/// Classic Win32 controls (`Button`, `Static`, `Edit` windows) as UI Automation's built-in
/// proxies present them, computed from what Win32 says about the window.
///
/// UI Automation reads such a control through its HWND and MSAA proxies, which cost about
/// 1.5 ms per control on a CI runner (a 600-button window takes 0.9 s), while the same facts
/// come from a handful of Win32 calls in about a microsecond. The Windows backend therefore
/// builds these leaves itself. Everything here is the platform-free part: which windows
/// qualify and what each property is. A window this module is not sure about is left to UI
/// Automation (`None`), so the output stays what UI Automation would have said.
pub mod classic {
    use super::{control, Patterns, UiaProps};
    use cu_core::Rect;

    pub const WS_VISIBLE: u32 = 0x1000_0000;
    pub const WS_DISABLED: u32 = 0x0800_0000;
    pub const WS_CHILD: u32 = 0x4000_0000;
    pub const WS_CAPTION: u32 = 0x00C0_0000;
    pub const WS_SYSMENU: u32 = 0x0008_0000;
    pub const WS_VSCROLL: u32 = 0x0020_0000;
    pub const WS_HSCROLL: u32 = 0x0010_0000;

    const BS_TYPEMASK: u32 = 0xF;
    const BS_ICON: u32 = 0x40;
    const BS_BITMAP: u32 = 0x80;
    const SS_TYPEMASK: u32 = 0x1F;
    const SS_NOPREFIX: u32 = 0x80;
    const SS_NOTIFY: u32 = 0x100;
    const ES_MULTILINE: u32 = 0x4;
    const ES_PASSWORD: u32 = 0x20;
    const ES_READONLY: u32 = 0x800;

    /// The kinds of leaf this module can reproduce.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Leaf {
        /// `BS_PUSHBUTTON` / `BS_DEFPUSHBUTTON`.
        Button,
        /// `BS_CHECKBOX` / `BS_AUTOCHECKBOX` / `BS_3STATE` / `BS_AUTO3STATE`.
        CheckBox,
        /// `BS_RADIOBUTTON` / `BS_AUTORADIOBUTTON`.
        RadioButton,
        /// `BS_GROUPBOX`.
        Group,
        /// A text `Static` (left, centred, right, simple or no-wrap).
        Text { prefix: bool },
        /// A single-line `Edit`.
        Edit { password: bool, read_only: bool },
    }

    impl Leaf {
        /// Whether the check state (`BM_GETCHECK`) is needed.
        pub fn needs_check(self) -> bool {
            matches!(self, Leaf::CheckBox | Leaf::RadioButton)
        }
    }

    /// The leaf kind of a window with this class (as `GetClassName` and `RealGetWindowClass`
    /// report it) and style, if it is one this module reproduces. Windows with scroll bars
    /// (UIA gives them scroll-bar children), image buttons and owner-drawn, split or
    /// command-link buttons, image or notifying statics, multi-line edits (a `Document`) and
    /// superclassed controls (whose class name UIA reports differently) are not.
    pub fn leaf_kind(class: &str, real_class: &str, style: u32) -> Option<Leaf> {
        if class != real_class || style & (WS_VSCROLL | WS_HSCROLL) != 0 {
            return None;
        }
        match class {
            "Button" => {
                if style & (BS_ICON | BS_BITMAP) != 0 {
                    return None;
                }
                match style & BS_TYPEMASK {
                    0 | 1 => Some(Leaf::Button),
                    2 | 3 | 5 | 6 => Some(Leaf::CheckBox),
                    4 | 9 => Some(Leaf::RadioButton),
                    7 => Some(Leaf::Group),
                    _ => None,
                }
            }
            "Static" => match style & SS_TYPEMASK {
                0 | 1 | 2 | 0xB | 0xC if style & SS_NOTIFY == 0 => {
                    Some(Leaf::Text { prefix: style & SS_NOPREFIX == 0 })
                }
                _ => None,
            },
            "Edit" if style & ES_MULTILINE == 0 => {
                Some(Leaf::Edit { password: style & ES_PASSWORD != 0, read_only: style & ES_READONLY != 0 })
            }
            _ => None,
        }
    }

    /// A control's text as its accessible name: `&` marks the mnemonic and is dropped, `&&`
    /// is a literal `&`. `None` for text whose treatment is uncertain (a trailing `&`, tabs).
    pub fn strip_mnemonic(text: &str) -> Option<String> {
        if text.contains('\t') {
            return None;
        }
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '&' {
                out.push(chars.next()?);
            } else {
                out.push(c);
            }
        }
        Some(out)
    }

    /// The window before an `Edit` in z-order, which the MSAA proxy names the edit after.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Label<'a> {
        /// A visible text `Static`: its text names the edit.
        Static { text: &'a str, prefix: bool },
        /// A window that is not a label (another edit, a push, check or radio button):
        /// the edit has no name.
        NotALabel,
    }

    /// What Win32 says about a leaf window.
    #[derive(Debug, Clone, PartialEq)]
    pub struct LeafInfo<'a> {
        /// `WM_GETTEXT`.
        pub text: &'a str,
        /// `GetDlgCtrlID`, the UIA `AutomationId`.
        pub id: i32,
        /// `GetWindowRect`, physical pixels.
        pub rect: Rect,
        pub style: u32,
        /// The window has the foreground thread's keyboard focus.
        pub focused: bool,
        /// `BM_GETCHECK` for check boxes and radio buttons.
        pub check: Option<i32>,
        /// For an `Edit`: the window before it, if that decides its name.
        pub label: Option<Label<'a>>,
    }

    /// The properties UI Automation reports for a leaf, or `None` when unsure.
    pub fn leaf_props(kind: Leaf, info: &LeafInfo<'_>) -> Option<UiaProps> {
        if info.id <= 0 || info.id > 0x7FFF || info.style & WS_VISIBLE == 0 {
            return None;
        }
        let mut props = UiaProps {
            automation_id: info.id.to_string(),
            bounds: Some(info.rect),
            enabled: info.style & WS_DISABLED == 0,
            focused: info.focused,
            patterns: Patterns::LEGACY,
            ..UiaProps::default()
        };
        // The legacy default action only matters where no other pattern presses (see
        // `press_plan`); every button kind here has Invoke, and the others have no action.
        match kind {
            Leaf::Button | Leaf::CheckBox | Leaf::RadioButton => {
                props.class_name = "Button".into();
                props.name = strip_mnemonic(info.text)?;
                props.patterns.insert(Patterns::INVOKE);
                match kind {
                    Leaf::Button => props.control_type = control::BUTTON,
                    Leaf::CheckBox => {
                        props.control_type = control::CHECK_BOX;
                        props.patterns.insert(Patterns::TOGGLE);
                        props.toggle_state = Some(info.check?.clamp(0, 2));
                    }
                    _ => {
                        props.control_type = control::RADIO_BUTTON;
                        props.patterns.insert(Patterns::SELECTION_ITEM);
                        props.selected = Some(info.check? == 1);
                    }
                }
            }
            Leaf::Group => {
                props.class_name = "Button".into();
                props.control_type = control::GROUP;
                props.name = strip_mnemonic(info.text)?;
            }
            Leaf::Text { prefix } => {
                props.class_name = "Static".into();
                props.control_type = control::TEXT;
                props.name = if prefix { strip_mnemonic(info.text)? } else { info.text.to_owned() };
            }
            Leaf::Edit { password, read_only } => {
                props.class_name = "Edit".into();
                props.control_type = control::EDIT;
                props.name = match info.label? {
                    Label::Static { text, prefix: true } => strip_mnemonic(text)?,
                    Label::Static { text, prefix: false } => text.to_owned(),
                    Label::NotALabel => String::new(),
                };
                props.password = password;
                props.patterns.insert(Patterns::VALUE);
                props.value = Some(if password { String::new() } else { info.text.to_owned() });
                props.value_read_only = read_only;
            }
        }
        Some(props)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(control_type: i32) -> UiaProps {
        UiaProps { control_type, enabled: true, ..Default::default() }
    }

    #[test]
    fn roles_follow_the_ax_vocabulary() {
        for (ct, role) in [
            (control::BUTTON, "AXButton"),
            (control::CHECK_BOX, "AXCheckBox"),
            (control::EDIT, "AXTextField"),
            (control::HYPERLINK, "AXLink"),
            (control::LIST, "AXList"),
            (control::LIST_ITEM, "AXRow"),
            (control::MENU, "AXMenu"),
            (control::MENU_ITEM, "AXMenuItem"),
            (control::RADIO_BUTTON, "AXRadioButton"),
            (control::SLIDER, "AXSlider"),
            (control::TEXT, "AXStaticText"),
            (control::WINDOW, "AXWindow"),
            (control::PANE, "AXGroup"),
            (control::TREE, "AXOutline"),
            (control::TAB, "AXTabGroup"),
            (control::DOCUMENT, "AXWebArea"),
            (control::COMBO_BOX, "AXPopUpButton"),
            (12345, "AXUnknown"),
        ] {
            assert_eq!(role_for(&props(ct), Context::Normal).0, role, "{ct}");
        }
        assert_eq!(role_for(&props(control::MENU_ITEM), Context::MenuBar).0, "AXMenuBarItem");
        let editable = |ct| UiaProps { patterns: Patterns::VALUE, ..props(ct) };
        assert_eq!(role_for(&editable(control::COMBO_BOX), Context::Normal).0, "AXComboBox");
        assert_eq!(role_for(&editable(control::DOCUMENT), Context::Normal).0, "AXTextArea");
        let read_only = UiaProps { value_read_only: true, ..editable(control::COMBO_BOX) };
        assert_eq!(role_for(&read_only, Context::Normal).0, "AXPopUpButton");
        let scroller = UiaProps { patterns: Patterns::SCROLL, ..props(control::PANE) };
        assert_eq!(role_for(&scroller, Context::Normal).0, "AXScrollArea");
        let password = UiaProps { password: true, ..props(control::EDIT) };
        assert_eq!(role_for(&password, Context::Normal), ("AXTextField", Some("AXSecureTextField")));
        let dialog = UiaProps { class_name: "#32770".into(), ..props(control::WINDOW) };
        assert_eq!(role_for(&dialog, Context::Normal), ("AXWindow", Some("AXDialog")));
        let close = UiaProps { automation_id: "Close".into(), ..props(control::BUTTON) };
        assert_eq!(role_for(&close, Context::Normal), ("AXButton", Some("AXCloseButton")));
        assert_eq!(
            role_for(&props(control::TAB_ITEM), Context::Normal),
            ("AXRadioButton", Some("AXTabButton"))
        );
    }

    #[test]
    fn every_known_control_type_has_a_specific_role() {
        for ct in 50000..=50040 {
            assert_ne!(role_for(&props(ct), Context::Normal).0, "AXUnknown", "{ct}");
        }
    }

    #[test]
    fn attributes_map_like_appkit() {
        let identity = |r: Rect| r;
        let mut button = props(control::BUTTON);
        button.name = "Save".into();
        button.automation_id = "save".into();
        button.help_text = "Saves the file".into();
        button.bounds = Some(Rect::new(10.0, 20.0, 30.0, 40.0));
        button.patterns = Patterns::INVOKE;
        let e = button.to_element(Context::Normal, identity, true, None);
        assert_eq!(e.role, "AXButton");
        assert_eq!(e.title.as_deref(), Some("Save"));
        assert_eq!(e.identifier.as_deref(), Some("save"));
        assert_eq!(e.description.as_deref(), Some("Saves the file"));
        assert_eq!(e.frame, Some(Rect::new(10.0, 20.0, 30.0, 40.0)));
        assert_eq!(e.value, None);
        assert_eq!(e.actions, ["AXPress"]);
        assert!(e.enabled && !e.focused && !e.selected);

        // Full description wins over help text.
        button.full_description = "Full".into();
        assert_eq!(
            button.to_element(Context::Normal, identity, false, None).description.as_deref(),
            Some("Full")
        );

        let mut text = props(control::TEXT);
        text.name = "Hello".into();
        let e = text.to_element(Context::Normal, identity, true, None);
        assert_eq!((e.title, e.value.as_deref()), (None, Some("Hello")));
        assert!(e.actions.is_empty());

        let mut check = props(control::CHECK_BOX);
        check.name = "Agree".into();
        check.toggle_state = Some(1);
        check.patterns = Patterns::TOGGLE;
        let e = check.to_element(Context::Normal, identity, true, None);
        assert_eq!((e.title.as_deref(), e.value.as_deref()), (Some("Agree"), Some("1")));
        assert_eq!(e.actions, ["AXPress", "AXToggle"]);

        let mut edit = props(control::EDIT);
        edit.name = "Name".into();
        edit.value = Some("a long value".into());
        edit.patterns = Patterns::VALUE;
        let e = edit.to_element(Context::Normal, identity, true, Some(6));
        assert_eq!(e.value.as_deref(), Some("a long…"));
        edit.value = Some(String::new());
        assert_eq!(edit.value_string().as_deref(), Some(""), "an empty field still has a value");
        edit.password = true;
        edit.value = Some("secret".into());
        assert_eq!(edit.value_string(), None, "passwords never leak");

        let mut slider = props(control::SLIDER);
        slider.range_value = Some(42.5);
        slider.patterns = Patterns::RANGE_VALUE;
        let e = slider.to_element(Context::Normal, identity, true, None);
        assert_eq!(e.value.as_deref(), Some("42.5"));
        assert_eq!(e.actions, ["AXIncrement", "AXDecrement"]);

        let mut radio = props(control::RADIO_BUTTON);
        radio.selected = Some(true);
        radio.patterns = Patterns::SELECTION_ITEM;
        let e = radio.to_element(Context::Normal, identity, true, None);
        assert_eq!(e.value.as_deref(), Some("1"));
        assert!(e.selected);
        assert_eq!(e.actions, ["AXPress", "AXPick"]);

        // An all-zero rectangle is "no frame"; an empty one elsewhere is kept.
        let mut pane = props(control::PANE);
        pane.bounds = Some(Rect::default());
        assert_eq!(pane.to_element(Context::Normal, identity, false, None).frame, None);
        pane.bounds = Some(Rect::new(5.0, 5.0, 0.0, 0.0));
        assert!(pane.to_element(Context::Normal, identity, false, None).frame.is_some());
    }

    #[test]
    fn press_falls_back_through_the_patterns() {
        use PressStep::*;
        let all = Patterns::INVOKE
            .with(Patterns::TOGGLE)
            .with(Patterns::SELECTION_ITEM)
            .with(Patterns::EXPAND_COLLAPSE)
            .with(Patterns::LEGACY);
        assert_eq!(press_plan(all, true), [Invoke, Toggle, Select, ExpandCollapse, DefaultAction]);
        assert_eq!(press_plan(Patterns::EXPAND_COLLAPSE.with(Patterns::LEGACY), false), [ExpandCollapse]);
        assert_eq!(press_plan(Patterns::LEGACY, true), [DefaultAction]);
        assert!(press_plan(Patterns::LEGACY, false).is_empty());
        assert!(press_plan(Patterns::VALUE.with(Patterns::SCROLL_ITEM), true).is_empty());
        assert!(!Patterns::default().contains(Patterns::default()));
    }

    #[test]
    fn action_names_parse() {
        for (name, action) in [
            ("AXPress", UiaAction::Press),
            ("press", UiaAction::Press),
            ("Invoke", UiaAction::Press),
            ("AXConfirm", UiaAction::Press),
            ("toggle", UiaAction::Toggle),
            ("AXExpand", UiaAction::Expand),
            ("collapse", UiaAction::Collapse),
            ("AXPick", UiaAction::Select),
            ("select", UiaAction::Select),
            ("AXScrollToVisible", UiaAction::ScrollIntoView),
            ("scroll_into_view", UiaAction::ScrollIntoView),
            ("AXIncrement", UiaAction::Increment),
            ("AXDecrement", UiaAction::Decrement),
            ("AXRaise", UiaAction::Raise),
            ("AXShowMenu", UiaAction::ShowMenu),
            ("DoDefaultAction", UiaAction::DefaultAction),
        ] {
            assert_eq!(UiaAction::parse(name), Some(action), "{name}");
        }
        assert_eq!(UiaAction::parse("AXFrobnicate"), None);
        assert_eq!(UiaAction::parse(""), None);
    }

    #[test]
    fn hresults_map_to_errors() {
        let t = Duration::from_millis(500);
        use hresult::*;
        assert!(matches!(
            hresult_error(E_ACCESSDENIED, "x", t),
            Error::PermissionDenied(Permission::Accessibility)
        ));
        assert!(matches!(hresult_error(UIA_E_ELEMENTNOTAVAILABLE, "x", t), Error::StaleElement(_)));
        assert!(matches!(hresult_error(RPC_S_SERVER_UNAVAILABLE, "x", t), Error::StaleElement(_)));
        match hresult_error(UIA_E_TIMEOUT, "read", t) {
            Error::Timeout(d, m) => assert!(d == t && m.starts_with("read")),
            e => panic!("{e:?}"),
        }
        assert!(matches!(hresult_error(UIA_E_NOTSUPPORTED, "x", t), Error::Unsupported(_)));
        assert!(matches!(hresult_error(E_NOINTERFACE, "x", t), Error::Unsupported(_)));
        assert!(matches!(hresult_error(UIA_E_ELEMENTNOTENABLED, "x", t), Error::InvalidArgument(_)));
        assert!(matches!(hresult_error(UIA_E_NOCLICKABLEPOINT, "x", t), Error::NotFound(_)));
        match hresult_error(E_FAIL, "x", t) {
            Error::Platform { code, message } => {
                assert_eq!(code, i64::from(E_FAIL));
                assert!(message.contains("0x80004005"), "{message}");
            }
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn events_map_to_ax_notifications_the_patcher_understands() {
        use crate::change::ChangeKind;
        assert_eq!(property_notification(property::NAME, control::BUTTON), Some("AXTitleChanged"));
        assert_eq!(property_notification(property::NAME, control::TEXT), Some("AXValueChanged"));
        assert_eq!(property_notification(property::TOGGLE_STATE, control::CHECK_BOX), Some("AXValueChanged"));
        assert_eq!(property_notification(property::BOUNDING_RECTANGLE, control::BUTTON), None);
        for &p in WATCHED_PROPERTIES {
            assert!(property_notification(p, control::BUTTON).is_some(), "{p}");
        }
        for &e in WATCHED_EVENTS.iter().chain(&[event::WINDOW_OPENED]) {
            let name = event_notification(e).unwrap();
            assert_ne!(ChangeKind::from_notification(name), ChangeKind::Other, "{name}");
        }
        assert_eq!(event_notification(event::FOCUS_CHANGED), None);
        assert_eq!(structure_notification(structure::CHILD_ADDED), "AXCreated");
        assert_eq!(structure_notification(structure::CHILD_REMOVED), "AXUIElementDestroyed");
        assert_eq!(structure_notification(structure::CHILDREN_REORDERED), "AXLayoutChanged");
        for name in
            ["AXCreated", "AXUIElementDestroyed", "AXLayoutChanged", "AXTitleChanged", "AXExpandedChanged"]
        {
            assert_ne!(ChangeKind::from_notification(name), ChangeKind::Other, "{name}");
        }
    }

    #[test]
    fn property_names_round_trip() {
        for &p in ELEMENT_PROPERTIES {
            let name = property_name(p).unwrap_or_else(|| panic!("{p} has no name"));
            assert_eq!(property_id(name), Some(p));
        }
        assert_eq!(property_id("UIA_NamePropertyId"), Some(property::NAME));
        assert_eq!(property_id("name"), Some(property::NAME));
        assert_eq!(property_id("30005"), Some(property::NAME));
        assert_eq!(property_id("AXTitle"), None);
    }

    #[test]
    fn coordinates_convert_per_monitor() {
        // A 150% primary 2880x1620 and a 100% secondary to its right.
        let monitors = [
            Monitor { physical: Rect::new(0.0, 0.0, 2880.0, 1620.0), scale: 1.5 },
            Monitor { physical: Rect::new(2880.0, 0.0, 1920.0, 1080.0), scale: 1.0 },
        ];
        assert_eq!(monitors[0].logical(), Rect::new(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(to_logical_point(&monitors, Point::new(300.0, 150.0)), Point::new(200.0, 100.0));
        assert_eq!(to_physical_point(&monitors, Point::new(200.0, 100.0)), Point::new(300.0, 150.0));
        assert_eq!(to_logical_point(&monitors, Point::new(3000.0, 10.0)), Point::new(3000.0, 10.0));
        // A logical point inside the secondary's logical rect (2880.., at scale 1).
        assert_eq!(to_physical_point(&monitors, Point::new(2900.0, 10.0)), Point::new(2900.0, 10.0));
        // Off every monitor: the nearest one decides.
        assert_eq!(to_logical_point(&monitors, Point::new(-30.0, -30.0)), Point::new(-20.0, -20.0));
        assert_eq!(
            to_logical_rect(&monitors, Rect::new(150.0, 150.0, 300.0, 600.0)),
            Rect::new(100.0, 100.0, 200.0, 400.0)
        );
        // No monitors at all: identity.
        assert_eq!(to_logical_point(&[], Point::new(7.0, 8.0)), Point::new(7.0, 8.0));
    }

    #[test]
    fn classic_leaves_match_what_the_uia_proxies_report() {
        use classic::*;
        // The values below are what UI Automation reported for these controls on windows-latest
        // (crates/cu-ax/examples/uia_speed.rs, `--only zoo`).
        let rect = Rect::new(58.0, 81.0, 100.0, 30.0);
        let info =
            |text, style, check| LeafInfo { text, id: 1, rect, style, focused: false, check, label: None };
        let visible = WS_VISIBLE | WS_CHILD;

        let save = leaf_props(
            leaf_kind("Button", "Button", visible | 1).unwrap(),
            &info("&Save", visible | 1, None),
        )
        .unwrap();
        assert_eq!(
            (save.control_type, save.name.as_str(), save.automation_id.as_str()),
            (control::BUTTON, "Save", "1")
        );
        assert!(
            save.enabled
                && save.patterns.contains(Patterns::INVOKE)
                && save.patterns.contains(Patterns::LEGACY)
        );
        assert_eq!(save.bounds, Some(rect));
        let e = save.to_element(Context::Normal, |r| r, true, None);
        assert_eq!((e.role.as_str(), e.title.as_deref()), ("AXButton", Some("Save")));
        assert_eq!(e.actions, ["AXPress"]);

        let off = leaf_props(Leaf::Button, &info("Off", visible | WS_DISABLED, None)).unwrap();
        assert!(!off.enabled);

        let agree = leaf_props(Leaf::CheckBox, &info("Agree", visible | 3, Some(1))).unwrap();
        assert_eq!((agree.control_type, agree.toggle_state), (control::CHECK_BOX, Some(1)));
        assert_eq!(agree.to_element(Context::Normal, |r| r, false, None).value.as_deref(), Some("1"));
        assert!(leaf_props(Leaf::CheckBox, &info("Agree", visible | 3, None)).is_none());

        let one = leaf_props(Leaf::RadioButton, &info("One", visible | 9, Some(1))).unwrap();
        assert_eq!((one.control_type, one.selected), (control::RADIO_BUTTON, Some(true)));
        assert!(one.patterns.contains(Patterns::SELECTION_ITEM));

        let group = leaf_props(
            leaf_kind("Button", "Button", visible | 7).unwrap(),
            &info("Group", visible | 7, None),
        )
        .unwrap();
        assert_eq!(group.control_type, control::GROUP);
        assert!(!group.pressable());

        let label = leaf_props(Leaf::Text { prefix: true }, &info("Label:", visible, None)).unwrap();
        assert_eq!((label.control_type, label.class_name.as_str()), (control::TEXT, "Static"));
        let literal = leaf_props(Leaf::Text { prefix: false }, &info("A&B", visible | 0x80, None)).unwrap();
        assert_eq!(literal.name, "A&B");

        let edit = |label| LeafInfo { label, ..info("hello", visible, None) };
        let named = leaf_props(
            Leaf::Edit { password: false, read_only: false },
            &edit(Some(Label::Static { text: "Label:", prefix: true })),
        )
        .unwrap();
        assert_eq!((named.control_type, named.name.as_str()), (control::EDIT, "Label:"));
        assert_eq!((named.value.as_deref(), named.value_read_only), (Some("hello"), false));
        let secret =
            leaf_props(Leaf::Edit { password: true, read_only: false }, &edit(Some(Label::NotALabel)))
                .unwrap();
        assert!(secret.password && secret.name.is_empty());
        assert_eq!(secret.value.as_deref(), Some(""));
        assert_eq!(secret.to_element(Context::Normal, |r| r, false, None).value, None);
        // An edit whose label is unknown is left to UI Automation.
        assert!(leaf_props(Leaf::Edit { password: false, read_only: true }, &edit(None)).is_none());

        // Not leaves: scroll bars, multi-line edits, owner-drawn buttons, superclasses.
        assert_eq!(leaf_kind("Edit", "Edit", visible | ES_MULTILINE_FOR_TESTS), None);
        assert_eq!(leaf_kind("Edit", "Edit", visible | WS_VSCROLL), None);
        assert_eq!(leaf_kind("Button", "Button", visible | 0xB), None);
        assert_eq!(leaf_kind("TButton", "Button", visible), None);
        assert_eq!(leaf_kind("Static", "Static", visible | 0x100), None);
        // Hidden windows and controls without a usable id are not leaves either.
        assert!(leaf_props(Leaf::Button, &info("x", WS_CHILD, None)).is_none());
        assert!(leaf_props(Leaf::Button, &LeafInfo { id: 0, ..info("x", visible, None) }).is_none());
        assert_eq!(strip_mnemonic("a&&b&c"), Some("a&bc".to_owned()));
        assert_eq!(strip_mnemonic("trailing&"), None);
    }

    const ES_MULTILINE_FOR_TESTS: u32 = 0x4;
}
