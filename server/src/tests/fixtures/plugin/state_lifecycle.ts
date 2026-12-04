import { defineProviderPlugin } from "cursor-byok:plugin";

export default defineProviderPlugin({
  providers: [{
    id: "empty",
    displayName: "Empty models",
    providerType: "test",
    models: { list: () => Promise.resolve([]) },
    invoke: () => Promise.resolve({ status: "completed" }),
  }],
  resources: [{
    type: "account",
    displayName: "Account",
    present: () => ({ displayName: "Account", metrics: [] }),
    refresh: (resource) => Promise.resolve({ privateData: { ...resource.privateData as Record<string, never>, seenToken: (resource.privateData as Record<string, never>).token } }),
  }],
});
