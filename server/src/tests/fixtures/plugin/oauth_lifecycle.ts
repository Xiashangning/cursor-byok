import { defineProviderPlugin } from "cursor-byok:plugin";

export default defineProviderPlugin({
  providers: [],
  resources: [{
    type: "account",
    displayName: "Account",
    add: [{
      type: "oauth2.0",
      id: "device",
      displayName: "Sign in",
      begin: () =>
        Promise.resolve({
          session: { step: "poll" },
          userCode: "CODE",
          verificationUrl: "https://example.com/device",
          expiresAtMs: Date.now() + 600_000,
          pollIntervalMs: 1_000,
        }),
      async poll() {
        // The host's clear must wait for this in-flight write; the test releases
        // the poll only after it has observed that clear is blocked.
        while (true) {
          let release = "";
          try {
            release = Deno.readTextFileSync("./oauth-release.txt").trim();
          } catch {
            release = "";
          }
          if (release === "go") break;
          await new Promise((resolve) => setTimeout(resolve, 10));
        }
        return {
          status: "completed",
          resources: [{ key: "late", privateData: { token: "late-token" } }],
        };
      },
    }],
    present: () => ({ displayName: "Account", metrics: [] }),
  }],
});
