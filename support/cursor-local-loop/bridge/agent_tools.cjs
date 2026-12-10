// WebSearch/WebFetch/GenerateImage frame client for the real 3.27 aiToolsClient surface.
// The runtime passes protobuf messages and consumes matching protobuf results;
// frames only carry raw protobuf bytes.
"use strict";

const { protocolError } = require("./protocol.cjs");

const WEB_SEARCH = "web_search";
const WEB_FETCH = "web_fetch";
const GENERATE_IMAGE = "generate_image";
const X_SEARCH = "x_search";

function isBytes(value) {
  return Buffer.isBuffer(value) || value instanceof Uint8Array;
}

function requestBytes(request) {
  if (isBytes(request)) return Buffer.from(request);
  if (request && typeof request.toBinary === "function") {
    const bytes = request.toBinary();
    if (!isBytes(bytes)) throw protocolError("protocol-error", "web tool request did not encode to bytes");
    return Buffer.from(bytes);
  }
  throw protocolError("protocol-error", "web tool request must be a protobuf message or bytes");
}

function readVarint(buffer, state) {
  let value = 0;
  let shift = 0;
  for (;;) {
    if (state.offset >= buffer.length) throw protocolError("protocol-error", "web tool result has a truncated varint");
    const byte = buffer[state.offset++];
    value += (byte & 0x7f) * 2 ** shift;
    if ((byte & 0x80) === 0) return value;
    shift += 7;
    if (shift > 49) throw protocolError("protocol-error", "web tool result has an oversized varint");
  }
}

function readFields(buffer) {
  const state = { offset: 0 };
  const fields = new Map();
  while (state.offset < buffer.length) {
    const key = readVarint(buffer, state);
    const number = Math.floor(key / 8);
    const wire = key & 7;
    if (number === 0) throw protocolError("protocol-error", "web tool result has field number zero");
    let value;
    switch (wire) {
      case 0:
        value = readVarint(buffer, state);
        break;
      case 1:
        if (state.offset + 8 > buffer.length) throw protocolError("protocol-error", "web tool result is truncated");
        value = buffer.subarray(state.offset, state.offset + 8);
        state.offset += 8;
        break;
      case 2: {
        const length = readVarint(buffer, state);
        if (state.offset + length > buffer.length) throw protocolError("protocol-error", "web tool result is truncated");
        value = buffer.subarray(state.offset, state.offset + length);
        state.offset += length;
        break;
      }
      case 5:
        if (state.offset + 4 > buffer.length) throw protocolError("protocol-error", "web tool result is truncated");
        value = buffer.subarray(state.offset, state.offset + 4);
        state.offset += 4;
        break;
      default:
        throw protocolError("protocol-error", `web tool result uses unsupported wire type ${wire}`);
    }
    const entries = fields.get(number) || [];
    entries.push(value);
    fields.set(number, entries);
  }
  return fields;
}

function textField(fields, number) {
  const entries = fields.get(number);
  if (!entries) return "";
  return Buffer.from(entries[entries.length - 1]).toString("utf8");
}

function boolField(fields, number) {
  const entries = fields.get(number);
  return entries ? entries[entries.length - 1] !== 0 : false;
}

function decodeWebSearchResponse(bytes) {
  const fields = readFields(bytes);
  const documents = (fields.get(2) || []).map((document) => {
    const entry = readFields(document);
    return { url: textField(entry, 1), title: textField(entry, 2), text: textField(entry, 3) };
  });
  const answer = textField(fields, 1);
  return { ...(answer.length === 0 ? {} : { answer }), documents };
}

function decodeWebFetchResponse(bytes) {
  const fields = readFields(bytes);
  const success = fields.get(1);
  if (success) {
    return { result: { case: "success", value: { content: textField(readFields(success.at(-1)), 1) } } };
  }
  const failure = fields.get(2);
  if (failure) {
    const entry = readFields(failure.at(-1));
    return {
      result: {
        case: "error",
        value: { error: textField(entry, 1), isTimeout: boolField(entry, 2) },
      },
    };
  }
  return { result: { case: undefined } };
}

function decodeGenerateImageResponse(bytes) {
  const fields = readFields(bytes);
  const success = fields.get(1);
  if (success) {
    const entry = readFields(success.at(-1));
    return {
      result: {
        case: "success",
        value: { imageData: textField(entry, 1), mimeType: textField(entry, 2) },
      },
    };
  }
  const failure = fields.get(2);
  if (failure) {
    const entry = readFields(failure.at(-1));
    const providerStatusCode = entry.get(3)?.at(-1);
    return {
      result: {
        case: "error",
        value: {
          error: textField(entry, 1),
          modelRestricted: boolField(entry, 2),
          ...(providerStatusCode === undefined ? {} : { providerStatusCode }),
          contentSafetyBlocked: boolField(entry, 4),
        },
      },
    };
  }
  return { result: { case: undefined } };
}

function createAgentToolsClient(options) {
  if (!options?.transport || typeof options.transport.request !== "function") {
    throw new TypeError("createAgentToolsClient requires a frame transport");
  }
  const { transport } = options;

  async function call(tool, request, callOptions) {
    const signal = callOptions?.signal;
    if (signal?.aborted) throw protocolError("request-cancelled", `${tool} was cancelled before send`);
    const bytes = requestBytes(request);
    let response;
    try {
      response = await transport.request(
        "agent_tool_request",
        { tool, data_base64: bytes.toString("base64") },
        {
          expectedType: "agent_tool_result",
          cancelType: "agent_tool_cancel",
          signal,
          // Rust owns the tool deadline; a second timer races its RPC error.
          timeoutMs: null,
        },
      );
    } catch (error) {
      if (signal?.aborted) throw protocolError("request-cancelled", `${tool} was cancelled`);
      throw error;
    }
    if (signal?.aborted) throw protocolError("request-cancelled", `${tool} was cancelled`);
    if (response.error) {
      const runtime = require("../generated/runtime.cjs");
      const entry = Object.entries(runtime.Code).find(([name, value]) =>
        typeof value === "number" && name.toLowerCase() === response.error.code.replaceAll("_", ""),
      );
      if (entry) throw new runtime.ConnectError(response.error.message, entry[1]);
      throw protocolError(response.error.code, response.error.message, { retry: response.error.retry });
    }
    if (response.data_base64 === null || response.data_base64 === undefined) {
      throw protocolError("protocol-error", `${tool} result carried no data`);
    }
    return Buffer.from(response.data_base64, "base64");
  }

  async function unsupported(tool) {
    throw protocolError("unsupported-tool", `${tool} is not supported by this local loop`);
  }

  return Object.freeze({
    async runWebSearch(request, callOptions) {
      return decodeWebSearchResponse(await call(WEB_SEARCH, request, callOptions));
    },
    async runWebFetch(request, callOptions) {
      return decodeWebFetchResponse(await call(WEB_FETCH, request, callOptions));
    },
    async runGenerateImage(request, callOptions) {
      return decodeGenerateImageResponse(await call(GENERATE_IMAGE, request, callOptions));
    },
    async runXSearch() {
      return unsupported(X_SEARCH);
    },
  });
}

module.exports = Object.freeze({
  createAgentToolsClient,
});