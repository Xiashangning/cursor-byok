import { assert, assertEquals } from "../../../../plugins/tests/helpers.ts";
import { isAuthenticationError, isQuotaError, isTimeoutError } from "../../../plugin/sdk/plugin.ts";

Deno.test("SDK upstream timeouts stay transient instead of becoming authentication failures", () => {
  for (
    const message of [
      "first token timeout",
      "UPSTREAM_TIMEOUT",
      "request timed out",
      "deadline exceeded",
    ]
  ) {
    const error = { status: null, message };
    assert(isTimeoutError(error), message);
    assert(!isAuthenticationError(error), message);
  }
  assertEquals(isAuthenticationError({ status: 504, message: "upstream timeout" }), false);
  assertEquals(isAuthenticationError({ status: 401, message: "first token timeout" }), true);
});

Deno.test("SDK upstream authentication and quota classifiers keep protocol-independent signals", () => {
  for (
    const error of [
      { status: 401, message: "denied" },
      { status: 403, message: "denied" },
      { status: null, message: "Login expired" },
      { status: null, message: "invalid token" },
      { status: null, message: "token expired" },
      { status: null, message: "unauthorized" },
    ]
  ) {
    assert(isAuthenticationError(error), error.message);
  }
  assertEquals(isAuthenticationError({ status: null, message: "model is queued" }), false);

  for (
    const error of [
      { status: 429, message: "slow down" },
      { status: null, message: "EXCEED_QUOTA" },
      { status: null, message: "quota exceeded" },
      { status: null, message: "quota_exceeded" },
    ]
  ) {
    assert(isQuotaError(error), error.message);
  }
  assertEquals(isQuotaError({ status: 500, message: "upstream unavailable" }), false);
});
