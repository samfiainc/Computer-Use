# Provider computer-use schemas: what was verified

Everything below was read from the providers' official documentation on **2026-11-29** (plain
HTTP fetches of the public docs pages; no model API was called and no API key was used). Where
the code relies on something the docs do not state, it is listed under "Not verified / our
choice" for that provider.

A second, independent pass on the same day re-read every page below (the Markdown variants:
`…/computer-use-tool.md`, `…/vision.md`, `…/tools-computer-use.md`,
`…/tools-computer-use-integration.md`, `…/images-vision.md`, `…/computer-use.md`,
`…/interactions-api.md`, `…/image-understanding.md`) plus the providers' open-source type
definitions and reference code: `openai/openai-python` `src/openai/types/responses/`
(`computer_action.py`, `computer_tool.py`, `computer_use_preview_tool.py`,
`response_computer_tool_call.py`, `response_computer_tool_call_output_screenshot_param.py`,
`response_input_param.py`, `response_status.py`) and `google/computer-use-preview`
(`agent.py`). Its findings and fixes are listed in [Second pass](#second-pass-discrepancies-and-fixes)
at the end; the per-provider sections have been updated to match.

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
- Max 8000×8000 px per image; above 20 images in a request (counting every resent image and
  images inside `tool_result`s) each side must be ≤ 3000 px — both tiers' long-edge limits are
  below that, so `ScalePolicy`-sized screenshots always pass; ≤ 10 MB base64 per image on the
  Claude API and Google-managed Vertex (5 MB on Amazon Bedrock; the vision page's platform notes
  also say 5 MB for Google-managed, so the executor's default per-image cap is 5 MiB);
  ≤ 600 images per request (100 on models with a 200k-token context window); 128 MB per
  request on the first-party API.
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
  for_model` therefore returns append-only for those models. The docs' alternatives are to
  resize screenshots, use on-demand compaction, or — if pruning anyway — set
  `prefix_mismatch_behavior: "drop_block"` (works only with adaptive thinking on Sonnet 5.5 /
  Haiku 5.5); the client does none of these itself (`extra_body` passes the field through) and
  instead ends the run with `StopReason::ContextBudget` when an append-only conversation
  outgrows `AnthropicConfig::max_images` / `max_context_tokens`.
- Within a batch, cache markers on several blocks act as one breakpoint but each counts toward
  the limit of four; the request builder places at most one per turn and counts any markers the
  caller already put on tools or messages.

### Latency-related request features (checked 2026-11-29)

Read from `platform.claude.com/docs/en/build-with-claude/{prompt-caching,fast-mode,message-threads}.md`
and `.../agents-and-tools/tool-use/fine-grained-tool-streaming.md`. Nothing here was
exercised against the live API.

- **Prompt caching**: at most four breakpoints; each reads the longest earlier entry within
  20 positions (a run of consecutive `tool_result` blocks is one position); `tool_result` and
  image blocks may carry `cache_control`; a top-level `cache_control` places one breakpoint
  on the last cacheable block automatically (a 400 on Bedrock's `bedrock-runtime`). The
  client's explicit placement (system prompt, plus the last tool result of the three most
  recent tool turns) stays within all of these; a thread uses the top-level form.
- **Fast mode**: top-level `speed: "fast"`, no beta header on Claude Opus 5.5 and Claude
  Fable 5.2 (`fast-mode-2026-02-01` on Opus 5 / 4.8); output speed only, own rate limit, own
  cache. `AnthropicConfig::speed`.
- **Message threads** (beta `message-threads-2026-08-12` on every request): `thread:
  {"type": "create"}` with the full conversation, then `{"type": "continue",
  "previous_message_id"}` with only the new messages and without `system` / `tools`;
  `error.details.error_code` of `thread_not_found` (404), `thread_already_continued`,
  `thread_continue_in_flight` means replay in a new create request; `thread_not_found` again
  right after a replay, or `thread_unsupported_request`, means go on without a thread; do
  not continue after a refusal or a server-side fallback; continue only after
  `message_stop`. `AnthropicConfig::threads` implements exactly this.
- **Fine-grained tool streaming** (`eager_input_streaming`) is not used: calls run only once
  their input is complete, and the field cannot be combined with the computer toolset via
  the legacy header.

### Stop reasons

`tool_use`, `end_turn`, `stop_sequence`, `max_tokens`, `model_context_window_exceeded`,
`refusal` (with `stop_details.category`), and `pause_turn` (a server-side tool loop paused; the
client re-sends the conversation unchanged, up to `MAX_PAUSE_CONTINUATIONS` times, and merges
the turns).

### Not verified / our choice

- The exact action list of `computer_20250124` is still not enumerated anywhere current: the
  computer use page's "Earlier tool versions" table gives only the beta header and models, and
  the beta Messages API reference documents the tool *definition* fields, not the actions. We
  accept the same action names as the toolset for every version (unknown names are reported
  to the model as errors) and only gate `zoom` in the tool definition.
- On Amazon Bedrock (Mantle) the toolset row lists Fable 5.1/5, Mythos 5.1/5, Opus 5.5/5,
  Sonnet 5.5/5, Haiku 5.5 and Opus 4.8 but not Fable 5.2 / Mythos 5.2, which the same page says
  accept `computer_20251124` there. `ComputerToolVersion::for_model` targets the Claude API and
  returns the toolset for them; Bedrock callers on those two models should set
  `tool_version` explicitly.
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
- Actions (exactly nine, per the SDK's `ComputerAction` union; coordinates are integers):
  `click {x, y, button: left|right|wheel|back|forward, keys?}`,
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
`previous_response_id`. A screenshot is returned after every call. The SDK's
`ComputerCallOutput` also has optional `id` and `status` (`in_progress` / `completed` /
`incomplete`), and the screenshot may be a `file_id` instead of `image_url`; `detail` is not in
the SDK type, but every docs sample sends it (Go and Java add it as an extra field).

Response `status`: `completed`, `failed`, `in_progress`, `cancelled`, `queued`, `incomplete`.
The client maps `failed` to `AgentError::Api`, `incomplete` with
`incomplete_details.reason == "content_filter"` to a refusal, other `incomplete` to
`MaxTokens`, and a `refusal` content part in a `message` item to a refusal.

### Image limits

`detail: "original"` is recommended ("avoid using `high` or `low` image detail for computer use
tasks"). Patch-based models reject an image that needs more than 30,000 32-px patches after
resizing (rejected, not resized); `original` allows up to 10,000 patches / 6000 px on `gpt-5.5`
and `gpt-5.4`, and preserves dimensions up to 65,535 px on `gpt-6-astra` and `gpt-5.6-*`.
"When scaling down, we observe strong performance with 1440 × 900 and 1600 × 900 desktop
resolutions." Requests may carry up to 512 MB and 1,500 images; no per-image byte limit is
documented.

### HTTP

`POST https://api.openai.com/v1/responses`, `Authorization: Bearer <key>`. Streaming events
used: `response.output_text.delta`, `response.output_item.done`, `response.completed`, `error`.

### Not verified / our choice

- The sizing table does not list `gpt-6.2-sol`; `ScalePolicy::openai()` uses long edge ≤ 1600 px
  and ≤ 10,000 32-px patches, the most conservative documented `original` budget.
- The docs define no error shape for `computer_call_output`, and the second pass confirmed the
  SDK type has none (only the optional item `status`). On a failed action we still return the
  screenshot and add a user `message` item with the error text (also used for notes such as
  stuck-detection warnings).
- `response.failed` / `response.incomplete` stream events are handled by name from the API
  reference index and the SDK's stream event union, not from a documented example.
- Retry timing: the docs pages read do not specify headers; the transport honours
  `retry-after-ms` and `retry-after` (seconds) when present, as OpenAI's SDKs do.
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

Desktop environment functions (all also take `intent: str`): `click`, `double_click`, `triple_click`, `middle_click`,
`right_click`, `mouse_down`, `mouse_up`, `move` (all `x`, `y`); `type {text, press_enter?}`
(the docs' sample also accepts optional `x`, `y` and clears the field first);
`drag_and_drop {start_x, start_y, end_x, end_y}`; `wait {seconds?=1}`; `press_key {key}`;
`key_down {key}`; `key_up {key}`; `hotkey {keys: [..]}`; `take_screenshot`;
`scroll {x, y, direction, magnitude_in_pixels?=300 (0-999)}`. Browser adds `go_back`,
`go_forward`, `navigate {url}`; mobile adds `open_app {app_name}`, `list_apps`,
`long_press {x, y, seconds?=2}`.

`safety_decision.decision` is `regular`/allowed, `require_confirmation`, or blocked; safety
policy categories for `disabled_safety_policies` are documented upper-case
(`FINANCIAL_TRANSACTIONS`, `DATA_MODIFICATION`, ...) but sent lower-case in every sample
(`"data_modification"`).

Google's reference implementation (`google/computer-use-preview`, `agent.py`) also handles the
earlier models' function names — `open_web_browser`, `click_at`, `hover_at`, `type_text_at
{x, y, text, press_enter?, clear_before_typing?=true}`, `scroll_document {direction}`,
`scroll_at {x, y, direction, magnitude?=800}`, `wait_5_seconds`, `search`, `key_combination
{keys: "Control+A"}` — reads `magnitude` (default 800) rather than `magnitude_in_pixels` for
`scroll`, and spells `drag_and_drop`'s arguments `x, y, destination_x, destination_y`. All of
these are accepted as aliases (`gemini::LEGACY_FUNCTIONS`).

### Results

`{"type": "function_result", "name", "call_id", "result": [{"type": "text", "text": "<json>"},
{"type": "image", "data": "<base64>", "mime_type": "image/png"}]}`; one per call, in the next
request's `input`, continued with `previous_interaction_id`. Errors go in the JSON text as
`{"error": "..."}`; a confirmed safety decision is echoed as `"safety_acknowledgement": true`.

Streaming events (field `event_type`): `interaction.created`, `interaction.status_update`,
`step.start`, `step.delta` (`text`, `arguments_delta` with string `arguments`, ...),
`step.stop`, `interaction.completed`, `error`. Usage fields: `total_input_tokens`,
`total_output_tokens`, `total_cached_tokens`, `total_thought_tokens`, `total_tokens`.

Interaction `status`: `in_progress`, `requires_action`, `completed`, `failed`, `cancelled`,
`incomplete` (e.g. max tokens), `requires_continuation` ("the next request should set the
continuation_token to the one returned by this request"). The client maps `failed` to
`AgentError::Api`, `incomplete` to `MaxTokens`, and follows `requires_continuation`
automatically (up to `MAX_CONTINUATIONS` times), merging text, calls and usage.

When several function calls arrive in one turn, the docs' loop executes them all, captures
**one** screenshot, and attaches it to every `function_result` (with the current URL in the JSON
for browsers); the executor does the same.

Limits: inline data limits the whole request to 20 MB; up to 3,600 images per request; images
cost 258 tokens per 768×768 tile (`media_resolution` caps tokens per image). Every request of a
turn carries the shared screenshot once per call, so keep screenshots well under
`20 MB / calls` (a 1440-px PNG of a desktop is typically 0.3–1.5 MB).

### Not verified / our choice

- `magnitude_in_pixels` is documented as "a pixel distance" with range 0–999; Google's
  reference implementation denormalizes it like a coordinate along the scroll axis, so we treat
  it as grid units (300 is 30% of the screen). *Resolved by the reference code; the docs page
  alone does not settle it.*
- The docs give no per-image pixel or byte limit for Gemini beyond the 20 MB request limit;
  `ScalePolicy::gemini()` caps the long edge at 1440 px (the docs' sample screen is 1440×900).
- `requires_continuation` follow-ups send `previous_interaction_id` and the token with **no**
  `input`; the reference does not say whether `input` may or must be repeated.
- `search` opens `https://www.google.com`, as the reference implementation's browser does.
- The docs' denormalize helper is `int(x / 1000 * width)`; we map a grid cell to its centre.
- Browser-only (`navigate`, `go_back`, `go_forward`) and mobile-only functions are mapped where
  macOS has an equivalent (`navigate`/`open_app` via `AppControl`) and otherwise reported to the
  model as unsupported.
- How `type` should behave on desktop when the sample's "clear the field first" step is skipped
  is not specified; clearing is opt-in (`GeminiOptions::clear_before_typing`).
- Only the stateful (`previous_interaction_id`) conversation mode is implemented.

## Second pass: discrepancies and fixes

Found by re-reading the sources above on 2026-11-29 against what the crate emitted or accepted.
No live API call was made in either pass.

| # | Provider | What the crate did | What the sources say | Fix |
| --- | --- | --- | --- | --- |
| 1 | Anthropic | `stop_reason: "pause_turn"` fell through to "other", which the loop treated as completion | `pause_turn` means a server-side tool loop paused; re-send to resume | The client re-sends automatically and merges the turns |
| 2 | Anthropic | Image count per request unchecked | ≤ 600 images (100 on 200k-context models); > 20 images tightens per-side limits to 3000 px | `AnthropicConfig::max_images` (`max_images_for_model`), pruning when allowed, `StopReason::ContextBudget` otherwise; constants `MANY_IMAGES_*` |
| 3 | Anthropic | Per-image byte size unchecked | ≤ 10 MB base64 (5 MB Bedrock / Google-managed notes) | `ExecutorConfig::max_image_base64_bytes` (default 5 MiB) shrinks and re-encodes, keeping the coordinate map in step |
| 4 | Anthropic | Cache breakpoints counted only its own markers | At most four per request, markers within a batch each count | Builder counts caller-placed markers and stays within four |
| 5 | Anthropic | A retried request re-appended the turn's input to the history (duplicate `tool_result`s → 400) | — (client bug found in review) | Failed sends roll the history back |
| 6 | Anthropic | Bedrock toolset availability for Fable 5.2 / Mythos 5.2 | Not listed for the toolset on Bedrock (Mantle) | Recorded as an assumption; set `tool_version` explicitly there |
| 7 | OpenAI | `status: "failed"` was a normal turn; `incomplete` was always `MaxTokens`; `refusal` parts were plain text | Statuses `failed`, `incomplete` (`incomplete_details.reason`: `max_output_tokens`, `content_filter`), refusal content parts | `failed` → `AgentError::Api`; `content_filter` and refusal parts → `TurnStop::Refusal` |
| 8 | OpenAI | `computer_call_output` assumed to have no status | SDK type has optional `id`, `status`; screenshot may be `file_id`; `detail` absent from the SDK type but sent by every sample | Documented; behaviour unchanged |
| 9 | OpenAI | Sizing for `gpt-6.2-sol` | Not in the sizing table; 30,000-patch hard limit; 512 MB / 1,500 images per request | Conservative `ScalePolicy::openai()` kept (assumption recorded) |
| 10 | Gemini | `requires_continuation` and `incomplete` statuses not handled (treated as completion / "other") | Both documented on the Interaction resource | Automatic continuation with `continuation_token`; `incomplete` → `MaxTokens`; `failed` → error |
| 11 | Gemini | Each call of a multi-call turn captured its own screenshot | Docs loop: execute all, capture once, attach to every result | One shared capture per turn (`Executor::begin_turn` / `finish_turn`) — also faster |
| 12 | Gemini | Only `magnitude_in_pixels`; only `start_*`/`end_*` drag args; earlier models' function names rejected | Reference implementation reads `magnitude` (default 800), `x, y, destination_x, destination_y`, and the legacy names | All accepted as aliases |
| 13 | Gemini | Scroll magnitude units were an open question | Reference implementation denormalizes magnitude like a coordinate | Grid-unit interpretation confirmed |
| 14 | Gemini | 429 retry delay ignored | Google errors carry `google.rpc.RetryInfo.retryDelay` | Parsed by `transport::retry_after` |
| 15 | All | `Retry-After` ignored; retries used a fixed doubling schedule | Servers send `retry-after` / `retry-after-ms` on 429/529/503 | `Transport::send_with_headers` (defaulted), `ModelClient::retry_after`, capped by `Limits::max_retry_wait` |
| 16 | All | Keys / buttons pressed in one call (`key_down`, `mouse_down`, `left_mouse_down`) and never released stayed down after an error, interrupt or the end of the run | — (review finding) | Tracked by the executor and released (plus `InputDriver::release_all`) on any run exit and after a failed turn |

Confirmed unchanged (matches the sources): toolset member names and inputs, `repeat`, the halt
text, `toolset_name` echo rules, `configs`, rejected legacy fields, beta headers and model
tables, `anthropic-version: 2026-10-21`, the high-resolution / standard tiers and the resize
helper's worked examples; OpenAI's tool entries, the nine actions and their fields, key names in
the docs' helpers, 100-px wheel units, `previous_response_id`; Gemini's endpoint
(`/v1/interactions`), tool entry fields, environments, predefined functions and arguments,
0–999 grid and denormalize formula, `function_result` shape, `safety_acknowledgement: true`,
model list and default model.
