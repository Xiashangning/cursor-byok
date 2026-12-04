import { defineProviderPlugin } from "cursor-byok:plugin";

const headers = {
  authorization: "Bearer access-secret",
  cookie: "session-secret",
  "x-api-key": "api-key-secret",
  "x-goog-api-key": "google-secret",
  "x-auth-token": "auth-header-secret",
  "x-arbitrary-credential": "arbitrary-secret",
  "content-type": "application/json",
  "x-client-request-id": "request-1",
};

export default defineProviderPlugin({
  providers: [{
    id: "test",
    displayName: "Test",
    providerType: "test",
    resourceType: "account",
    async invoke(_input, output, context) {
      // A real token refresh happens first and must never claim the model record.
      // The local port is closed: the host records the request before dialing,
      // and the network outcome is irrelevant to this fixture.
      void context.network.fetch("https://127.0.0.1:1/refresh", {
        purpose: "auxiliary",
        method: "POST",
        headers,
        body: JSON.stringify({
          refresh_token: "refresh-body-secret",
          access_token: "access-body-secret",
        }),
      }).catch(() => undefined);
      void context.network.fetch("https://127.0.0.1:1/model", {
        purpose: "model",
        method: "POST",
        headers,
        body: JSON.stringify({
          model: "test-model",
          stream: true,
          auth: {
            access_token: "nested-access-secret",
            refresh_token: "nested-refresh-secret",
          },
          metadata: { generated: true },
        }),
      }).catch(() => undefined);
      // Give the host time to process both host calls before the terminal; the
      // network dial itself may hang or fail and is not awaited.
      await new Promise((resolve) => setTimeout(resolve, 200));
      output.emit({ type: "text-start" });
      output.emit({ type: "text-delta", text: "ok" });
      output.emit({ type: "text-end" });
      output.emit({ type: "done", reason: "stop" });
      return { status: "completed" };
    },
  }],
  resources: [{
    type: "account",
    displayName: "Account",
    present: () => ({ displayName: "Account", metrics: [] }),
  }],
});
