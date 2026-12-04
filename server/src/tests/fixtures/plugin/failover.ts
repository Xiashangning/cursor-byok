import { defineProviderPlugin } from "cursor-byok:plugin";

let pendingWaiters: Array<() => void> = [];
let pending = 0;
let attempts = 0;
export default defineProviderPlugin({
  resources: [{
    type: "account",
    displayName: "Account",
    present: () => ({ displayName: "Fixture", metrics: [] }),
    actions: [{
      id: "wait-idle",
      displayName: "Wait for cancellation",
      async run() {
        if (pending > 0) await new Promise<void>((resolve) => pendingWaiters.push(resolve));
        return { title: "idle", cards: [] };
      },
    }],
  }],
  providers: [{
    id: "test",
    displayName: "Test",
    providerType: "test",
    resourceType: "account",
    async invoke(input, output, context) {
      attempts++;
      if (input.model.id === "disabled-extra-params") {
        const shape = input.extraParams === null ? "null" : "not-null";
        let network = "not-reached";
        try {
          await context.network.fetch("https://127.0.0.1/model", {
            purpose: "model",
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ model: "fixture", stream: true }),
          });
          network = "response";
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          if (message.includes("model extra params")) throw error;
          network = "host";
        }
        output.emit({ type: "text-start" });
        output.emit({ type: "text-delta", text: `${shape};${network}` });
        output.emit({ type: "text-end" });
        output.emit({ type: "done", reason: "stop" });
        return Promise.resolve({ status: "completed" });
      }
      if (input.model.id.startsWith("done-")) {
        output.emit({ type: "text-start" });
        output.emit({ type: "text-delta", text: "terminal" });
        output.emit({ type: "text-end" });
        output.emit({ type: "done", reason: "stop" });
        if (input.model.id === "done-completed-patch") return Promise.resolve({ status: "completed", patch: { privateData: { token: "rotated" } } });
        if (input.model.id === "done-throw") throw new Error("late worker error");
        if (input.model.id === "done-pending") {
          pending++;
          return new Promise((_resolve, reject) =>
            context.signal.addEventListener("abort", () => {
              pending--;
              for (const resolve of pendingWaiters) resolve();
              pendingWaiters = [];
              reject(new Error("cancelled"));
            }, { once: true })
          );
        }
        if (input.model.id === "done-silent") {
          // Never settles and ignores abort: only the host-side post-Done
          // deadline can clean up this invocation.
          return new Promise(() => {});
        }
        if (input.model.id === "done-crash") {
          // Let the queued done event reach the host, then exit the whole
          // worker process: the model terminal must stay completed and the
          // next invocation must get a fresh generation.
          setTimeout(() => Deno.exit(7), 150);
          return new Promise(() => {});
        }
        return Promise.resolve({ status: input.model.id === "done-request-error" ? "request-error" : "resource-error", message: "late error", patch: { state: { status: "invalid" } } });
      }
      if (input.model.id === "after-output") {
        output.emit({ type: "text-start" });
        output.emit({ type: "text-delta", text: `attempt:${attempts}` });
      }
      if (attempts === 1 || input.model.id === "after-output") {
        return Promise.resolve({ status: "resource-error", message: "fixture quota", patch: { state: { status: "invalid", message: "fixture quota" } } });
      }
      output.emit({ type: "text-start" });
      output.emit({ type: "text-delta", text: `attempt:${attempts}` });
      output.emit({ type: "text-end" });
      output.emit({ type: "done", reason: "stop" });
      return Promise.resolve({ status: "completed" });
    },
  }],
});
