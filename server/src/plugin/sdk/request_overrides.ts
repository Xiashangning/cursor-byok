import type { JsonValue, NetworkRequestInit } from "./plugin.ts";

export type PluginRequestOverrides = {
  headers?: Record<string, string>;
  /** Null is the host's disabled value; null values inside the object remain leaf patches. */
  extraParams?: Record<string, JsonValue> | null;
};

const protectedBodyFields = new Set([
  "model",
  "stream",
  "messages",
  "input",
  "tools",
  "system",
  "instructions",
  "prompt_cache_key",
]);

export function applyPluginRequestOverrides(
  init: NetworkRequestInit,
  overrides?: PluginRequestOverrides,
): NetworkRequestInit {
  if (init.purpose !== "model" || !overrides) return init;
  const headers = overrides.headers ? { ...init.headers, ...overrides.headers } : init.headers;
  if (overrides.extraParams === undefined || overrides.extraParams === null) {
    return { ...init, headers };
  }
  validateExtraParams(overrides.extraParams);
  if (init.extraParamsApplied === true) return { ...init, headers };
  let body: unknown;
  try {
    body = JSON.parse(init.body ?? "null");
  } catch {
    throw new Error("model extra params require a JSON object request body");
  }
  if (!isJsonObject(body)) {
    throw new Error("model extra params require a JSON object request body");
  }
  return {
    ...init,
    headers,
    body: JSON.stringify(mergeExtraParams(body, overrides.extraParams)),
  };
}

/** Apply the host's full-body patch before a provider encodes its private wire format. */
export function applyPluginExtraParams(
  body: Record<string, JsonValue>,
  extraParams?: Record<string, JsonValue> | null,
): Record<string, JsonValue> {
  if (extraParams === undefined || extraParams === null) return body;
  validateExtraParams(extraParams);
  return mergeExtraParams(body, extraParams);
}

function validateExtraParams(extraParams: Record<string, JsonValue>): void {
  if (!isJsonObject(extraParams)) {
    throw new Error("model extra params must be an object");
  }
  for (const name of Object.keys(extraParams)) {
    if (protectedBodyFields.has(name)) {
      throw new Error(`model extra params cannot replace ${name}`);
    }
  }
}

function isJsonObject(value: unknown): value is Record<string, JsonValue> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Extra params patch the generated request body. Nested objects merge
 * recursively so a custom `reasoning.summary` keeps the generated
 * `reasoning.effort`; other values, including an explicit null or an array,
 * replace the generated value as a leaf.
 */
function mergeExtraParams(
  body: Record<string, JsonValue>,
  extraParams: Record<string, JsonValue>,
): Record<string, JsonValue> {
  // A Map keeps every JSON key literal, including "__proto__"; Object.fromEntries
  // then defines own properties without invoking prototype setters.
  const merged = new Map<string, JsonValue>(Object.entries(body));
  for (const [name, value] of Object.entries(extraParams)) {
    const generated = merged.get(name);
    merged.set(
      name,
      isJsonObject(generated) && isJsonObject(value) ? mergeExtraParams(generated, value) : value,
    );
  }
  return Object.fromEntries(merged);
}
