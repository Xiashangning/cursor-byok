# ADR-0001: Keep protocol projection invocation-scoped

- Status: Accepted
- Date: 2026-12-02

## Context

The initial architecture candidate suggested run-scoped extraction. Code tracing instead showed direct bidirectional coupling between Cursor checkpoints and provider-visible history. The client-supplied Cursor checkpoint/history is authoritative; the Node hosted session owns runtime state and transfer exports. Rust `RunRecord` owns admission, cancellation, and completion gates, not history.

Current request projection is per invocation, and stream accumulation is invocation-local. Built-in OpenAI providers require reasoning round-trip across turns; plugin OpenAI SDK providers likewise require `replayState` round-trip. The typed plugin replay round-trip is currently broken because projection sets `replay_state` to `None`. The explicit decision is to repair that round-trip, not delete it.

## Decision

Keep canonical conversation history in the client-supplied Cursor checkpoint/history. The Node hosted session and its completion/export checkpoints carry runtime and transfer data; they must not replace the client snapshot. Deepen protocol projection as one invocation-scoped module owning bidirectional mapping between Cursor checkpoint/request messages and provider-facing requests/responses. Request projection remains deterministic and pure; stream accumulation remains invocation-local. Do not move extraction or history state into `RunRecord`.

Preserve append-only provider-visible history except for explicit runtime compaction and prefix-cache stability. Preserve built-in reasoning round-trip. Repair the plugin `replayState` path from emit through checkpoint/history to the next request, retaining the route-scoped guard against cross-route reuse.

For every Local→Official switch, whether active completion or idle `export_latest`, the Official target `conversation_state` and its validated blob closure come only from the current client run request. Node completion/export history must not supply or overwrite target history. Notifications absent from the client snapshot are deferred to a later client history/action.

Switch synchronization relies on existing request/turn identity, cancellation, drain, and last-event checks, terminal completion, and canonical closure. It does not compare Node's switch completion export with a Rust-captured byte copy of the Local downlink checkpoint.

Remove the zero-caller `history_for_estimate`. Also remove the separately confirmed dead `RunState.tool_events` and `turn_completed` state.

Tests use the real projection interface and cover built-in and plugin round-trips, cross-route protection, prefix stability, client-history preservation on active and idle Local→Official switches, the real router, and Node turns. No exact projection interface has been designed yet.

## Alternatives

- **Run-owned extraction/history state — rejected.** It duplicates canonical ownership and risks prefix stability.
- **Delete plugin `replayState` — rejected.** Plugin OpenAI Responses and Chat providers need reasoning items and `reasoning_content` across turns.
- **Provider-specific canonical-history fixes — rejected.** The mapping belongs in provider-independent protocol projection.

## Consequences

Projection behavior gains locality and leverage, with a real test seam at the projection boundary. Plugin replay must be repaired rather than removed. Rust gains no canonical history store. Node remains the runtime/transfer owner, while the client snapshot remains the sole history truth and notifications may be delayed.
