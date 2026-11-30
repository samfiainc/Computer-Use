//! Role classification: what an accessibility element *is* and whether an agent can act on it.
//!
//! Backends report roles like `AXButton` plus an optional subrole (`AXSwitch`, `AXSearchField`,
//! `AXTabButton`, ...): macOS natively, and the Windows backend maps UI Automation control types
//! onto the same names. [`Kind`] folds the pair into one small enum with a short, model-friendly
//! name (`button`, `switch`, `searchfield`, `tab`), and [`interaction`] decides whether an element
//! is actionable from its kind plus the actions it advertises.

use std::borrow::Cow;

use cu_core::Element;
use serde::{Deserialize, Serialize};

/// What an element is, folded from `role` + `subrole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    // Controls.
    Button,
    Link,
    TextField,
    TextArea,
    SearchField,
    CheckBox,
    Switch,
    Radio,
    Tab,
    PopUp,
    ComboBox,
    Slider,
    Stepper,
    MenuItem,
    MenuBarItem,
    Disclosure,
    ColorWell,
    Row,
    Cell,
    // Content.
    Text,
    Heading,
    Image,
    // Semantic containers.
    Application,
    Window,
    Sheet,
    Dialog,
    Toolbar,
    TabGroup,
    List,
    Table,
    Outline,
    Menu,
    MenuBar,
    WebArea,
    // Layout-only containers.
    Group,
    ScrollArea,
    SplitGroup,
    // Chrome that never carries information for an agent.
    ScrollBar,
    Splitter,
    ValueIndicator,
    GrowArea,
    Column,
    /// Anything else; its short name is derived from the raw role.
    Other,
}

impl Kind {
    /// Classify an element by its role and subrole.
    pub fn of(e: &Element) -> Kind {
        Kind::from_roles(&e.role, e.subrole.as_deref())
    }

    /// Classify a raw `(role, subrole)` pair.
    pub fn from_roles(role: &str, subrole: Option<&str>) -> Kind {
        match subrole {
            Some("AXSwitch") => return Kind::Switch,
            Some("AXSearchField") => return Kind::SearchField,
            Some("AXTabButton") => return Kind::Tab,
            Some("AXDialog" | "AXSystemDialog" | "AXApplicationDialog" | "AXApplicationAlertDialog") => {
                return Kind::Dialog
            }
            Some("AXOutlineRow" | "AXTableRow") if role == "AXRow" => return Kind::Row,
            _ => {}
        }
        // Byte patterns compile to a decision tree on length and content, where string patterns
        // are compared one after another.
        match role.as_bytes() {
            b"AXButton" | b"AXMenuButton" | b"AXDockItem" => Kind::Button,
            b"AXLink" => Kind::Link,
            b"AXTextField" | b"AXSecureTextField" | b"AXDateField" | b"AXTimeField" => Kind::TextField,
            b"AXTextArea" => Kind::TextArea,
            b"AXSearchField" => Kind::SearchField,
            b"AXCheckBox" => Kind::CheckBox,
            b"AXSwitch" | b"AXToggle" => Kind::Switch,
            b"AXRadioButton" => Kind::Radio,
            b"AXTab" => Kind::Tab,
            b"AXPopUpButton" => Kind::PopUp,
            b"AXComboBox" => Kind::ComboBox,
            b"AXSlider" => Kind::Slider,
            b"AXIncrementor" | b"AXStepper" => Kind::Stepper,
            b"AXMenuItem" => Kind::MenuItem,
            b"AXMenuBarItem" => Kind::MenuBarItem,
            b"AXDisclosureTriangle" => Kind::Disclosure,
            b"AXColorWell" => Kind::ColorWell,
            b"AXRow" => Kind::Row,
            b"AXCell" => Kind::Cell,
            b"AXStaticText" => Kind::Text,
            b"AXHeading" => Kind::Heading,
            b"AXImage" => Kind::Image,
            b"AXApplication" => Kind::Application,
            b"AXWindow" | b"AXDrawer" | b"AXPopover" => Kind::Window,
            b"AXSheet" => Kind::Sheet,
            b"AXDialog" => Kind::Dialog,
            b"AXToolbar" => Kind::Toolbar,
            b"AXTabGroup" => Kind::TabGroup,
            b"AXList" | b"AXRadioGroup" => Kind::List,
            b"AXTable" | b"AXGrid" => Kind::Table,
            b"AXOutline" | b"AXBrowser" => Kind::Outline,
            b"AXMenu" => Kind::Menu,
            b"AXMenuBar" => Kind::MenuBar,
            b"AXWebArea" => Kind::WebArea,
            b"AXGroup"
            | b"AXLayoutArea"
            | b"AXLayoutItem"
            | b"AXUnknown"
            | b"AXMatte"
            | b"AXRuler"
            | b"AXRulerMarker"
            | b"AXLevelIndicator"
            | b"AXRelevanceIndicator"
            | b"AXBusyIndicator"
            | b"AXProgressIndicator"
            | b"" => Kind::Group,
            b"AXScrollArea" => Kind::ScrollArea,
            b"AXSplitGroup" => Kind::SplitGroup,
            b"AXScrollBar" => Kind::ScrollBar,
            b"AXSplitter" => Kind::Splitter,
            b"AXValueIndicator" => Kind::ValueIndicator,
            b"AXGrowArea" | b"AXHandle" => Kind::GrowArea,
            b"AXColumn" => Kind::Column,
            _ => Kind::Other,
        }
    }

    /// Short lowercase name for renderers, or `None` for [`Kind::Other`] (use [`short_role`]).
    pub const fn name(self) -> Option<&'static str> {
        Some(match self {
            Kind::Button => "button",
            Kind::Link => "link",
            Kind::TextField => "textfield",
            Kind::TextArea => "textarea",
            Kind::SearchField => "searchfield",
            Kind::CheckBox => "checkbox",
            Kind::Switch => "switch",
            Kind::Radio => "radio",
            Kind::Tab => "tab",
            Kind::PopUp => "popup",
            Kind::ComboBox => "combobox",
            Kind::Slider => "slider",
            Kind::Stepper => "stepper",
            Kind::MenuItem => "menuitem",
            Kind::MenuBarItem => "menubaritem",
            Kind::Disclosure => "disclosure",
            Kind::ColorWell => "colorwell",
            Kind::Row => "row",
            Kind::Cell => "cell",
            Kind::Text => "text",
            Kind::Heading => "heading",
            Kind::Image => "image",
            Kind::Application => "app",
            Kind::Window => "window",
            Kind::Sheet => "sheet",
            Kind::Dialog => "dialog",
            Kind::Toolbar => "toolbar",
            Kind::TabGroup => "tabgroup",
            Kind::List => "list",
            Kind::Table => "table",
            Kind::Outline => "outline",
            Kind::Menu => "menu",
            Kind::MenuBar => "menubar",
            Kind::WebArea => "webarea",
            Kind::Group => "group",
            Kind::ScrollArea => "scrollarea",
            Kind::SplitGroup => "splitgroup",
            Kind::ScrollBar => "scrollbar",
            Kind::Splitter => "splitter",
            Kind::ValueIndicator => "valueindicator",
            Kind::GrowArea => "growarea",
            Kind::Column => "column",
            Kind::Other => return None,
        })
    }

    /// Controls an agent operates directly.
    pub const fn is_control(self) -> bool {
        matches!(
            self,
            Kind::Button
                | Kind::Link
                | Kind::TextField
                | Kind::TextArea
                | Kind::SearchField
                | Kind::CheckBox
                | Kind::Switch
                | Kind::Radio
                | Kind::Tab
                | Kind::PopUp
                | Kind::ComboBox
                | Kind::Slider
                | Kind::Stepper
                | Kind::MenuItem
                | Kind::MenuBarItem
                | Kind::Disclosure
                | Kind::ColorWell
        )
    }

    /// Controls that accept typed text.
    pub const fn is_editable(self) -> bool {
        matches!(self, Kind::TextField | Kind::TextArea | Kind::SearchField | Kind::ComboBox)
    }

    /// Controls whose value is an on/off state rather than text.
    pub const fn is_toggle(self) -> bool {
        matches!(self, Kind::CheckBox | Kind::Switch | Kind::Radio | Kind::Tab | Kind::Disclosure)
    }

    /// Containers whose presence tells an agent something (a toolbar, a list, a dialog).
    pub const fn is_semantic_container(self) -> bool {
        matches!(
            self,
            Kind::Application
                | Kind::Window
                | Kind::Sheet
                | Kind::Dialog
                | Kind::Toolbar
                | Kind::TabGroup
                | Kind::List
                | Kind::Table
                | Kind::Outline
                | Kind::Menu
                | Kind::MenuBar
                | Kind::WebArea
        )
    }

    /// Top-level surfaces that are always kept as structure.
    pub const fn is_surface(self) -> bool {
        matches!(self, Kind::Application | Kind::Window | Kind::Sheet | Kind::Dialog | Kind::WebArea)
    }

    /// Containers that exist only for layout.
    pub const fn is_layout(self) -> bool {
        matches!(self, Kind::Group | Kind::ScrollArea | Kind::SplitGroup | Kind::Other | Kind::Cell)
    }

    /// Window chrome with no informational value (scroll bars, splitters, column headers' frames).
    pub const fn is_chrome(self) -> bool {
        matches!(
            self,
            Kind::ScrollBar | Kind::Splitter | Kind::ValueIndicator | Kind::GrowArea | Kind::Column
        )
    }

    /// Containers whose visible bounds clip their children (rows scrolled out of a list).
    pub const fn clips(self) -> bool {
        matches!(self, Kind::Window | Kind::Sheet | Kind::ScrollArea | Kind::WebArea)
    }

    /// Plain readable content.
    pub const fn is_text(self) -> bool {
        matches!(self, Kind::Text | Kind::Heading)
    }
}

/// The short role name used in rendered output: `button`, `textfield`, or for unknown roles the
/// raw role without its `AX` prefix, lowercased (`AXFancyWidget` → `fancywidget`).
///
/// A few role / subrole pairs get a more telling name than their [`Kind`]: secure text fields
/// (`securefield`), web landmarks (`navigation`, `main`, `banner`, ...; see [`landmark`]),
/// progress and level indicators, date and time fields, popovers and drawers.
pub fn short_role(role: &str, subrole: Option<&str>) -> Cow<'static, str> {
    if let Some(name) = special_name(role, subrole) {
        return Cow::Borrowed(name);
    }
    match Kind::from_roles(role, subrole).name() {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(role.strip_prefix("AX").unwrap_or(role).to_ascii_lowercase()),
    }
}

/// Names that say more than the element's [`Kind`] does.
fn special_name(role: &str, subrole: Option<&str>) -> Option<&'static str> {
    if role == "AXSecureTextField" || subrole == Some("AXSecureTextField") {
        return Some("securefield");
    }
    if let Some(name) = subrole.and_then(landmark) {
        return Some(name);
    }
    Some(match role {
        "AXProgressIndicator" => "progress",
        "AXBusyIndicator" => "busy",
        "AXLevelIndicator" => "level",
        "AXDateField" => "datefield",
        "AXTimeField" => "timefield",
        "AXPopover" => "popover",
        "AXDrawer" => "drawer",
        _ => return None,
    })
}

/// The short name of a region subrole — web landmarks (`AXLandmarkNavigation` → `navigation`),
/// articles, alerts, status regions and tab panels. Browsers put these on otherwise anonymous
/// groups; they are the page's structure, so pruning keeps them.
pub fn landmark(subrole: &str) -> Option<&'static str> {
    Some(match subrole {
        "AXLandmarkNavigation" => "navigation",
        "AXLandmarkMain" => "main",
        "AXLandmarkBanner" => "banner",
        "AXLandmarkContentInfo" => "footer",
        "AXLandmarkSearch" => "search",
        "AXLandmarkComplementary" => "aside",
        "AXLandmarkRegion" => "region",
        "AXLandmarkForm" => "form",
        "AXDocumentArticle" => "article",
        "AXApplicationAlert" => "alert",
        "AXApplicationStatus" => "status",
        "AXTabPanel" => "tabpanel",
        _ => return None,
    })
}

/// Whether `e` is a password field. Its contents must never reach a model: pruning and mark
/// extraction replace any value with a fixed `•••`.
pub fn is_secure(e: &Element) -> bool {
    e.role == "AXSecureTextField" || e.subrole.as_deref() == Some("AXSecureTextField")
}

/// What stands in for the contents of a filled password field.
pub const SECURE_PLACEHOLDER: &str = "•••";

/// How an agent can act on an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interaction {
    /// Click / `AXPress`.
    Press,
    /// Focus and type.
    Edit,
    /// Flip an on/off state.
    Toggle,
    /// Select (rows, list items).
    Select,
    /// Increment / decrement or drag (sliders, steppers).
    Adjust,
    /// Opens a menu or list of choices (pop-ups, combo boxes' buttons, menu bar items).
    Open,
}

/// How confident the interactivity classification is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// Inferred only from advertised actions on a generic element (common in Chromium/Electron,
    /// which put `AXPress` on many plain groups). Only promoted to a mark when nothing around it
    /// is a real control.
    Weak,
    /// The role itself is a control (or a selectable row).
    Strong,
}

const PRESS_ACTIONS: [&str; 4] = ["AXPress", "AXConfirm", "AXOpen", "AXPick"];

/// Whether (and how) an agent can act on `e`. `AXShowMenu` and `AXScrollToVisible` alone do not
/// count: nearly every element advertises them.
pub fn interaction(e: &Element) -> Option<(Interaction, Strength)> {
    interaction_of(Kind::of(e), e)
}

/// [`interaction`] with the kind already computed.
pub fn interaction_of(kind: Kind, e: &Element) -> Option<(Interaction, Strength)> {
    interaction_in(kind, e, true)
}

/// [`interaction_of`] with tree context. A cell that is not inside a row (`in_row` false) — a
/// calendar day, a spreadsheet or grid cell — is itself the thing to select; a cell inside a row
/// is only layout, the row is the target.
pub fn interaction_in(kind: Kind, e: &Element, in_row: bool) -> Option<(Interaction, Strength)> {
    let strong = |i| Some((i, Strength::Strong));
    match kind {
        Kind::Cell if !in_row && (e.selected || !e.children.is_empty() || e.label().is_some()) => {
            strong(Interaction::Select)
        }
        Kind::TextField | Kind::TextArea | Kind::SearchField | Kind::ComboBox => strong(Interaction::Edit),
        Kind::CheckBox | Kind::Switch | Kind::Radio | Kind::Disclosure => strong(Interaction::Toggle),
        Kind::Tab | Kind::Row => strong(Interaction::Select),
        Kind::Slider | Kind::Stepper => strong(Interaction::Adjust),
        Kind::PopUp | Kind::MenuBarItem => strong(Interaction::Open),
        Kind::Button | Kind::Link | Kind::MenuItem | Kind::ColorWell => strong(Interaction::Press),
        _ => {
            let has = |names: &[&str]| e.actions.iter().any(|a| names.contains(&a.as_str()));
            if has(&PRESS_ACTIONS) {
                Some((Interaction::Press, Strength::Weak))
            } else if has(&["AXIncrement", "AXDecrement"]) {
                Some((Interaction::Adjust, Strength::Weak))
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(role: &str, subrole: Option<&str>, actions: &[&str]) -> Element {
        let mut e = Element::new(role);
        e.subrole = subrole.map(Into::into);
        e.actions = actions.iter().map(|s| s.to_string()).collect();
        e
    }

    #[test]
    fn subrole_wins() {
        assert_eq!(Kind::from_roles("AXCheckBox", Some("AXSwitch")), Kind::Switch);
        assert_eq!(Kind::from_roles("AXTextField", Some("AXSearchField")), Kind::SearchField);
        assert_eq!(Kind::from_roles("AXRadioButton", Some("AXTabButton")), Kind::Tab);
        assert_eq!(Kind::from_roles("AXWindow", Some("AXDialog")), Kind::Dialog);
        assert_eq!(Kind::from_roles("AXRow", Some("AXOutlineRow")), Kind::Row);
        assert_eq!(Kind::from_roles("AXCheckBox", None), Kind::CheckBox);
    }

    #[test]
    fn short_names() {
        assert_eq!(short_role("AXPopUpButton", None), "popup");
        assert_eq!(short_role("AXFancyWidget", None), "fancywidget");
        assert_eq!(short_role("Custom", None), "custom");
        assert_eq!(short_role("AXCheckBox", Some("AXSwitch")), "switch");
    }

    #[test]
    fn interactivity() {
        assert_eq!(interaction(&el("AXButton", None, &[])), Some((Interaction::Press, Strength::Strong)));
        assert_eq!(interaction(&el("AXTextField", None, &[])), Some((Interaction::Edit, Strength::Strong)));
        assert_eq!(
            interaction(&el("AXGroup", None, &["AXPress"])),
            Some((Interaction::Press, Strength::Weak))
        );
        assert_eq!(interaction(&el("AXGroup", None, &["AXShowMenu", "AXScrollToVisible"])), None);
        assert_eq!(interaction(&el("AXStaticText", None, &[])), None);
        assert_eq!(
            interaction(&el("AXValueIndicator", None, &["AXIncrement"])),
            Some((Interaction::Adjust, Strength::Weak))
        );
        assert_eq!(interaction(&el("AXRow", None, &[])), Some((Interaction::Select, Strength::Strong)));
    }

    #[test]
    fn special_roles_and_context() {
        assert_eq!(short_role("AXSecureTextField", None), "securefield");
        assert_eq!(short_role("AXTextField", Some("AXSecureTextField")), "securefield");
        assert_eq!(short_role("AXGroup", Some("AXLandmarkNavigation")), "navigation");
        assert_eq!(short_role("AXGroup", None), "group");
        assert_eq!(short_role("AXProgressIndicator", None), "progress");
        assert_eq!(Kind::from_roles("AXGroup", Some("AXApplicationDialog")), Kind::Dialog);
        assert_eq!(Kind::from_roles("AXDateField", None), Kind::TextField);
        assert!(is_secure(&el("AXSecureTextField", None, &[])));
        let mut cell = el("AXCell", None, &[]);
        cell.title = Some("14".into());
        assert_eq!(interaction_in(Kind::Cell, &cell, false), Some((Interaction::Select, Strength::Strong)));
        assert_eq!(interaction_in(Kind::Cell, &cell, true), None);
        assert_eq!(interaction(&cell), None);
    }

    #[test]
    fn categories_are_disjoint() {
        for k in [Kind::Button, Kind::Window, Kind::Group, Kind::ScrollBar, Kind::Text] {
            let flags = [
                k.is_control(),
                k.is_semantic_container(),
                k.is_layout() && k != Kind::Cell,
                k.is_chrome(),
                k.is_text(),
            ];
            assert_eq!(flags.iter().filter(|f| **f).count(), 1, "{k:?}");
        }
    }
}
