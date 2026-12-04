# Cursor 3.27.22 protocol fixtures

- Client: `Cursor.app` (version `3.27.22`, distro `d5c0e77a0214208f36b56d42e8e787de88d02ea4`).
- Source: the tracked `protocols/cursor` snapshot generated from that client; the
  binary is produced by `protoc --encode`, not captured from a live request.

The fixture carries a `agent.v1.AgentClientMessage` with `run_request` fields that
route rewrite never touches (`mcp_tools`, `mcp_file_system_options`, `skill_options`,
`pre_fetched_blobs`, `client_llm_gateway_credential`, `voice_call_notes`). The
`build_wire` test proves decode → rewrite → encode keeps all of them and that a
Connect body must publish the new payload length.

| Fixture | Source | Message | SHA-256 |
| --- | --- | --- | --- |
| `cursor-3.27.22-agent-client-message.bin` | `cursor-3.27.22-agent-client-message.textproto` | `agent.v1.AgentClientMessage` | `a2780e89a3d4489b1a1e19adc175a9fd234c4f127c8756f0070d23e1c0d807fb` |

## Regenerate

```bash
protoc --proto_path=protocols/cursor \
  --encode=agent.v1.AgentClientMessage \
  protocols/cursor/agent_v1.proto \
  < server/src/tests/fixtures/protocol/cursor-3.27.22-agent-client-message.textproto \
  > server/src/tests/fixtures/protocol/cursor-3.27.22-agent-client-message.bin
```

`support/cursor-protocol-extractor/scripts/verify_snapshot.sh` checks the file
name, matching textproto source, documented SHA-256 and version pin; it does not
re-encode the textproto.