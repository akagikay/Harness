# Changelog

All notable changes to Harness are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- **Model call deadline: now idle-based (600s of silence)**: the per-call budget
  used to be a TOTAL bound, so a reasoning model streaming thinking tokens (or
  writing a long reply) could be cut off mid-generation with "Model call
  deadline exceeded after 180s without a completed reply". The watchdog now
  re-arms on every streamed event: an actively generating call is never cut
  however long it runs, and a stream that goes silent for 600s - a wedged
  stream, not a slow one - fails instead of hanging the session. The shared
  budget (client retry sleeps, runner backoffs, the outer retry loop) follows
  the same sliding window.

## [1.9.1] - 2026-12-25

Smoother onboarding, cleaner provider and model management, optional API keys
with soft auth warnings, and reliable click-outside dismissal on every model
picker.

### Added

- **Onboarding stepper & preset chips**: visual 3-step progress bar (Welcome,
  Provider, Workspace), server-backed quick-pick preset chips (`GET
  /api/providers/presets`) with offline fallback, dynamic local/remote key
  guidance, and a Step 3 summary showing the configured provider and model.
- **Provider model search & default selection**: filter box for providers with
  large model lists, highlighted default-model row, double-click to set
  default, and a "Use as default" button inside the model spec pane.
- **Optional API keys & soft auth errors**: keyless local and remote endpoints
  are accepted end-to-end; rejected keys (401/403) surface as non-fatal
  warnings (`fatal: false`) with an amber footer and a route back to provider
  settings instead of a hard task failure.
- **Provider add card polish**: quick-pick preset chips grouped by category,
  live derived provider ID preview, smooth scroll-into-view on open, and clean
  preset/chip reset after saving.

### Fixed

- **Model picker click-outside & Escape**: clicking outside `#model-popover`
  now closes it (and its thinking-effort submenu) everywhere, including inside
  modals whose cards stop click propagation; pressing `Escape` dismisses the
  picker before any enclosing modal.
- **Provider model list sync**: replaced two calls to undefined
  `refreshRemoteModels()` in `saveNewProvider` / `saveSelectedProvider` with
  `fetchRemoteModels()`; fetching or testing models in the provider editor now
  updates the provider's model list and card counts immediately.
- **Deleting the selected provider** now clears the detail pane instead of
  leaving stale details on screen.
- **Provider ID field** in the edit pane is now read-only to match server
  PATCH semantics.
- **Onboarding test connection** now uses `/api/providers/test` for normalized
  base URLs, latency, actionable hints, and soft auth warnings; saved
  providers receive a human-readable display name instead of a raw preset id.
- **Model context window**: stopped guessing `max_context_tokens` from model
  family names or id tokens; `infer_known_model_context_window` now returns
  only what the provider API actually reports (including nested `architecture`
  metadata), showing `ctx ?` when omitted.
- **LLM classification & visibility**: added conversational LLM family
  detection after auxiliary checks, displayed `LLM` / `Non-LLM` /
  `Unclassified` badges in the provider models list, spec pane, and model
  picker hover details, and added a **Show non-LLM** toggle in the provider
  models list.
- **Auth fetch warnings**: `fetchRemoteModels()` now surfaces 401/403 failures
  as warning toasts instead of hard error toasts.

## [1.9.0] - 2026-12-16

The loop learns its own discipline, the swarm loses a second identity system,
and the web UI stops paying for every token twice. 35 commits since 1.8.1,
each verified by its focused tests and the full suite before landing
(1,320 library + 201 integration tests at the cut).

### Added

- **Modify mode**: a per-session mode that advertises only `manage_tools`
  and the new `request_mode_switch` tool, with an execution guard as defense
  in depth. The agent requests a switch, the operator approves or denies it
  from the dock (or toggles the mode directly); the surface changes on the
  next turn. Persisted per conversation, inherited by forks, with a MODIFY
  chip on the web and a pill in the native window.
- **`read_skill`** and the tool-usage skill workflow: the prompt catalogue says
  skills are playbooks the model reads before acting, the keyword router now
  *hints* (it no longer injects skill bodies), only skills that name tools are
  auto-hinted, and privileged skills refuse the tool by name.
- **RSI five-phase loop** (measure baseline -> profile in detail -> optimize ->
  verify, apply or remove -> merge, report, continue) in both the skill and the
  `/rsi` directive, with the `rsi-report` now enforced as each round's exit
  condition: the loop nudges a missing report, refuses to complete the turn
  until it arrives, and gives up with a Warning after three ignored nudges.
- **Jump-to-latest pill** in the transcript, and the worker conversation viewer
  now renders a worker's real event log (tool cards with output, reasoning,
  markdown) with the main viewer's own builders; the log is bounded (500
  events / 4 MB).
- **Prefill/decode graph** in the Stats tab, scaled on context on request, with
  placeholders - never zero-height bars - for unmeasured turns.
- **Resizable sidebar** (persisted, keyboard operable) beside the existing
  inspector, Files split and composer handles; phone-width audit across
  popovers, modals, top bar, composer, settings and the file browser.
- **Time to first token** is measured per model call, with honest prefill and
  decode rates (`null`, never a fake zero, when unmeasured).
- **Live shell/background-job visibility**: a bounded process registry, `GET
  /api/processes` plus a stop action at the shell-running capability, and a
  composer chip with per-row Stop.
- **Browser tool**: JS dialogs are answered instead of hanging the page, plus
  file upload, visible-state and network-idle waits, per-step timeouts,
  modifier keys and text insertion, iframe-scoped steps and richer
  failed-request detail.

### Changed

- **The specialist layer is gone.** Workers spawn by free-form role with
  per-spawn model/provider/effort/server/read-only parameters, and the task
  board assigns the work; the verifier is a read-only role spawn. The
  profiles editor, specialist tags and `/api/subagents` CRUD are removed
  (saved configs' old keys are ignored, not migrated).
- **Autonomous permission mode now auto-applies known shell and web tools**
  on the contract path, matching what its fallback already did; unknown
  dangerous tools still ask.
- **Minimal permission ask**: `Agent request {tool} {content}` with Deny /
  Approve / Always allow on one row, the full arguments one chevron away, and
  no dock headline.
- **Models that are not chat models are filtered on every surface** (composer,
  onboarding, provider editor, native catalogue) while the selected model stays
  visible; context windows are fetched from the provider that actually owns
  the model, parsed from more spellings, and never invented.
- **Provider settings page** rebuilt as a form: consistent card grid, readable
  long values, chat-model-only list with aligned context badges, one action row.
- **The context popover totals what the ring shows** (the tool schema was
  missing) and the Stats tab gained a total-tokens cell; provider-reported
  counts are labelled apart from estimates.
- Skills page: the routing dry-run no longer crashes on an undeclared variable,
  and its copy describes hints rather than auto-apply.

### Fixed

- **Web UI lag while streaming**: markdown was re-parsed for the whole message
  on every token chunk. It now renders once per animation frame, coalesced with
  the scroll and activity-summary updates; completed transcript items skip
  layout; large surfaces lost their backdrop blur.
- **Scrolling up while generating was pulled back down**: progress renders
  force re-pinned auto-scroll. Force now survives only at submit, replay,
  session load and the jump pill.
- Conversation rows no longer grow on hover (the time/actions swap reserved its
  space).
- Pasting an image inserts `@name` at the caret under a unique name, and the
  composer draft now belongs to its conversation across switches; model and
  provider switches leave it alone.
- A non-ASCII base64 attachment could panic the turn (string slice at a
  non-char boundary) - it now slices bytes.
- A failed Discord webhook POST could leak the webhook URL (the token) into
  session history through reqwest's error text; an empty conversation-level
  webhook shredded the RSI summary because an empty needle matches everywhere;
  a whitespace-padded redaction marker could be stored as a webhook; and
  `WEBHOOK`-named MCP env values were sealed at rest but echoed in clear by
  the list endpoints.
- The RSI summary for a wave is sent even when a queued prompt drains right
  after it.
- `activeSessionId` was referenced but never declared in the skills routing
  test path - every Test click threw before the request.

### Performance

- Streamed markdown, reasoning summaries and scroll updates coalesce to one
  animation frame; the reasoning drawer appends instead of re-reading its own
  text; rsi-report parsing is gated on its fence marker; finished tool cards
  and sealed activity groups use `content-visibility` so long sessions stop
  laying out everything.

## [1.8.1] - 2026-12-13

### Fixed

- `app.js` still referenced the inspector close button that the declutter
  wave removed, throwing `ReferenceError: btnCloseInspector is not defined`
  on every page load. The dead listener is gone.

### Removed

- The scroll-to-latest pill. The stream still auto-scrolls when the reader is
  at the bottom; only the manual jump button is gone.

## [1.8.0] - 2026-12-13

The interface stops lying, the swarm becomes a real orchestrator, and the
harness can measure itself. 109 commits since 1.7.1, every one verified by
its focused tests and the full suite before landing.

### Added

- **Harness eval loop** (`harness-cli eval manifest|run|compare|baseline`):
  a deterministic manifest of the active harness with one canonical hash,
  seeded repeated runs over a JSONL task file driving the real loop, per-task
  median/p90 wall time, tokens and cost, an append-only ledger, named
  baselines, and a compare with a verdict line plus opt-in gates
  (`--max-cost-usd`, `--min-task-pass-rate`, `--fail-on-time-regression`).
  See `docs/HARNESS-EVAL.md`.
- **Long-horizon benchmark family**: 11 realistic tasks (render pipelines,
  inference-engine speed and numerics, research memos, a cross-module
  refactor, a scheduler debug, a compiler/VM) with partial-credit graders,
  each validated three ways (skeleton rejected, reference accepted,
  known-bad rejected), plus a comparison runbook for Harness vs OpenCode.
- **DeepSWE integration**: the Pier agent adapter that runs Harness inside
  DeepSWE task containers, and a reproducible headless Linux build.
- **Swarm task board**: tasks carrying deliverable, contract, constraints
  and owned files; create/claim/update/list/request-help actions; ownership
  enforced at create, claim and spawn (and at the file-write itself);
  verified worker-to-worker messaging; a validated worker result contract;
  independent verifier required before a task is done; one-call digest.
- **Swarm worker sub-conversations**: click any worker (members list, task
  chips, running row) to see its task, live timeline and result, and message
  it - on web and native.
- **Swarm orchestrator skill**: one skill for the main agent as sole
  orchestrator (replaces the orchestrator/reviewer pair), with the
  ownership protocol, delegation loop and restart caveat.
- **Stall monitor**: a five-minute background check for stalled swarm
  workers, flag-once per window, cleared on progress, with an optional
  one-line model summary.
- **Verifier specialist** by default, and the orchestrator can pick each
  subagent's model/provider.
- **Headless one-shot** `harness run --prompt-file ...`: starts the full
  router in-process, keeps state out of the workspace, prints exactly one
  JSON line with token counts and `last_error`, and exits 0 only for a
  completed non-empty turn (3 failed, 4 deadline, 2 usage).
- **Browser sessions**: `browser_ui` can park a live browser under a
  `session_id` (10-minute idle expiry, 4-session cap, workspace-isolated),
  so a follow-up call keeps cookies, storage and page state.
- **Theme design system**: themes now carry radius, density, font family,
  shadow depth, border weight and a surface style (flat/gradient/glass)
  alongside their colours, resolved at one point for web and native, with a
  live preview in the editor. Five new builtin themes (twelve total).
- **RSI on the time-cost harness**: `/rsi` is goal-driven (runs until the
  goal is verified, asks once when it is ambiguous, allows an unbounded
  goal with the wave cap as a documented safety stop) and cites the eval
  baseline in every wave report.
- **Discord webhook for RSI** at global, project and conversation levels
  (the smallest non-empty level wins), delivered from a detached task.
- **MIT license** (`LICENSE`), and all documentation consolidated under
  `docs/`.

### Changed

- **The system prompt says every rule once** (-11% fixed prompt tokens) by
  removing guidance repeated across four sections.
- **Compact advertised tool schemas** for every tool (-9.2% of the tool
  surface), with a registry-wide test proving each advertised schema is a
  subset of its contract.
- **Past reasoning traces are no longer re-sent** to the model, and
  auto-routed skill bodies are retired instead of stacking forever.
- The SSE reader is a proper event state machine (data/event/id/retry,
  comments, BOM, CRLF, EOF flush) instead of a line heuristic.
- Updater errors are typed (`Transient`/`Permanent`/`Touched`), so a
  checksum mismatch is never retried like a network blip.
- Four CLI binaries share one honest help surface and one error shape.
- Themes are applied at one resolution point; the docs describe the tree
  as it is (the legacy JS router port is labelled an approximation).

### Fixed

- **Loop and state**: turn start is one atomic gate; a delete wins over an
  in-flight persist; LRU eviction never drops queued work; a goal survives
  its owning session's deletion and cannot be stolen by a non-owner; a
  silent empty model reply is nudged once and then reported; Stop during
  the swarm guard ends the turn and re-arms the permit; a fold remaps
  checkpoints exactly and never drops the current request, the origin goal
  or a working-memory summary; stale turn generations cannot append events;
  a manual compact cannot race a running turn.
- **Streaming**: a stream that already emitted is never re-streamed; one
  shared deadline bounds both retry layers; the SSE tail is capped at
  8 MiB; think tags split across chunks are held; a provider error inside a
  200 stream fails the call; parallel tool calls without `index` are keyed
  by id; the trailing line uses the full parser.
- **Security**: server scope is enforced on every server-selecting route;
  `web_fetch` judges a host by every address it resolves to and pins the
  resolution; provider keys, server tokens and webhooks are sealed at rest;
  a lookalike `localhost` is remote; the master key file is created once,
  owner-only; the crash hook can never deadlock or panic itself; custom
  tools and MCP children no longer inherit harness secrets; bearer tokens
  are never sent over plaintext HTTP to a non-loopback host; admin
  demotion and first-admin setup races are closed.
- **Web, native, tray**: a failed turn's error reaches the stream and the
  history; a lagged stream says it lagged; the light theme's ink is legible;
  no colour outside the theme blocks; the permission ask is docked above
  the composer; activity rows no longer duplicate and "Orchestrating
  swarm" exists; the tray dialog is modal for the mouse; Enter acts on the
  focused row; the native window paints theme tokens, not hardcoded greys.
- **Onboarding**: the model list no longer dies on a ReferenceError; the
  wizard cannot silently advance on an empty base URL, a failed save, a
  blank key on a remote base; keyless local providers count as usable; the
  provider surface is styled; adding a provider has a real Test action and
  server presets.
- **Automations**: intervals cannot overflow into firing every tick;
  `0/15` cron means every fifteen minutes; monthly crons get a next run;
  scripts are captured with a bounded buffer; Stop interrupts a running
  script; the after script runs in the project root.
- **Misc**: `harness-cli` defaults to the port the server binds; `--port 0`
  reports the bound port; `read_file` refuses a reversed range instead of
  panicking; a failed browser call releases its parked session.

### Removed

- The `swarm-review` skill (its read-only verification lives in the
  `reviewer` skill and the `verifier` specialist).
- Dead code across the tree (unreachable hit variants, unused helpers,
  wire fields nothing reads), with the native dead-hit guard at zero.

## [1.7.1] - 2026-12-10

- Motion preference (full/reduced/disabled) applied across the UI.
- Light-theme legibility, derived extended theme tokens for every theme,
  and WCAG floors checked for all builtins.
- The permission-mode control is visible again; the progress row names what
  it is writing and clears when output streams.
- Native permission verdicts distinguish approved, always-allowed, timed
  out, stopped and denied.
- `/api/ui/tokens` is real (config-derived theme, one slash list, the
  engine's permission timeout), and the native window has a slash picker.
- An automation script without a timeout no longer runs with a one-second
  fuse (30 seconds, the number every surface ships).

[1.8.0]: https://github.com/akagikay/Harness/compare/v1.7.1...v1.8.0
[1.7.1]: https://github.com/akagikay/Harness/compare/v1.7.0...v1.7.1
