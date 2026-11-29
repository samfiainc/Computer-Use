//! The provider-neutral fast tools declared without any vendor computer-use tool, in each
//! provider's request shape, and driven end to end by the agent loop over a scripted model.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::*;
use cu_agent::anthropic::{self, AnthropicConfig};
use cu_agent::fast::{self, FastTools};
use cu_agent::gemini::{self, GeminiConfig};
use cu_agent::openai::{self, OpenAiConfig};
use cu_agent::{
    Agent, AgentError, CustomResult, ModelClient, ModelTurn, StopReason, ToolCall, TurnInput, TurnStop, Usage,
};
use cu_core::mock::InputEvent;
use cu_core::ElementId;
use serde_json::{json, Value};

#[test]
fn requests_declare_only_the_fast_tools() {
    let mut config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    config.include_computer_tool = false;
    config.extra_tools = fast::anthropic_tools();
    let request = anthropic::build_request(&config, &[json!({"role": "user", "content": "hi"})]);
    let tools = request.body["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, fast::NAMES);
    assert!(tools.iter().all(|t| t.get("type").is_none() && t["input_schema"]["type"] == "object"));
    assert!(request.header("anthropic-beta").is_none());

    let mut config = OpenAiConfig::new("k", openai::DEFAULT_MODEL);
    config.include_computer_tool = false;
    config.extra_tools = fast::openai_tools();
    let request = openai::build_request(&config, json!("hi"), None);
    let tools = request.body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    assert_eq!(tools[1]["type"], "function");
    assert_eq!(tools[1]["name"], "act");
    assert_eq!(tools[1]["parameters"]["required"], json!(["actions"]));

    let mut config = GeminiConfig::new("k", gemini::DEFAULT_MODEL);
    config.include_computer_tool = false;
    config.extra_tools = fast::gemini_tools();
    let request = gemini::build_request(&config, json!("hi"), None);
    let tools = request.body["tools"].as_array().unwrap();
    assert!(tools.iter().all(|t| t["type"] == "function"));
    // The fast tool names never collide with Gemini's predefined computer-use functions.
    for name in fast::NAMES {
        let call: gemini::FunctionCall =
            serde_json::from_value(json!({"name": name, "arguments": {}})).unwrap();
        assert!(!call.is_predefined(), "{name}");
    }
}

/// A model that observes, then acts on the marks it was shown, then finishes.
struct MarkReader {
    step: usize,
    seen: Rc<RefCell<Vec<String>>>,
}

impl ModelClient for MarkReader {
    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        if let TurnInput::ToolOutputs(outputs) = &input {
            for output in outputs {
                self.seen.borrow_mut().push(output.to_json()["content"].to_string());
            }
        }
        self.step += 1;
        let call = |name: &str, input: Value| {
            ToolCall::Anthropic(
                serde_json::from_value(json!({"type": "tool_use", "id": format!("f{}", self.step), "name": name, "input": input}))
                    .unwrap(),
            )
        };
        let (calls, stop) = match self.step {
            1 => (vec![call("observe", json!({}))], TurnStop::ToolUse),
            2 => {
                // Read the mark numbers out of the observation text, as a model would.
                let text = self.seen.borrow().last().cloned().unwrap_or_default();
                let number = |label: &str| -> u64 {
                    let at = text.find(label).unwrap();
                    let open = text[..at].rfind('[').unwrap();
                    text[open + 1..].split(']').next().unwrap().parse().unwrap()
                };
                let (field, ok) = (number("textfield"), number("button \\\"OK"));
                (
                    vec![call("act", json!({"actions": [{"type": "Ada", "into": field}, {"click": ok}]}))],
                    TurnStop::ToolUse,
                )
            }
            _ => (Vec::new(), TurnStop::EndTurn),
        };
        Ok(ModelTurn {
            text: format!("step {}", self.step),
            calls,
            usage: Usage::default(),
            stop,
            raw: Value::Null,
        })
    }
}

#[test]
fn agent_loop_runs_on_fast_tools_alone() {
    let (mock, executor, _) = rig(quiet_config());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut tools = FastTools::new(executor.clone());
    let mut agent = Agent::new(MarkReader { step: 0, seen: seen.clone() }, executor)
        .handle_custom_tools_with(move |call| {
            tools.handle_call(call).unwrap_or_else(|| CustomResult::error("unknown tool"))
        });
    agent.initial_screenshot = false;
    mock.take_events();
    let outcome = agent.run("Enter Ada and press OK.").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 3));
    // No screenshot was ever needed: two accessibility actions and one typed string.
    assert_eq!(
        mock.events(),
        [
            InputEvent::Focus(ElementId::new("mock:field")),
            InputEvent::TypeText("Ada".into()),
            InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() },
        ]
    );
    let seen = seen.borrow();
    assert!(seen[0].contains("button"), "{}", seen[0]);
    assert!(seen[1].contains("ok: 2 action(s) done"), "{}", seen[1]);
}
