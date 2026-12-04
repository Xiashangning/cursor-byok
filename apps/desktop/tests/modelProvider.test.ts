import assert from "node:assert/strict";
import test from "node:test";

import { modelProviderName } from "../src/shared/utils/modelProvider.ts";

test("a configured group name labels the model", () => {
  assert.equal(
    modelProviderName({
      group_name: "  Team Gateway  ",
      base_url: "https://api.example.com/v1",
    }),
    "Team Gateway",
  );
});

test("an ungrouped model is labeled by its lowercased URL host", () => {
  assert.equal(
    modelProviderName({
      group_name: null,
      base_url: "https://API.Example.COM/v1/chat/completions",
    }),
    "api.example.com",
  );
});

test("a bare host without a scheme still yields its host", () => {
  assert.equal(
    modelProviderName({
      group_name: "",
      base_url: "Proxy.Example.COM/v1",
    }),
    "proxy.example.com",
  );
});

test("an unparseable address is shown unchanged", () => {
  assert.equal(
    modelProviderName({
      group_name: null,
      base_url: "not a url",
    }),
    "not a url",
  );
});
