# Provider computer-use schemas: what was verified

Everything below was read from the providers' official documentation on **2026-11-29** (plain
HTTP fetches of the public docs pages; no model API was called and no API key was used). Where
the code relies on something the docs do not state, it is listed under "Not verified / our
choice" for that provider.

## Anthropic

Sources (all fetched 2026-11-29):

- Computer use tool — <https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool>
- Tool reference (client toolsets) — <https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-reference>
- Bash tool — <https://platform.claude.com/docs/en/agents-and-tools/tool-use/bash-tool>
- Text editor tool — <https://platform.claude.com/docs/en/agents-and-tools/tool-use/text-editor-tool>
- Vision (image limits) — <https://platform.claude.com/docs/en/build-with-claude/vision>
- Vision coordinates (resize helper) — <https://platform.claude.com/docs/en/build-with-claude/vision-coordinates>
- Streaming — <https://platform.claude.com/docs/en/build-with-claude/streaming>
- Beta Messages API reference — <https://platform.claude.com/docs/en/api/beta/messages/create>

### Tool versions

| `type` | Beta header | Models (per the docs) |
| --- | --- | --- |
| `computer_toolset_20260801` | none (GA) | Fable 5.2, Mythos 5.2, Opus 5.5, Sonnet 5.5, Haiku 5.5 (only form these accept on the Claude API / Google Cloud); also Fable 5.1/5, Mythos 5.1/5, Opus 5, Sonnet 5, Opus 4.8 |
| `computer_20251124` | `computer-use-2025-11-24` | Fable 5.1/5, Mythos 5.1/5, Opus 5, Sonnet 5, Opus 4.8, 4.7, 4.6, Sonnet 4.6, Opus 4.5. On Amazon Bedrock also the 5.2 / 5.5 models |
| `computer_20250124` | `computer-use-2025-01-24` | Sonnet 4.5, Haiku 4.5 (Opus 4.1, Sonnet 4, Opus 4 are retired) |

**Toolset entry**: `{"type": "computer_toolset_20260801"}` plus optional `configs`
(`{"<member>": {"enabled": bool, "defer_loading": bool}}`), `cache_control`, `allowed_callers`
(`["direct"]` only). It rejects `name`, `display_width_px`, `display_height_px`,
`display_number`, `enable_zoom`, `strict`, `input_examples`, and cannot share a request with a
`computer_20251124` entry or another tool named `computer`. A `tool_choice` of type `tool` that
names the toolset or a member is rejected.

**Legacy entries**: `{"type": "computer_20251124" | "computer_20250124", "name": "computer",
"display_width_px", "display_height_px", "display_number"?}`; `computer_20251124` also takes
`enable_zoom` (default `false`).

### Calls

- Toolset: `tool_use` blocks whose `name` is the member and which carry
  `"toolset_name": "computer"`; `input` holds only the member's parameters. Several per turn is
  a *batch action*: run in order, stop at the first failure.
- Legacy: one `tool_use` named `computer` with the action in `input.action`; "the remaining
  fields are unchanged".

The 17 members (toolset) / actions (legacy):

| Member | Input |
| --- | --- |
| `screenshot` | `{}` |
| `zoom` | `region: [x0, y0, x1, y1]` (not in `computer_20250124`; needs `enable_zoom` on `computer_20251124`) |
| `left_click`, `right_click`, `middle_click`, `double_click`, `triple_click` | `coordinate?: [x, y]`, `text?`: modifiers (`shift`, `ctrl`, `alt`, `super`, `+`-joined) |
| `left_click_drag` | `start_coordinate`, `coordinate`, `text?` |
| `mouse_move` | `coordinate` |
| `left_mouse_down`, `left_mouse_up` | `{}` (at the current cursor position) |
| `cursor_position` | `{}`; answer with text such as `X=512, Y=384` in screenshot pixels |
| `scroll` | `scroll_direction` (`up`/`down`/`left`/`right`), `scroll_amount` (wheel clicks), `coordinate?`, `text?` |
| `type` | `text` |
| `key` | `text` (key or `+`-joined combination, e.g. `Return`, `ctrl+s`, `alt+Tab`), `repeat?` 1..=100 (toolset only) |
| `hold_key` | `text`, `duration` seconds (≤ 300) |
| `wait` | `duration` seconds (≤ 300) |

Coordinates are in the pixel space of the full-display screenshots the client returns, origin
top-left, also after a `zoom`.

### Results

`{"type": "tool_result", "tool_use_id", "toolset_name": "computer", "content", "is_error"?}`.
`toolset_name` is mandatory on member results and must not appear on others. Content is a
string or a list of `text` / `image` blocks; images are
`{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "..."}}`.
Only `screenshot` and `zoom` need an image; `OK` suffices elsewhere. After a failure in a batch,
later blocks are answered with `is_error: true` and exactly
`Not executed: an earlier computer action in this turn failed.` A screenshot may be attached as
an extra `image` block on the last result of a batch that does not end with one.

### Image limits and scaling

- Visual tokens = `ceil(w/28) * ceil(h/28)`. High-resolution tier (Claude 4.7 and later, every
  toolset model): long edge ≤ 2576 px, ≤ 4784 tokens. Standard tier: ≤ 1568 px, ≤ 1568 tokens.
- The toolset does **not** downscale for you; an oversized image is rejected. `ScalePolicy`
  reproduces the docs' `resized_size` helper, including its worked examples
  (1075×1520 → 924×1307 standard; 1920×1080 → 1456×819 standard; 3840×2160 → 2576×1449 high).
- Max 8000×8000 px per image; above 20 images in a request each side must be ≤ 3000 px;
  ≤ 10 MB base64 per image (5 MB on Bedrock).
- Retina: "either downscale the screenshot by 2x before sending, or halve the coordinates".
  Recommended sizes: 1024×768 / 1280×720 / 1280×800 / 1366×768; avoid above 1920×1080.

### HTTP

`POST https://api.anthropic.com/v1/messages` with `x-api-key`, `anthropic-version: 2026-10-21`
(the version the current quick start sends; `2023-06-01` remains selectable), `content-type:
application/json`, and `anthropic-beta` only for the legacy tool versions. Companion tools:
`{"type": "bash_20250124", "name": "bash"}` (input `command` or `restart: true`) and
`{"type": "text_editor_20250728", "name": "str_replace_based_edit_tool", "max_characters"?}`
(commands `view` [`path`, `view_range?`], `str_replace` [`path`, `old_str`, `new_str`], `create`
[`path`, `file_text`], `insert` [`path`, `insert_line`, `insert_text`]); neither needs a beta
header.

Streaming events: `message_start`, `content_block_start`, `content_block_delta` (`text_delta`,
`input_json_delta`, `thinking_delta`, `signature_delta`), `content_block_stop`, `message_delta`
(`stop_reason`, cumulative `usage.output_tokens`), `message_stop`, `ping`, `error`. For toolset
members each `input` arrives as one complete `input_json_delta`.

### History and caching (from the "Manage screenshot history" section)

- One `cache_control` breakpoint after system prompt + tools, up to three more on the last
  `tool_result` of the most recent turns, at most one per turn.
- Prune old screenshots in batches (keep the last three, prune every 25 turns), never one per
  turn.
- **Do not prune client-side** on Fable 5.2/5.1, Mythos 5.2/5.1, Opus 5.5, Sonnet 5.5, Haiku
  5.5: removing an earlier screenshot invalidates every later thinking block. `anthropic::HistoryPolicy::
  for_model` therefore returns append-only for those models.

### Not verified / our choice

- The exact action list of `computer_20250124` is not enumerated on the current page (it defers
  to the API reference, which is schema-less for this tool). We accept the same action names as
  the toolset for every version and only gate `zoom` in the tool definition.
- Model identifiers used as defaults come from the docs page's `supportedModels` list and code
  samples (`claude-opus-5-5`); none was exercised against the live API.
- `output_config.effort`, `fallbacks`, and `context_management` request fields are passed
  through when the caller sets them; their shapes come from Anthropic's bundled API skill
  reference, not from the pages above.

## OpenAI

Sources (fetched 2026-11-29):

- Computer use guide — <https://developers.openai.com/api/docs/guides/tools-computer-use>
- Integration recipes — <https://developers.openai.com/api/docs/guides/tools-computer-use-integration>
- Responses API reference (create) — <https://developers.openai.com/api/reference/resources/responses/methods/create>
- Images and vision — <https://developers.openai.com/api/docs/guides/images-vision>
- Streaming — <https://developers.openai.com/api/docs/guides/streaming-responses>
- Prompt caching — <https://developers.openai.com/api/docs/guides/prompt-caching>

### Tool and calls

- GA tool: `{"type": "computer"}` (no other fields). Docs samples use model `gpt-6.2-sol`; the
  migration table names `gpt-6.1-sol`. For `gpt-6-astra` the docs recommend a code-execution
  harness instead, with the `computer` tool "still supported".
- Legacy preview: `{"type": "computer_use_preview", "display_width", "display_height",
  "environment": "windows"|"mac"|"linux"|"ubuntu"|"browser"}`, model `computer-use-preview`,
  `truncation: "auto"` required, one `action` per call.
- Output item: `{"type": "computer_call", "id", "call_id", "status", "pending_safety_checks":
  [{"id", "code"?, "message"?}], "actions": [...]}` (GA, ordered batch) or `"action": {...}`
  (preview).
- Actions: `click {x, y, button: left|right|wheel|back|forward, keys?}`,
  `double_click {x, y, keys?}`, `drag {path: [{x, y}, ...], keys?}`, `move {x, y, keys?}`,
  `scroll {x, y, scroll_x, scroll_y, keys?}`, `keypress {keys: [..]}`, `type {text}`, `wait`,
  `screenshot`. `keys` on mouse actions are modifiers held for that action. Key names arrive
  upper-case (`CTRL`, `ALT`, `META`, `CMD`, `ENTER`, `ARROWLEFT`, ...); the docs' helpers accept
  drag points as `[x, y]` pairs or `{x, y}` objects. `wait` has no duration (samples sleep 2 s).
  One wheel unit is treated as 100 px in the docs' desktop helper.

### Results

`{"type": "computer_call_output", "call_id", "output": {"type": "computer_screenshot",
"image_url": "data:image/png;base64,...", "detail": "original"},
"acknowledged_safety_checks"?: [{"id", "code"?, "message"?}]}`; the conversation continues with
`previous_response_id`. A screenshot is returned after every call.

### Image limits

`detail: "original"` is recommended. Patch-based models reject an image that needs more than
30,000 32-px patches after resizing; `original` allows up to 10,000 patches / 6000 px on
`gpt-5.5` and `gpt-5.4`. "When scaling down, we observe strong performance with 1440 × 900 and
1600 × 900 desktop resolutions."

### HTTP

`POST https://api.openai.com/v1/responses`, `Authorization: Bearer <key>`. Streaming events
used: `response.output_text.delta`, `response.output_item.done`, `response.completed`, `error`.

### Not verified / our choice

- The sizing table does not list `gpt-6.2-sol`; `ScalePolicy::openai()` uses long edge ≤ 1600 px
  and ≤ 10,000 32-px patches, the most conservative documented `original` budget.
- The docs define no error shape for `computer_call_output`. On a failed action we still return
  the screenshot and add a user `message` item with the error text.
- `response.failed` / `response.incomplete` stream events are handled by name from the API
  reference index, not from a documented example.
- Only the stateful (`previous_response_id`) conversation mode is implemented.

## Google Gemini

Sources (fetched 2026-11-29):

- Computer use — <https://ai.google.dev/gemini-api/docs/computer-use>
- Interactions API guide — <https://ai.google.dev/gemini-api/docs/interactions>
- Interactions API reference — <https://ai.google.dev/api/interactions-api>

### Tool and calls

Computer use is documented on the **Interactions API** (`POST
https://generativelanguage.googleapis.com/v1/interactions`, header `x-goog-api-key`), not
`generateContent`.

- Tool: `{"type": "computer_use", "environment": "browser"|"mobile"|"desktop",
  "excluded_predefined_functions"?: [..], "enable_prompt_injection_detection"?: bool,
  "disabled_safety_policies"?: [..]}`. No display size is sent.
- Models: `gemini-4-carbon`, `gemini-4-argon`, `gemini-4-neon`, `gemini-4-hydrogen`,
  `gemini-3.8-flash`, `gemini-3.5-flash-lite`, `gemini-3-flash-preview`.
- Response `steps`: `{"type": "function_call", "id", "name", "arguments": {...}}`,
  `{"type": "model_output", "content": [{"type": "text", "text"}]}`, thought steps.
- Coordinates are integers **0–999** on a normalized 1000×1000 grid; every action also carries
  `intent` and may carry `safety_decision: {"decision": "require_confirmation", "explanation"}`.

Desktop environment functions: `click`, `double_click`, `triple_click`, `middle_click`,
`right_click`, `mouse_down`, `mouse_up`, `move` (all `x`, `y`); `type {text, press_enter?}`
(the docs' sample also accepts optional `x`, `y` and clears the field first);
`drag_and_drop {start_x, start_y, end_x, end_y}`; `wait {seconds?=1}`; `press_key {key}`;
`key_down {key}`; `key_up {key}`; `hotkey {keys: [..]}`; `take_screenshot`;
`scroll {x, y, direction, magnitude_in_pixels?=300 (0-999)}`. Browser adds `go_back`,
`go_forward`, `navigate {url}`; mobile adds `open_app {app_name}`, `list_apps`,
`long_press {x, y, seconds?=2}`.

### Results

`{"type": "function_result", "name", "call_id", "result": [{"type": "text", "text": "<json>"},
{"type": "image", "data": "<base64>", "mime_type": "image/png"}]}`; one per call, in the next
request's `input`, continued with `previous_interaction_id`. Errors go in the JSON text as
`{"error": "..."}`; a confirmed safety decision is echoed as `"safety_acknowledgement": true`.

Streaming events: `interaction.created`, `interaction.status_update`, `step.start`,
`step.delta` (`text`, `arguments_delta`, ...), `step.stop`, `interaction.completed`, `error`.
Usage fields: `total_input_tokens`, `total_output_tokens`, `total_cached_tokens`.

### Not verified / our choice

- `magnitude_in_pixels` is documented as "a pixel distance" with range 0–999; we treat it as
  grid units along the scroll axis (so 300 is 30% of the screen).
- The docs give no screenshot size limit for Gemini; `ScalePolicy::gemini()` caps the long edge
  at 1440 px (the docs' sample screen is 1440×900).
- The docs' denormalize helper is `int(x / 1000 * width)`; we map a grid cell to its centre.
- Browser-only (`navigate`, `go_back`, `go_forward`) and mobile-only functions are mapped where
  macOS has an equivalent (`navigate`/`open_app` via `AppControl`) and otherwise reported to the
  model as unsupported.
- How `type` should behave on desktop when the sample's "clear the field first" step is skipped
  is not specified; clearing is opt-in (`GeminiOptions::clear_before_typing`).
- Only the stateful (`previous_interaction_id`) conversation mode is implemented.
