//! Role classification: what an accessibility element *is* and whether an agent can act on it.
//!
//! macOS reports roles like `AXButton` plus an optional subrole (`AXSwitch`, `AXSearchField`,
//! `AXTabButton`, ...). [`Kind`] folds the pair into one small enum with a short, model-friendly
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
            Some("AXDialog" | "AXSystemDialog") => return Kind::Dialog,
            Some("AXOutlineRow" | "AXTableRow") if role == "AXRow" => return Kind::Row,
            _ => {}
        }
        match role {
            "AXButton" | "AXMenuButton" | "AXDockItem" => Kind::Button,
            "AXLink" => Kind::Link,
            "AXTextField" | "AXSecureTextField" => Kind::TextField,
            "AXTextArea" => Kind::TextArea,
            "AXSearchField" => Kind::SearchField,
            "AXCheckBox" => Kind::CheckBox,
            "AXSwitch" | "AXToggle" => Kind::Switch,
            "AXRadioButton" => Kind::Radio,
            "AXTab" => Kind::Tab,
            "AXPopUpButton" => Kind::PopUp,
            "AXComboBox" => Kind::ComboBox,
            "AXSlider" => Kind::Slider,
            "AXIncrementor" | "AXStepper" => Kind::Stepper,
            "AXMenuItem" => Kind::MenuItem,
            "AXMenuBarItem" => Kind::MenuBarItem,
            "AXDisclosureTriangle" => Kind::Disclosure,
            "AXColorWell" => Kind::ColorWell,
            "AXRow" => Kind::Row,
            "AXCell" => Kind::Cell,
            "AXStaticText" => Kind::Text,
            "AXHeading" => Kind::Heading,
            "AXImage" => Kind::Image,
            "AXApplication" => Kind::Application,
            "AXWindow" | "AXDrawer" | "AXPopover" => Kind::Window,
            "AXSheet" => Kind::Sheet,
            "AXDialog" => Kind::Dialog,
            "AXToolbar" => Kind::Toolbar,
            "AXTabGroup" => Kind::TabGroup,
            "AXList" | "AXRadioGroup" => Kind::List,
            "AXTable" | "AXGrid" => Kind::Table,
            "AXOutline" | "AXBrowser" => Kind::Outline,
            "AXMenu" => Kind::Menu,
            "AXMenuBar" => Kind::MenuBar,
            "AXWebArea" => Kind::WebArea,
            "AXGroup"
            | "AXLayoutArea"
            | "AXLayoutItem"
            | "AXUnknown"
            | "AXMatte"
            | "AXRuler"
            | "AXRulerMarker"
            | "AXLevelIndicator"
            | "AXRelevanceIndicator"
            | "AXBusyIndicator"
            | "AXProgressIndicator"
            | "" => Kind::Group,
            "AXScrollArea" => Kind::ScrollArea,
            "AXSplitGroup" => Kind::SplitGroup,
            "AXScrollBar" => Kind::ScrollBar,
            "AXSplitter" => Kind::Splitter,
            "AXValueIndicator" => Kind::ValueIndicator,
            "AXGrowArea" | "AXHandle" => Kind::GrowArea,
            "AXColumn" => Kind::Column,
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
pub fn short_role(role: &str, subrole: Option<&str>) -> Cow<'static, str> {
    match Kind::from_roles(role, subrole).name() {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(role.strip_prefix("AX").unwrap_or(role).to_ascii_lowercase()),
    }
}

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
    let strong = |i| Some((i, Strength::Strong));
    match kind {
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
