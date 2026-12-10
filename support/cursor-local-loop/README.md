# Cursor local-loop extraction and bridge

Extracts the executable agent loop from Cursor **3.27.22** without starting the
client daemon, plus the Node frame bridge used by the Rust server. Product
execution accepts any Node **26.x**; the packaging pin is **26.14.0**, and
`engines.node >=22.13` is only a language compatibility floor.

## Layout

```text
support/cursor-local-loop/
├── extract.mjs                    # daemon.cjs → patched runtime.cjs + manifest
├── patches/
│   ├── serve_run.mjs              # explicit toolAvailability; catalog description
│   ├── debug_mode.mjs             # Debug context refresh
│   ├── subagents.mjs              # local history specialist
│   ├── no_cursor_guide.mjs        # drop the Cursor Guide subagent type
│   ├── resources.mjs              # host runtime: per-turn resource lease
│   ├── storage.mjs                # host runtime: staged checkpoint commit/recovery
│   └── switch.mjs                 # host runtime: model-switch barrier
├── bridge/
│   ├── entrypoint.cjs             # process assembly; creates the bridge
│   ├── main.cjs                   # frames, dispatch, EOF, inherited lock fd
│   ├── protocol.cjs               # 29 frame schemas, bounds, correlation, queues
│   ├── sessions.cjs               # official sessions, turns, cancel, steer
│   ├── run.cjs                    # one Run: AgentClientMessage ↔ serveRun
│   ├── transport.cjs              # storage admission, turn resources, HostTurn
│   ├── storage.cjs                # input validation and single consume
│   ├── switch.cjs                 # switch barrier, cancellation, blob forwarding
│   ├── inference.cjs              # RunInference proxy and finish dedupe
│   ├── agent_tools.cjs            # WebSearch/WebFetch IPC
│   ├── client_blobs.cjs           # checkpoint blob mirroring
│   ├── background_shells.cjs      # shell identity; verified process cleanup
│   ├── completion_receipts.cjs    # background completion dedupe
│   ├── desktop_bridge.cjs         # Cursor Desktop Bridge client
│   ├── subagents.cjs              # child identity registry and subtree targets
│   ├── subagent_context.cjs       # Bugbot git-diff preparation
│   ├── send_message_to_agent.cjs  # SendMessageToAgent tool decorator
│   └── tests/                     # .test.mjs suites
├── index.cjs                      # BYOK client/adapter; fixed tool availability
├── client-sources.json            # four-target URL/SHA-256 pins
├── scripts/check-test-files.mjs   # rejects empty or test-free suites
└── generated/                     # git-ignored; only extract.mjs writes it
```

`patches/resources.mjs`, `patches/storage.mjs` and `patches/switch.mjs` are host
runtime code, not extractor patches. Packaging stages and hashes them; the
generated manifest lists only the four official source patches. `extract.mjs`
applies those in memory before emitting `generated/runtime.cjs`; `--check`
reconstructs the output and compares it byte for byte.

## Execution path

```text
Rust supervisor
  → length-prefixed JSON/base64 frames on Node stdin
  → bridge/main.cjs (assembled by bridge/entrypoint.cjs)
     ├─ sessions.cjs → official createSession/sendAction/interruptTurn
     │    └─ transport.cjs → storage admission, resource lease, HostTurn
     ├─ run.cjs → one independent Run → extracted serveRun
     │    ├─ services.agentClient.run wrapper → hosted session → AgentHostStorage
     │    ├─ background_shells.cjs → Exec shell identity and cleanup
     │    └─ subscribeExecEvents → Rust (read-only observer)
     ├─ switch.cjs + patches → checkpoint barrier and model-switch validation
     ├─ inference.cjs → RunInference frames
     └─ agent_tools.cjs → WebSearch/WebFetch IPC
  → AgentServerMessage / turn_end / error frames on stdout
```

`serveRun` is the only dispatcher for Exec, KV, interaction and conversation
actions; the bridge has no second action loop and only intercepts subagent-tree
and background cancellation. Every turn binds a fresh resource lease and releases
it when the hosted run returns, before the terminal frame.

## Durable state

`AgentHostStorage` owns local content. Opening a session stages the explicit
client protobuf checkpoint, verifies its recursive blob closure, and commits it
with backup/rename/reopen/recovery. The 3.27 bundle has no
`replaceCommittedSessionFromClientHistory` export; `patches/storage.mjs` owns
`commitStagedReplace`, which is not an official daemon function. Later writes use
the hosted session's `applyCheckpoint`.

A turn with the same checkpoint and session context keeps the resident hosted
session and event log; `sameSessionContext` ignores the parent tool-call id. A Task
resume may therefore use a new parent tool-call id, and the bridge appends a fresh
`subagentStarted` event with the parent's active hosted turn id before the resumed
turn. Revert, other client-history changes and model/context changes use the
validated replacement path.

The per-turn lease mirrors serveRun's 5 s `HOST_CANCEL_DRAIN_MS` and measures its
deadline from the abort timestamp; it is a separate timer with the same value, not
a shared budget object.

Only the latest root makes a blob reachable. Recovery and session close delete
blobs outside that closure and truncate the WAL, so superseded checkpoint
versions do not accumulate in the sidecar.

## Controlled source patches

- `serve_run.mjs` requires explicit `toolAvailability` and preserves the supplied
  subagent catalog description through both official projections. Inbound dispatch
  is unchanged; official `serveRun` ignores unknown `AgentClientMessage` cases.
  `hostContinuesGoals` stays host-owned.
- `debug_mode.mjs` replaces one unique anchor in the mode-change path. After an
  approved switch into Debug, it refreshes a missing `debugModeConfig` through the
  turn's `request-context-executor` before the first Debug reminder.
- `subagents.mjs` registers the local history explorer in the Task catalog and the
  child profile resolver. Its prompt uses `agentTranscriptsFolder` and native
  Grep/Read instead of the cloud-only `/opt` path. Bugbot keeps its readonly
  profile. It also writes one `subagentRunsByParentToolCallId` entry per client-side
  Task call, so a resumed child keeps its earlier terminal run while its new call
  reports `RUNNING`, `BACKGROUNDED`, `SUCCESS`, `ERROR` or `ABORTED`.
- `no_cursor_guide.mjs` replaces the three `includeCursorGuideSubagent:true` sites
  with `false`; any other count fails before output is written.
- `wal_autocheckpoint.mjs` caps the session store's WAL autocheckpoint at 100
  pages, keeping each `session.sqlite-wal` near 400 KiB instead of 4 MiB.

Every replacement asserts a unique anchor and fails before output is written. The
`services.agentClient.run` wrapper lives in `bridge/run.cjs`, so no
runner-presence patch remains. Generated files are never edited by hand.

## Specialist subagents

Before inference, Bugbot obtains the requested branch or uncommitted diff through
the client's `git-diff-executor` resource and adds it to that turn's cloned action.
A `natural language` fallback request passes through unchanged without requesting
a native diff. Diff errors stop the review; no empty or fabricated diff is produced.

RunInference carries explicit subagent model overrides (model parameters, inherit
and disabled) to run-ready metadata. Default explore selection uses the runtime's
configured default candidates; absent a subagent model config the client pins the
parent, which is distinct from an explicit inherit choice. BYOK does not invent
model prices.

Best-of-N worktree creation uses the shared validated conversation identity,
including `x-parent-request-id` and `x-parent-agent-tool-call-id`. A child
checkpoint need not contain its parent's Task mapping, but it must contain a
`conversation_state`. Raw base64 screenshots and base64 data URLs map to provider
image parts.

## BYOK tool availability

```text
toolAvailability = {webSearch:true, webFetch:true, generateImage:<configured for this turn>,
                    connectScm:false, xSearch:false, goalTools:true}
hostContinuesGoals = false
```

Rust sends only the image capability with each turn; provider credentials stay in Rust. After approval, the runtime sends the image RPC over the agent-tool bridge and writes the returned bytes through the Cursor workspace executor. XSearch is not advertised. Task
uses the official renderer-side executor: `subagentArgs` returns to Cursor, which
creates the native composer and an independent child Run.

The Statsig response sets `cursor_agent_host=false`,
`agent_host_local_loop=false` and `nal_websocket_client=false`, and keeps
`long_running_jobs`, `subagent_support_interrupt`, `desktop_bridge` and
`agent_context_injection` enabled. Gates are read at workbench start, so validate
effective enablement after a reload or when a private inference token forces host
topology.

BYOK owns each Run's inference, session, checkpoint and lineage. Each child has its
own Exec channel and persistent history; parent settlement does not close it. A
child can name its parent through `x-parent-request-id`, and the transport retains
the admitted child identity for later wakeups that omit lineage fields.

`SendMessageToAgent` decorates the managed client's tool generator and submits the
message verbatim through Cursor's authenticated Desktop Bridge. The native composer
creates the human bubble and sends `InjectContextAction` to the active descendant.
The bridge maps the request to the hosted generation UUID, deduplicates source
tool-call IDs, and resolves the receipt after native `queued`/`delivered`.

## Background completions

BYOK serves `BidiAppend`, `RunSSE` and `RunPoll`, and runs the action through the
agent loop extracted from `daemon.cjs`. The bundled
`BackgroundTaskCompletionActionHandler` records outcomes before applying the
follow-up, `record_only` and progress gates. For each visible entry it emits
`userMessageAppended`, creates a checkpoint turn with `BACKGROUND_TASK_COMPLETION`
simulated-message metadata, and appends a `<system_notification>` to model context.
The acknowledgement query and batch reminder go on the last visible entry, and
inference runs when at least one entry is visible.

The installed workbench owns the notification queue, composer dispatch, Await
hold/suppress/release, Archive muting, acknowledgement/requeue and bubble
placement. Those behaviors are not implemented or tested here; the verifiable
surface is the notification protocol and the daemon handler.

[protocol](../../protocols/cursor/agent_v1.proto)

| Task kind | Reason | Outcome / context |
| --- | --- | --- |
| Shell | `task_finished`, `task_progress` | `success`/`error`/`aborted`; watch matches and limit notices |
| Subagent | `task_finished` | Final child outcome, optionally with `USER_DRIVEN_INTERACTIVE_CHILD` context; a queued resume can defer publication, and the interactive producer is unproven in BYOK |
| Subagent or project worker | `worker_reparented`, `worker_message`, `worker_needs_attention`, `project_session_message` | Accepted by protocol and daemon; no BYOK producer demonstrated |

`unspecified` is each enum's zero value. `completed_at_ms` is optional and
`record_only` defaults to false.

### Delivery and replay

The extracted runtime uses the bundled handler directly. A native completion queued
during a foreground tool step runs after the current response. At each safe tool
boundary, BYOK also reads new background-shell output from the terminal file and
feeds it to the native `ShellOutputNotificationObserver`. A watch match visible at a
boundary is delivered early through the same native `prepareFollowupTurn`
preparation, with the native display text, simulated metadata and model prompt, so
the active Run resumes inference without waiting for idle. Terminal checks are
throttled to one per shell every five seconds; a failed read retries at the next
safe boundary. The observer's own debounce and notification limit still govern later
batches; exit flushes pending matches.

Early delivery also covers shell exits from the terminal header and footer. That
path calls the same native `prepareFollowupTurn` preparation and appends the same
display text, simulated metadata and model prompt, but does not call `handle` or
start a second inference loop. If native delivery was already queued, its handler
rechecks the live checkpoint before consuming the action and changes an
early-delivered duplicate to `recordOnly`; an all-duplicate batch appends nothing and
starts no follow-up inference.

Early watch delivery stops for a terminal snapshot with `[stdin]` content or a
truncation marker. An incomplete read or read failure retries at the next safe
boundary. Those snapshots cannot prove that the reconstructed stream matches the
native stdout/stderr stream, so the native queued notification remains authoritative
when early delivery stops.

The Shell tool does not write stdin to the terminal log: streaming calls set
`closeStdin`, and direct background spawns set `suppressStdinLogging`. The terminal
body still carries truncation markers.

A receipt identifies a shell exit, a watch event, or an ordinary child run with a
tool-call ID, within one conversation. It stores the appended notification's message
ID as soon as the notification reaches the client, independent of how the notified
turn settles. Shell completion receipts use `taskId` and `toolCallId`; one terminal
cannot report both `finished` and `error`. Normal progress receipts use the shell ID,
`toolCallId` and the cumulative last occurrence number, so a later native batch is
suppressed only when the early delivery already covered that occurrence count. Limit
receipts use the shell ID and `toolCallId`. Ordinary native receipts use the appended
native message ID. Retry is suppressed only while the incoming checkpoint still lists
that receipt among its recent user messages, so a cancelled or restarted wakeup does
not append the same notification twice, while a Revert to a branch without it stays
eligible. A missing receipt, including after importing history from another
installation, permits redelivery.

Steer can move a foreground Shell to the background. `background_shells.cjs`
records session, turn, tool call, shell ID, PID and local process identity.
Stopping a subagent tree cancels its hosted turns and verified local process trees;
both `cancelSubagentAction` and the Task bubble's child `cancelAction` enter this
cleanup, while the main agent's `cancelAction` does not. Remote shells, unverifiable
processes and reused PIDs are refused with an explicit error. Ordinary main-agent
Stop still interrupts only the current model turn.

`client_blobs.cjs` mirrors accepted client blobs into the checkpoint snapshot; the
official KV path (`setBlobArgs` → `setBlob` → `setBlobResult`) remains the single
writer that child transcript hydration waits on.

WebSearch/WebFetch protobuf requests are proxied to Rust `search/`; Node has no
second network or content-safety stack. Rust owns the 60 s tool deadline. Failed
searches retain HTTP status or transport errors; when every engine fails, the first
configured engine determines the RPC category and the aggregate message names each
failed engine.

`SendMessageToAgent` follows its proto allow/exclude restrictions and reuses the
extracted finalizer for dynamic partitioning and MCP clamping. Empty thinking
phases remain filtered because they have caused native Shell cards to show
`Skipped`; removing that filter needs a real-client regression check. All other
tool-call output keeps its identity.

The frame codec enforces the frozen 89,544,024-byte frame limit, 64-frame / 96-MiB
queues, 256 correlated responses, canonical base64, lifecycle identity, response
high-water marks and explicit errors. stdout carries frames only; logs use stderr.
EOF and malformed frames never masquerade as successful work.

## Commands

```bash
NODE="$(command -v node)"
test "$("$NODE" --version | cut -d. -f1)" = "v26"
"$NODE" support/cursor-local-loop/extract.mjs
"$NODE" support/cursor-local-loop/extract.mjs --check
"$NODE" support/cursor-local-loop/scripts/check-test-files.mjs
"$NODE" --test support/cursor-local-loop/bridge/tests/*.test.mjs
```

`make check-local-loop` runs the complete npm suite with `target/product-node`
first on `PATH`, hard-fails on any other Node version, then reruns each bridge
suite with the absolute product Node binary.

The default input is the system Cursor: `/Applications/Cursor.app` on macOS and
`/usr/share/cursor` on Ubuntu. `--app` or `CURSOR_APP` selects another install.
The extractor also accepts an unpacked `resources/app`, an AppImage root
containing `usr/share/cursor/resources/app`, or a `resources/app` directory.
The extraction target is always the host (`darwin-arm64`, `darwin-x64`,
`linux-x64` or `linux-arm64`); there is no target architecture input.

## Packaging

`apps/desktop/scripts/package-desktop.mjs` extracts this module from the system
Cursor (or `--app`/`CURSOR_APP`), then stages the host target into
`apps/desktop/src-tauri/resources/local-loop` as `generated/`, `bridge/`,
`patches/`, `index.cjs` and `packaging.json`. `fetch-local-loop-assets.mjs`
checks client version, target, generated manifest, native architecture, every
file hash, exact runtime/bridge allowlists, and Node/Deno pins and licenses. Every stage is rebuilt from the
support sources and verified before and after the atomic swap; there is no cache
path.

Linux AppImages are extraction inputs only. Delivered artifacts are unsigned macOS
`.app.zip` and Linux `.deb`; no DMG, AppImage, RPM, Docker or local Windows package
is produced.

## Verification boundary

The npm suites prove extraction reproducibility, patch/anchor failures, frame and
queue behavior, real serveRun delegation, durable storage and recovery, Web IPC,
inference concurrency, cancellation, model-switch correlation and lifecycle
cleanup. The Rust `local_loop` integration suite covers OutputHub replay. Fake
providers and scripted clients replace external boundaries.

They do not prove a real Cursor UI turn, paid provider, Official account, Remote SSH
host, workbench background-completion behavior, real Tauri WebView, non-host target
build or release publication.