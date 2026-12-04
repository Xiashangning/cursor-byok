import { defineProviderPlugin } from "cursor-byok:plugin";
import type { ResourceSnapshot } from "cursor-byok:resource";

const account = (resource: ResourceSnapshot) => resource.privateData as Record<string, unknown>;

export default defineProviderPlugin({
  providers: [{
    id: "vendor",
    displayName: "Vendor browser test",
    providerType: "test",
    resourceType: "account",
    models: {
      list: ({ resource }) =>
        Promise.resolve([{
          id: "model-from-callback",
          displayName: "Model from callback",
          privateData: { userId: resource ? account(resource)["user_id"] : null },
        }]),
    },
    invoke: () => Promise.resolve({ status: "completed" }),
  }],
  resources: [{
    type: "account",
    displayName: "Vendor account",
    add: [{
      type: "oauth2.browser",
      id: "vendor-browser",
      displayName: "Browser authorization",
      begin: ({ redirectUri, state }) =>
        Promise.resolve({
          session: { device: "device-1" },
          authorizationUrl: `https://vendor.invalid/authorize?redirect_uri=${
            encodeURIComponent(redirectUri)
          }&state=${state}`,
          expiresAtMs: Date.now() + 60_000,
        }),
      complete: (session, { parameters }) => {
        const data = parameters as Record<string, string>;
        const jwt = JSON.parse(data.userJwt) as { Token: string; RefreshToken: string };
        const info = JSON.parse(data.userInfo) as { UserID: string };
        return Promise.resolve([{
          key: `vendor:${info.UserID}`,
          privateData: {
            access_token: jwt.Token,
            refresh_token: jwt.RefreshToken,
            user_id: info.UserID,
            device: (session as Record<string, string>).device,
          },
        }]);
      },
    }],
    present: (resource) => ({ displayName: String(account(resource)["user_id"]) }),
  }],
});
