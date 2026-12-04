# Glossary

## Configured Model

A configured-model identity that can be resolved for selection and use, with its inventory membership, availability, and variant information supplied by the Configured-Model Authority. It is distinct from Cursor's wire-facing model projection and runtime `ModelSpec` or metadata.

## Configured-Model Authority

The `ModelDirectory` role that owns configured-model identity and resolution, selectable and reserved inventories, availability outcomes, and the variant axis and its source. Cursor wire projection, runtime `ModelSpec` and metadata, Commit destination persistence, and desktop presentation remain outside this authority.

## Canonical Conversation History

The client-supplied Cursor checkpoint/history is the sole source of truth. The Node hosted session and switch completion/export checkpoints carry runtime and transfer data; they must not overwrite the client snapshot. Provider-visible history is append-only except during explicit runtime compaction. Notifications absent from the client snapshot may be deferred to a later client history/action. Rust does not keep a second canonical history in `RunRecord`.

## Protocol Projection

The invocation-scoped, bidirectional mapping between Cursor checkpoint/request messages and provider-facing requests/responses. Request projection is deterministic and pure; stream accumulation is local to one invocation. Protocol projection is not run-owned historical state.

## Replay State

Provider-private reasoning data needed on later turns. Built-in providers round-trip it through checkpoint reasoning/native-content fields; plugin providers use the plugin SDK `replayState` contract. Route scoping prevents reuse across routes.

## Switch Lifecycle

The sequence from admission through source cancellation/drain, checkpoint barrier, target dispatch/acceptance, durable route publication, and finish or fail-retry. `SwitchCoordinator` owns the transitions; HTTP, transport, and bridge components are adapters. Durable projection is published only after target acceptance.
