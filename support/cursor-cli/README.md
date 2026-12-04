# Cursor CLI through local BYOK

This opt-in launcher supports the official **macOS** Cursor CLI. It is source
tooling, not an automatic desktop installer feature. Keep both files
(`cursor-byok` and `launcher.cjs`) together. It does not replace `agent`,
install the CLI, change `PATH`, or copy provider API keys.

## Setup and use

1. Install the official macOS CLI following
   [Cursor's installation instructions](https://cursor.com/docs/cli/installation).
   Its standard package location is `~/.local/share/cursor-agent/versions`.
2. Run Cursor BYOK, configure a model, and enable Cursor integration. Keep the
   helper running.
3. From this directory, start a new CLI session:

   ```bash
   bash ./cursor-byok --list-models
   bash ./cursor-byok --model <hash-from-list>
   ```

   Use a configured model's hash from the list. No provider ID or model hash is
   built into the launcher. To work in another directory, invoke the script by
   its absolute path or pass the CLI's `--workspace` option. The CLI may save a
   selection made with `--model` as its new default.

The launcher selects the latest installed version, reads the helper's current
service port from its `service.runtime.json` process-lifecycle discovery file in
read-only mode, and checks integration status before starting. The file is
published after the server binds and removed when it stops; a saved
`service_port` of `0` therefore still works without writing the actual port back
to settings. CLI configuration lives in `~/.cursor-byok/cli`. When the absolute
`CURSOR_BYOK_DATA_DIR` environment variable is set, the launcher uses that
directory instead, matching the server's data directory.

Model requests go to the local service. Other CLI traffic uses its local proxy,
and the public BYOK CA is trusted only by the child process. The built-in local
identity is held in the CLI's memory credential store, not written to the normal
Cursor account credential store. The shell's proxy variables are unchanged.

This relies on Cursor CLI runtime settings verified with
`2026.09.10-fd3934a`; future CLI changes may require updating the launcher.
If the helper is stopped or integration is disabled, startup fails explicitly.
To stop using this setup, run the original CLI directly. The optional BYOK CLI
configuration can be backed up separately; the helper's model database remains
the single source of provider configuration.

## Validation

Run the launcher checks with Node 24 (or the CLI's bundled Node):

```bash
node --test support/cursor-cli/launcher.test.cjs
```

The desktop project builds macOS applications for Apple Silicon and Intel.
Published upstream v0.1.7 packages predate these changes. Fork builds must state
their source commit and validation results. A successful build or CLI version
check does not verify real-provider requests on a Mac; validate a model response
and a Read tool call after configuring that machine.