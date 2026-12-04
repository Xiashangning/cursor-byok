# Test fixtures

This directory contains repository-owned test inputs. It does not contain old
runtime captures or fixtures for deleted conversation/tool implementations.

| Path | Purpose |
| --- | --- |
| `protocol/` | Cursor 3.27.22 protocol binary fixtures, textproto sources, and provenance; checked by `support/cursor-protocol-extractor/scripts/verify_snapshot.sh`. |
| `commit_provider.ts` | Commit provider fixture data. |
| `provider_identity.ts` | Plugin provider identity fixture used by `server/src/tests/unit/plugin`. |

Protocol provenance lives in `protocol/README.md`; `server/TESTING.md` is the
test-entry map.
