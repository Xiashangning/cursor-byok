# Controlled hudsucker source

## Provenance

- Upstream: https://github.com/omjadas/hudsucker
- crates.io release: **0.25.0** (dual MIT / Apache-2.0).
- Release source commit (crate `.cargo_vcs_info.json`): `631fa972a4eb1428c52de2ebeab700bc39ea380c`.
- Published crate SHA-256: `3a1d7c1c828ff6db12ddafb16768ecbac920df6301778d0eb78e95da0e44d94b`.
- Source: the Cargo registry's checksum-verified published release, read without modification. The build consumes this repository directory through the root `[patch.crates-io]`, not a modified user Cargo cache.
- All production source files and original licenses/README are retained. Only `src/proxy/mod.rs` and `src/proxy/internal.rs` have production changes. Upstream unit tests remain; CA test/example PEM fixtures are public upstream test keys, never application secrets or installed roots.
- This library-only manifest retains every production dependency and feature. Unused upstream integration test, benchmark and example targets and their dev-only dependencies are omitted. The two CA fixtures needed by upstream unit tests/doctests are retained.

## Maintained changes

1. `InternalProxy` holds the accepted connection's existing `tokio_graceful::ShutdownGuard` and clones it before spawning upgrades. Every CONNECT, WebSocket upgrade and forwarding descendant is registered with that **same shutdown barrier**.
2. The existing tracing spawn helper uses `guard.spawn_task` and explicitly selects cancellation against the complete IO future. Guard accounting alone does not cancel IO. Cancellation drops the losing future and its sockets before the wrapper releases its strong guard.
3. Accepted HTTP connections drop on shutdown instead of indefinitely draining incomplete bodies. HTTP/2 may execute request service futures on separate executor tasks, so `InternalProxy::proxy` also explicitly cancels its entire handler/upstream future. This prevents a pending HTTP/2 request from retaining its strong guard after connection IO is dropped. The listener is dropped before waiting for the barrier.
4. Proxy shutdown therefore resolves after guarded connection/upgrade resources are released. The application awaits its root task without a timeout/abort escape path. No parallel task registry or forwarding listener is introduced.
5. Unit regressions verify cancellation drops a pending upgrade resource before the barrier returns, and that an independently executed HTTP/2 service cannot retain a guard. Application regressions exercise both tunnel directions, public disable, WebSocket forwarding, and real HTTP/MITM over loopback sockets.

## Maintenance contract

This is a supported, version-controlled source dependency, not an untracked hotfix or planned proxy rewrite. Any upgrade must compare these two production files against the specified upstream version, retain/correct the shutdown ownership, and run both the vendored unit tests and application proxy tests. Preserve both license texts and modification notices when redistributing. Changes can be proposed upstream only with separate authorization; no upstream PR/push was made. Replace this source dependency only when an evaluated upstream version satisfies the same shutdown contract, not on version number alone.

Verification commands (from the repository root):

- `cargo tree -i hudsucker`
- `cargo test -p cursor-server --lib local_app::proxy:: -- --nocapture`
- `cargo test -p cursor-server --lib -- local_app:: p10_`
- `cargo test --manifest-path vendor/hudsucker/Cargo.toml --lib --features http2 --locked --offline --target-dir target`

The vendored `Cargo.lock` pins only standalone dependency tests. Application and desktop builds always use the repository root lock (the only runtime lock); standalone tests may resolve newer compatible dependency versions and supplement, rather than replace, the application regressions.

The full HTTP/MITM lifecycle tests use only temporary CAs and explicitly configured per-client proxies; they never install a system root or change system proxy settings.
