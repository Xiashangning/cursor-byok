# Desktop packaging

The desktop app embeds the server library and ships three pinned runtimes as
Tauri resources: Deno 2.9.8 (plugin workers), Node 26.14.0 (the
local-loop bridge), and the extracted Cursor 3.27.22 local-loop module. There is
no `externalBin` sidecar, Docker image, Windows package, DMG, AppImage, or RPM.

## Supported targets

| Target triple | Asset label | Runner | Delivered artifact |
| --- | --- | --- | --- |
| `aarch64-apple-darwin` | `darwin-arm64` | macOS arm64 | `.app` inside `.app.zip`, unsigned unless `APPLE_SIGNING_IDENTITY` is set |
| `x86_64-apple-darwin` | `darwin-x64` | macOS x64 | `.app` inside `.app.zip`, unsigned unless `APPLE_SIGNING_IDENTITY` is set |
| `x86_64-unknown-linux-gnu` | `linux-x64` | Ubuntu x64 | `.deb` |
| `aarch64-unknown-linux-gnu` | `linux-arm64` | Ubuntu arm64 | `.deb` |

Linux AppImages are downloaded only as the Cursor extraction source. The
release workflow never uploads an AppImage. Windows, Docker, NSIS, and DMG are
outside the supported surface.

Packaging always runs on the target machine. The host triple is read from
`rustc -vV`; callers never pass a target architecture.

## Pinned inputs

- Cursor source: `support/cursor-local-loop/client-sources.json` fixes the
  official 3.27.22 URL and SHA-256 for each of the four targets. Extraction
  must run on the matching target.
- Node: `server/node-runtime.json` fixes the 26.14.0 archives and SHA-256.
  `scripts/fetch-node.mjs` verifies the archive, extracts
  `cursor-byok-node` plus `LICENSE`, and checks that `node --version` shares the
  pinned 26.x major. Development and `make check` may use a matching system
  Node instead of downloading.
- Deno: `server/deno-runtime.json` fixes the 2.9.8 archives and SHA-256.
  `scripts/fetch-deno.mjs` verifies the archive and checks that `deno --version`
  shares the pinned 2.x major.
- Local loop: `support/cursor-local-loop/extract.mjs` writes `generated/` with
  `manifest.json`, `runtime.cjs`, native `.node` files, and
  `THIRD_PARTY_NOTICES.txt`. `generated/` is git-ignored and never edited by
hand. `bridge/` is packaged as the exact 11 `.cjs` file allowlist;
  `patches/resources.mjs`, `patches/storage.mjs` and `patches/switch.mjs` are
  runtime modules required by `bridge/transport.cjs`, `bridge/storage.cjs` and
  `bridge/switch.cjs`, staged and hashed in `packaging.json` alongside the
  extractor source patches. They are not `extract.mjs` source patches.

## Build

```bash
# Extract from the system Cursor (macOS /Applications/Cursor.app, Ubuntu
# /usr/share/cursor), stage all runtimes, and verify every hash.
make build-local-loop

# Full host build: extracts the local loop, stages Deno/Node/local-loop, runs
# `tauri build`, creates the release artifact, and verifies its contents.
# There is no target architecture input; the host triple is used.
node apps/desktop/scripts/package-desktop.mjs

# Same build from a specific Cursor install (CURSOR_APP also works).
node apps/desktop/scripts/package-desktop.mjs --app /path/to/Cursor

# Same build, signed with a personal Apple Development certificate from the
# login keychain (name or SHA-1 from `security find-identity -v -p codesigning`).
APPLE_SIGNING_IDENTITY="Apple Development: you@example.com (TEAMID1234)" \
  node apps/desktop/scripts/package-desktop.mjs
```

`npm run tauri:build:package` is the packaging entry point for the host. It
extracts `support/cursor-local-loop/generated` from the installed Cursor by
default; `--app <path>` or `CURSOR_APP=<path>` selects a different install.
The defaults are macOS `/Applications/Cursor.app` and Ubuntu
`/usr/share/cursor`. Packaging always builds the host triple, so the Tauri
build shares `target/release` instead of creating a duplicate
`target/<triple>/release` tree. It selects `--bundles app` and explicitly
merges `tauri.macos.conf.json` on macOS, or `--bundles deb` and
`tauri.linux.conf.json` on Linux, after the shared `tauri.bundle.conf.json`.
Raw `npm run tauri:build` stays a direct `tauri build` and forwards standard
flags such as `--debug` and `--no-bundle`; it does not stage assets or create a
release artifact. For a compile-only check use
`npm run tauri:build -- --debug --no-bundle`. The base configuration no longer
sets `targets = "all"` and no longer lists an `.ico` icon.

Outputs:

- macOS: `target/release/bundle/macos/Cursor BYOK.app` and
  `target/release/bundle/macos/cursor-byok-<label>.app.zip`
- Linux: `target/release/bundle/deb/*.deb`, copied to
  `target/release/cursor-byok-<label>.deb`

The macOS archive contains exactly one `Cursor BYOK.app` directory. Without
`APPLE_SIGNING_IDENTITY`, the bundle is unsigned and not notarized; Gatekeeper
requires the user to approve the first launch. When `APPLE_SIGNING_IDENTITY`
holds a keychain identity name or SHA-1 hash, Tauri signs the app during
bundling and the signature survives the zip. An `Apple Development` identity
produces a locally usable signed build, but `spctl` rejects it because it is
not notarized; distribution still needs a Developer ID identity plus
notarization credentials (`APPLE_ID`/`APPLE_PASSWORD`/`APPLE_TEAM_ID` or
`APPLE_API_KEY`/`APPLE_API_ISSUER`/`APPLE_API_KEY_PATH`).

## Resource layout

`src-tauri/tauri.bundle.conf.json` maps the staged directories into the
package:

| Source | Installed path |
| --- | --- |
| `resources/deno` | `deno/` |
| `resources/node` | `node/` |
| `resources/local-loop` | `local-loop/` |
| `resources/deno-LICENSE` | `licenses/deno-LICENSE` |
| `resources/node/LICENSE` | `licenses/node-LICENSE` |
| `resources/local-loop/generated/THIRD_PARTY_NOTICES.txt` | `licenses/local-loop-THIRD_PARTY_NOTICES.txt` |

The Deno file keeps the archive member name, so the installed runtime is
`deno/deno` (never `/usr/bin/deno`). On macOS these are under
`Cursor BYOK.app/Contents/Resources`; on Linux they are under
`usr/lib/Cursor BYOK`. The desktop `setup` hook resolves them with
`BaseDirectory::Resource` and injects the packaged Deno, Node, and local-loop
paths before `App::new` resolves the local-loop assets directory. Development
and CI builds without staged resources keep using `BYOK_DENO`, `BYOK_NODE`,
`BYOK_LOCAL_LOOP_DIR`, the in-repo module, or `PATH`.

## Verification

`apps/desktop/scripts/fetch-local-loop-assets.mjs --verify` re-hashes the staged
`generated/`, `bridge/`, `patches/`, `packaging.json`, Node, and Deno files. It
derives an exact record allowlist from the generated manifest, source patches,
`index.cjs`, the exact 11 `.cjs` bridge files, and the three runtime modules
(`patches/resources.mjs`, `patches/storage.mjs`, `patches/switch.mjs`). Record
count and paths must equal that allowlist. Exact or normalized duplicate paths,
case conflicts on macOS, separator/traversal aliases, and duplicate bytes/SHA
content identities fail closed. Every staged file's bytes and SHA-256 must also
match the current `support/cursor-local-loop` source, so changing a file and
its packaging record together does not pass. Node/Deno archive pins and the
extractor hash are compared with `server/node-runtime.json`,
`server/deno-runtime.json` and `support/cursor-local-loop/extract.mjs`.

`apps/desktop/scripts/verify-release-artifacts.mjs --target <triple>
--artifact <path>` opens the `.app.zip` or `.deb`, requires exactly one `.app`
or one resource root, and enforces the same exact local-loop record and path/
content identity rules. It re-hashes every listed local-loop, Node, and Deno
file and compares every repository-owned bridge, source patch, runtime module
and `index.cjs` byte-for-byte and by SHA-256 with the verifier checkout's
`support/cursor-local-loop` source. Synchronized file/record tampering therefore
fails release verification. The generated extraction outputs are checked
against their generated manifest, target and native architecture; a fresh
release-verifier checkout does not contain the git-ignored `generated/` tree,
so this is not a second independent extraction or a claim of upstream source
reproducibility. The verifier also compares Node/Deno archive pins and the
extractor hash with the repository, validates Mach-O/ELF architecture (64-bit
only; every thin/fat slice must match the target), requires executable runtimes
and the `.app` main binary, checks Info.plist bundle fields, parses deb control
Package/Version/Architecture, and rejects DMG/AppImage/RPM/EXE/MSI/NSIS/Docker
payloads and `usr/bin/node` or `usr/bin/deno`.

Packaged supervisor preflight checks the same exact record set, path/content
identities, and every recorded file's bytes/SHA-256 before starting a lifecycle.
It proves packaged internal consistency only: it has no repository source tree
and cannot reject a file and record that were changed together. Source
provenance belongs to staging and release verification, not packaged preflight.

Packaging tests run without Tauri or a real app:

```bash
node --test apps/desktop/scripts/fetch-node.test.mjs apps/desktop/scripts/fetch-local-loop-assets.test.mjs apps/desktop/scripts/verify-release-artifacts.test.mjs apps/desktop/scripts/package-desktop.test.mjs apps/desktop/scripts/packaging-contract.test.mjs
```

## CI and release

`.github/workflows/ci.yml` runs the four-target `local-loop-assets` matrix:
download the pinned Cursor source, verify its SHA-256, run the real extraction,
run `verify.cjs` and the per-file bridge suites, stage Node/Deno/local-loop, and
re-verify the staged cache. A missing target, native module, bridge file,
license, or hash fails; no target reuses another target's native assets.

`.github/workflows/release.yml` builds all four packages with `fail-fast: true`.
A separate verify job re-opens every downloaded artifact. The publish job runs
only on a tag (or a manual non-dry-run tag build), requires all four verified
artifacts, and creates one release with all files; it cannot publish a partial
matrix. The project does not create tags; the release owner does that after the
final acceptance.

## Current verification boundary

This project is developed on macOS arm64 and Ubuntu x64. The Ubuntu x64
extraction, staging, `.deb` build, and artifact verification path has been
exercised locally end to end. The fixed packaging fixtures cover macOS and Linux
archive shapes without running Tauri. macOS x64, Linux arm64, paid signing,
notarization, and the four-runner release still require CI and final acceptance;
fixture success is not target-build evidence.
Every final acceptance rebuild must restage, rebuild, and independently verify
the target artifact from the frozen source. An older local artifact is not
final combined release evidence.
