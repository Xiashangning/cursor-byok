import { defineProviderPlugin } from "cursor-byok:plugin";

const UPSTREAM = "commit/upstream";
// Only the output-limit probe opts into this marker, so the default fixture
// output never carries test-only telemetry into other consumers.
const OUTPUT_LIMIT_PROBE = "probe-output-limit";

// Echoes facts from the host request so the integration test can prove the
// Commit prompt and staged diff crossed into the plugin, not just that a model
// ID resolved. Only a real worker invocation can produce this text.
export default defineProviderPlugin({
  providers: [
    {
      id: "commit",
      displayName: "Commit Provider",
      providerType: "test",
      models: {
        list: () => Promise.resolve([{ id: UPSTREAM, displayName: "Commit Model" }]),
      },
      invoke(input, output) {
        let text = "";
        for (const message of input.request.messages) {
          if (message.role !== "user") continue;
          for (const part of message.content) {
            if (part.type === "text") text += part.text;
          }
        }
        const diff = text.includes("plugin-private-diff") ? "diff" : "missing-diff";
        const prompt = input.request.instructions.trim().length > 0 ? "prompt" : "missing-prompt";
        output.emit({ type: "text-start" });
        const base = `feat: ${diff} ${prompt} ${input.model.id}`;
        output.emit({
          type: "text-delta",
          text: input.request.instructions.includes(OUTPUT_LIMIT_PROBE) ? `${base} maxOutputTokens=${String(input.request.maxOutputTokens)}` : base,
        });
        output.emit({ type: "text-end" });
        output.emit({ type: "done", reason: "stop" });
        return Promise.resolve({ status: "completed" });
      },
    },
  ],
});
