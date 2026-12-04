import { defineProviderPlugin } from "cursor-byok:plugin";

export default defineProviderPlugin({
  providers: [{
    id: "test",
    displayName: "Test",
    providerType: "test",
    async invoke(_input, _output, context) {
      try {
        await context.network.fetch("https://127.0.0.1:9/", {
          method: "POST",
          body: "x".repeat(2 * 1024 * 1024),
        });
      } catch {
        // The transport assertion is that the host received the large body.
      }
      return { status: "completed" };
    },
  }],
});
