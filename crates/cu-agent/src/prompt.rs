//! A system prompt that makes a model spend few turns: plan the whole task, send every action
//! it is already sure of in one turn, and never wait or re-check through the GUI what the
//! results already say.
//!
//! Model latency is paid per turn, so the turn count is the largest term in a task's
//! wall-clock time; nothing the loop does around the model can win back a wasted turn. The
//! text here states the facts of this loop a model cannot know by itself (the screenshot
//! arrives after the screen has settled, a turn's calls run in order and stop at the first
//! failure, an unchanged screen is reported in words) and what follows from them.

/// What the prompt should describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptOptions {
    /// The model has the provider's pixel-based computer tool.
    pub computer_tool: bool,
    /// The model has the [`crate::fast`] tools (`observe`, `act`, `find`, `wait_for`).
    pub fast_tools: bool,
    /// What it is driving, for the opening line. Defaults to the platform this is built for
    /// ("a Mac", "a Windows PC").
    pub platform: String,
    /// Appended as its own paragraph (task-specific rules, credentials policy, ...).
    pub extra: Option<String>,
}

impl Default for PromptOptions {
    fn default() -> Self {
        Self { computer_tool: true, fast_tools: false, platform: default_platform().into(), extra: None }
    }
}

/// What this build drives: "a Mac", "a Windows PC", else "a computer".
fn default_platform() -> &'static str {
    if cfg!(windows) {
        "a Windows PC"
    } else if cfg!(target_os = "macos") {
        "a Mac"
    } else {
        "a computer"
    }
}

impl PromptOptions {
    /// Both tool sets: the fast tools for everything the accessibility tree exposes, the
    /// computer tool for what only pixels show.
    pub fn with_fast_tools() -> Self {
        Self { fast_tools: true, ..Self::default() }
    }
}

const COMMON: &str = "\
Each model turn costs seconds; actions cost milliseconds. Work in as few turns as you can:

- Before your first action, plan the whole task from what you can see. Then send every step \
you are already sure of in a single turn. Calls in one turn run in order, and if one fails the \
rest are skipped and you are told which, so batching is safe.
- Only end a turn early when you need to see the result before you can decide what comes \
next (an unfamiliar dialog, a search whose results you must read).
- Never wait for a fixed time. Every result is taken after the screen has stopped changing; \
it already shows the outcome. Wait only for something specific that is still loading.
- Do not re-check your work with extra screenshots or clicks. The results tell you what \
changed; \"no visible change\" means the action did nothing, so try something else instead of \
repeating it.
- Prefer the keyboard: shortcuts, typing a path or a name, Return to confirm, Tab to move \
between fields. It needs no coordinates and cannot miss.
- When the task is done, say so in one or two sentences and stop. No summary of the steps.";

const COMPUTER: &str = "\
With the computer tool, coordinates are pixels in the most recent screenshot. A turn that ends \
with an action gets a fresh screenshot attached automatically: never call screenshot or wait \
just to see the result. Several clicks, keys and typed strings can go in one turn when the \
layout will not shift under them (filling a form, a menu path, a dialog you can see).";

const FAST: &str = "\
Prefer `act` over pixel clicks whenever the element has a name. One `act` call takes a whole \
script: address elements by the text you can see (\"Save\", \"File name\") or by mark number, \
mix in `key` and `type` steps, and put a `wait_for` step wherever the next element only \
appears after something loads. A step whose target is not on screen yet waits briefly for it \
to appear, so a dialog flow (open, fill, confirm, check) fits in one call. The call stops at \
the first step that fails and returns the UI as it is at that point, so you can continue from \
there. Finish a script with a `wait_for` on the text or element that proves it worked, \
instead of checking in another turn.";

/// The system prompt for `options`.
pub fn system_prompt(options: &PromptOptions) -> String {
    let mut out = format!("You are operating {} for the user through tools.\n\n{COMMON}", options.platform);
    if options.fast_tools {
        out.push_str("\n\n");
        out.push_str(FAST);
    }
    if options.computer_tool {
        out.push_str("\n\n");
        out.push_str(COMPUTER);
    }
    if let Some(extra) = options.extra.as_deref().filter(|e| !e.trim().is_empty()) {
        out.push_str("\n\n");
        out.push_str(extra.trim());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_stable_and_covers_the_tools_offered() {
        let plain = system_prompt(&PromptOptions::default());
        // Byte-stable: it sits at the front of the cached prefix.
        assert_eq!(plain, system_prompt(&PromptOptions::default()));
        assert!(plain.contains("as few turns as you can") && plain.contains("computer tool"));
        assert!(!plain.contains("`act`"));
        let both = system_prompt(&PromptOptions::with_fast_tools());
        assert!(both.contains("`act`") && both.contains("wait_for") && both.contains("computer tool"));
        let fast_only = system_prompt(&PromptOptions {
            computer_tool: false,
            extra: Some("  Never open Mail. ".into()),
            ..PromptOptions::with_fast_tools()
        });
        assert!(!fast_only.contains("computer tool") && fast_only.ends_with("Never open Mail."));
    }
}
