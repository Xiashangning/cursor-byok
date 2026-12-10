import { defineProviderPlugin } from "cursor-byok:plugin";
import { traeBrowserOAuth } from "./oauth.ts";
import { traeProvider } from "./provider.ts";
import { credentialImport, presentAccount, refreshAccount, RESOURCE_TYPE } from "./resources.ts";

export default defineProviderPlugin({
  providers: [traeProvider],
  resources: [{
    type: RESOURCE_TYPE,
    displayName: { "en-US": "Trae CN accounts", "zh-CN": "Trae 国内版账号" },
    add: [traeBrowserOAuth],
    import: credentialImport,
    present: presentAccount,
    refresh: refreshAccount,
  }],
});
