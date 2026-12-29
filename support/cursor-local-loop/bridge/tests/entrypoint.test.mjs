// Drives the real entrypoint over the frozen frame protocol: hello, a text
// run, the client RequestContext exec response, provider stream frames, and
// the terminal turn_end. No fake serveRun and no fake hosted session.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomUUID } from "node:crypto";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createRuntimeInferenceClient } = require("../entrypoint.cjs");
const { createTurnOwner } = require("../turn.cjs");

const ENTRYPOINT = path.join(path.dirname(new URL(import.meta.url).pathname), "..", "entrypoint.cjs");
const LIFECYCLE = "55555555-5555-4555-8555-555555555555";

function frame(type, fields) {
  const body = Buffer.from(
    JSON.stringify({ protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields }),
    "utf8",
  );
  const prefix = Buffer.alloc(4);
  prefix.writeUInt32BE(body.length, 0);
  return Buffer.concat([prefix, body]);
}

class Harness {
  constructor(child) {
    this.child = child;
    this.buffer = Buffer.alloc(0);
    this.frames = [];
    this.waiters = [];
    child.stdout.on("data", (chunk) => this.push(chunk));
    child.stderr.on("data", (chunk) => {
      this.stderr = `${this.stderr || ""}${chunk.toString("utf8")}`;
    });
  }

  push(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    for (;;) {
      if (this.buffer.length < 4) return;
      const length = this.buffer.readUInt32BE(0);
      if (this.buffer.length < 4 + length) return;
      const value = JSON.parse(this.buffer.subarray(4, 4 + length).toString("utf8"));
      this.buffer = this.buffer.subarray(4 + length);
      this.frames.push(value);
      for (const waiter of [...this.waiters]) waiter();
    }
  }

  async next(predicate, timeoutMs = 20_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const index = this.frames.findIndex(predicate);
      if (index >= 0) return this.frames.splice(index, 1)[0];
      if (Date.now() > deadline) {
        throw new Error(`timed out waiting for frame; seen ${JSON.stringify(this.frames).slice(0, 2000)}; stderr ${this.stderr}`);
      }
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, 50);
        this.waiters.push(() => {
          clearTimeout(timer);
          resolve();
        });
      });
    }
  }

  send(type, fields) {
    this.child.stdin.write(frame(type, fields));
  }
}

async function startEntrypoint() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "byok-entrypoint-"));
  const lockPath = path.join(root, "local-loop.lock");
  fs.writeFileSync(lockPath, "");
  const fd = fs.openSync(lockPath, "r");
  const child = spawn(process.execPath, [ENTRYPOINT], {
    env: {
      ...process.env,
      BYOK_LOCAL_LOOP_LOCK_FD: "3",
      BYOK_LOCAL_LOOP_LOCK_PATH: lockPath,
    },
    stdio: ["pipe", "pipe", "pipe", fd],
  });
  const harness = new Harness(child);
  const cleanup = async () => {
    child.kill("SIGKILL");
    fs.closeSync(fd);
    fs.rmSync(root, { recursive: true, force: true });
  };
  await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("spawn", resolve);
  });
  return { harness, cleanup, root };
}

function userState(text) {
  return new runtime.ConversationStateStructure({
    rootPromptMessagesJson: [Buffer.from(JSON.stringify({ role: "user", content: text }))],
  });
}

function runRequestMessage(text) {
  const message = new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationId: "conversation-1",
        conversationState: userState(text),
        action: new runtime.ConversationAction({
          action: { case: "userMessageAction", value: { userMessage: text } },
        }),
        modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
        requestedModel: new runtime.RequestedModel({ modelId: "byok-model" }),
      }),
    },
  });
  return message.toBinary();
}

function readyBytes() {
  return new runtime.RunInferenceRunReady({
    resolvedModel: new runtime.InferenceRequestedModel({ modelId: "byok-model", builtInModel: true }),
    acceptsClientHeartbeat: true,
    acceptsAbortedFinish: true,
    promptModelMetadata: new runtime.RunInferencePromptModelMetadata({
      vendor: "openai",
      promptVersion: "gpt5-codex",
      isCodexFamily: true,
      isGpt53Codex: true,
    }),
  }).toBinary();
}

function textResponse(text, isFinal) {
  return new runtime.InferenceStreamResponse({
    response: { case: "textPart", value: { text, isFinal } },
  }).toBinary();
}

function usageResponse(prompt, completion) {
  return new runtime.InferenceStreamResponse({
    response: {
      case: "usage",
      value: { promptTokens: prompt, completionTokens: completion, totalTokens: prompt + completion },
    },
  }).toBinary();
}

function invokeModelMessage(invocationId) {
  return new runtime.RunInferenceClientMessage({
    message: {
      case: "invokeModel",
      value: new runtime.RunInferenceInvokeModel({
        invocationId,
        request: new runtime.InferenceStreamRequest(),
      }),
    },
  });
}

async function assertCancelFailureIsObserved(alreadyAborted) {
  const controller = new AbortController();
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const unhandled = [];
  const onUnhandled = (error) => unhandled.push(error);
  process.on("unhandledRejection", onUnhandled);
  try {
    const inference = {
      cancelInvocation: async () => {
        throw Object.assign(new Error("cancel ack failed"), { code: "protocol-error" });
      },
      invoke: async function* () {
        started.resolve();
        await release.promise;
        throw Object.assign(new Error("invocation cancelled"), { code: "request-cancelled" });
      },
    };
    const client = createRuntimeInferenceClient({
      inference,
      turnContext: { getStore: () => ({ run: { inferenceRunId: "run-1" }, context: {} }) },
    });
    const requests = (async function* () {
      yield invokeModelMessage(`wire-${alreadyAborted ? "pre" : "event"}-cancel`);
    })();
    if (alreadyAborted) controller.abort();
    const output = client.runInference(requests, { signal: controller.signal });
    const pending = output.next();
    await started.promise;
    if (!alreadyAborted) controller.abort();
    await new Promise((resolve) => setImmediate(resolve));
    await new Promise((resolve) => setImmediate(resolve));
    release.resolve();
    const message = (await pending).value;
    assert.equal(message.message.case, "invocationEnd");
    assert.equal(message.message.value.error.code, 1);
    assert.equal((await output.next()).done, true);
    assert.deepEqual(unhandled, []);
  } finally {
    release.resolve();
    process.removeListener("unhandledRejection", onUnhandled);
  }
}

test("turn owner forwards Task resume events without a transport turn id", () => {
  const calls = [];
  const context = { sessionId: "child" };
  const turns = createTurnOwner({
    lifecycleId: LIFECYCLE,
    host: {
      recordSubagentStarted(...args) {
        calls.push(args);
        return true;
      },
    },
  });
  assert.equal(turns.recordSubagentStarted(context, "child"), true);
  assert.deepEqual(calls, [[context, "child"]]);
});

test("runtime inference relays native Connect errors through invocationEnd", async () => {
  const error = new runtime.ConnectError("provider temporarily unavailable", runtime.Code.Unavailable);
  error.details.push({ type: "example.ErrorDetail", value: new Uint8Array([8, 1]) });
  const client = createRuntimeInferenceClient({
    inference: { invoke: async function* () { throw error; } },
    turnContext: { getStore: () => ({ run: { inferenceRunId: "run-1" }, context: {} }) },
  });
  const requests = (async function* () { yield invokeModelMessage("wire-error"); })();
  const output = client.runInference(requests, {});
  const { value } = await output.next();
  assert.equal(value.message.case, "invocationEnd");
  const terminal = runtime.RunInferenceServerMessage.fromBinary(value.toBinary()).message.value;
  assert.equal(terminal.invocationId, "wire-error");
  assert.equal(terminal.error.code, runtime.Code.Unavailable);
  assert.equal(terminal.error.message, "provider temporarily unavailable");
  assert.deepEqual(terminal.error.details.map(({ type, value }) => [type, [...value]]), [
    ["example.ErrorDetail", [8, 1]],
  ]);
  assert.equal((await output.next()).done, true);
});

test("runtime inference observes an abort-event cancellation failure", async () => {
  await assertCancelFailureIsObserved(false);
});

test("runtime inference observes an already-aborted cancellation failure", async () => {
  await assertCancelFailureIsObserved(true);
});

test("runtime inference forwards a Rust heartbeat to the matching daemon run", async () => {
  const controller = new AbortController();
  const started = Promise.withResolvers();
  const requests = (async function* () {
    started.resolve();
    await new Promise(() => {});
  })();
  const client = createRuntimeInferenceClient({
    inference: {},
    turnContext: { getStore: () => ({ run: { inferenceRunId: "run-1" }, context: {} }) },
  });
  const output = client.runInference(requests, { signal: controller.signal });
  try {
    const pending = output.next();
    await started.promise;
    await client.handleHeartbeat({ inference_run_id: "run-1" });
    const message = (await pending).value;
    assert.equal(message.message.case, "heartbeat");
    assert.ok(message.message.value instanceof runtime.RunInferenceHeartbeat);
  } finally {
    controller.abort();
    await output.return();
  }
});

test("entrypoint runs a real text turn through serveRun and hosted sessions", async () => {
  const { harness, cleanup } = await startEntrypoint();
  try {
    harness.send("hello", {
      client_version: "3.27.22",
      target: require("../../generated/manifest.json").target,
      storage_dir: "/tmp/byok-entrypoint-storage",
      data_dir: "/tmp/byok-entrypoint-data",
      model_catalog_version: "1",
      node_version: process.versions.node,
      runtime_sha256: require("../../generated/manifest.json").files.find((file) => file.path === "runtime.cjs").sha256,
      manifest_sha256: (() => {
        const { createHash } = require("node:crypto");
        return createHash("sha256")
          .update(fs.readFileSync(path.join(path.dirname(ENTRYPOINT), "../generated/manifest.json")))
          .digest("hex");
      })(),
    });
    const ready = await harness.next((value) => value.type === "hello_ready");
    assert.equal(ready.protocol_version, 2);

    const turnId = "turn-1";
    harness.send("run_request", {
      correlation_id: 1,
      request_id: "request-1",
      session_id: "conversation-1",
      turn_id: turnId,
      data_base64: Buffer.from(runRequestMessage("hello")).toString("base64"),
      model_selection: { kind: "local", id: "byok-model", parameters: {} },
      model_config_fingerprint: "a".repeat(64),
      conversation_identity: { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
      workspace_override: null,
      switch_revision: null,
      generate_image_enabled: false,
    });

    let terminal = null;
    let invoked = false;
    let contextAnswered = false;
    for (;;) {
      const value = await harness.next(() => true);
      if (value.type === "turn_admission") {
        assert.equal(value.status, "accepted");
        assert.equal(value.error, null);
        continue;
      }
      if (value.type === "turn_end") {
        terminal = value;
        break;
      }
      if (value.type === "server_message") {
        const message = decoded(value);
        if (message.message?.case === "kvServerMessage") {
          const kv = message.message.value;
          if (kv.message.case === "getBlobArgs") {
            const blob = Buffer.from(JSON.stringify({ role: "user", content: "hello" }));
            const response = new runtime.AgentClientMessage({
              message: {
                case: "kvClientMessage",
                value: new runtime.KvClientMessage({
                  id: kv.id,
                  message: { case: "getBlobResult", value: { blobData: blob } },
                }),
              },
            });
            harness.send("client_message", {
              request_id: "request-1",
              session_id: "conversation-1",
              turn_id: turnId,
              data_base64: Buffer.from(response.toBinary()).toString("base64"),
            });
          } else if (kv.message.case === "setBlobArgs") {
            const response = new runtime.AgentClientMessage({
              message: {
                case: "kvClientMessage",
                value: new runtime.KvClientMessage({
                  id: kv.id,
                  message: { case: "setBlobResult", value: {} },
                }),
              },
            });
            harness.send("client_message", {
              request_id: "request-1",
              session_id: "conversation-1",
              turn_id: turnId,
              data_base64: Buffer.from(response.toBinary()).toString("base64"),
            });
          }
          continue;
        }
        if (message.message?.case === "execServerMessage" && !contextAnswered) {
          const exec = message.message.value;
          assert.equal(exec.message.case, "requestContextArgs");
          contextAnswered = true;
          const contextResponse = new runtime.AgentClientMessage({
            message: {
              case: "execClientMessage",
              value: new runtime.ExecClientMessage({
                id: exec.id,
                message: {
                  case: "requestContextResult",
                  value: {
                    result: {
                      case: "success",
                      value: {
                        requestContext: {
                          env: {
                            osVersion: "test",
                            workspacePaths: [],
                            shell: "/bin/sh",
                            timeZone: "UTC",
                            projectFolder: "/tmp",
                          },
                          rulesInfoComplete: true,
                          envInfoComplete: true,
                          repositoryInfoComplete: true,
                          customSubagentsInfoComplete: true,
                          mcpInfoComplete: true,
                          gitRepoInfoComplete: true,
                        },
                      },
                    },
                  },
                },
              }),
            },
          });
          harness.send("client_message", {
            request_id: "request-1",
            session_id: "conversation-1",
            turn_id: turnId,
            data_base64: Buffer.from(contextResponse.toBinary()).toString("base64"),
          });
        }
        continue;
      }
      if (value.type === "inference_run_request") {
        assert.equal(value.model_selection.id, "byok-model");
        assert.equal(value.model_config_fingerprint, "a".repeat(64));
        harness.send("inference_run_ready", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          data_base64: Buffer.from(readyBytes()).toString("base64"),
        });
        continue;
      }
      if (value.type === "inference_invoke") {
        assert.equal(invoked, false);
        invoked = true;
        const invoke = runtime.RunInferenceInvokeModel.fromBinary(Buffer.from(value.data_base64, "base64"));
        assert.equal(invoke.invocationId, value.wire_invocation_id);
        const request = invoke.request;
        assert.ok(request.messages.length > 0);
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(textResponse("Hello from the provider", false)).toString("base64"),
        });
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(textResponse("", true)).toString("base64"),
        });
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(usageResponse(11, 7)).toString("base64"),
          end: true,
        });
      }
    }
    assert.equal(invoked, true, harness.stderr);
    assert.equal(terminal.outcome, "completed");
    assert.equal(terminal.reason, "completed");
    assert.equal(terminal.error, null);
    assert.equal(terminal.usage, null);
    assert.deepEqual(terminal.drain, { status: "drained", pending_exec_ids: [] });
  } finally {
    await cleanup();
  }
});

function decoded(frame) {
  return runtime.AgentServerMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
}

test("entrypoint rejects a lock fd that does not match the inherited path", async () => {
  const { harness, cleanup, root } = await startEntrypoint();
  try {
    const other = path.join(root, "other.lock");
    fs.writeFileSync(other, "");
    const otherFd = fs.openSync(other, "r");
    try {
      harness.child.kill("SIGKILL");
      await new Promise((resolve) => harness.child.once("exit", resolve));
      const child = spawn(process.execPath, [ENTRYPOINT], {
        env: {
          ...process.env,
          BYOK_LOCAL_LOOP_LOCK_FD: "3",
          BYOK_LOCAL_LOOP_LOCK_PATH: path.join(root, "local-loop.lock"),
        },
        stdio: ["pipe", "pipe", "pipe", otherFd],
      });
      const stderr = [];
      child.stderr.on("data", (chunk) => stderr.push(chunk.toString("utf8")));
      const exit = await new Promise((resolve) => child.once("exit", (code) => resolve(code)));
      assert.equal(exit, 1);
      assert.match(stderr.join(""), /inherited lock fd does not match/);
    } finally {
      fs.closeSync(otherFd);
    }
  } finally {
    await cleanup();
  }
});
test("shutdown acknowledgement releases stdin and exits without supervisor EOF", { timeout: 5000 }, async () => {
  const { harness, cleanup, root } = await startEntrypoint();
  let timer;
  try {
    const manifest = require("../../generated/manifest.json");
    harness.send("hello", {
      client_version: "3.27.22", target: manifest.target,
      storage_dir: path.join(root, "storage"), data_dir: root,
      model_catalog_version: "1", node_version: process.versions.node,
      runtime_sha256: manifest.files.find(file => file.path === "runtime.cjs").sha256,
      manifest_sha256: require("node:crypto").createHash("sha256").update(fs.readFileSync(path.join(path.dirname(ENTRYPOINT), "../generated/manifest.json"))).digest("hex"),
    });
    await harness.next(frame => frame.type === "hello_ready");
    const exited = new Promise(resolve => harness.child.once("exit", (code, signal) => resolve({ code, signal })));
    harness.send("shutdown", { correlation_id: 1, reason: { code: "shutdown", message: "test" } });
    const ack = await harness.next(frame => frame.type === "shutdown_ack");
    assert.equal(ack.status, "clean");
    assert.deepEqual(ack.turns, []);
    assert.equal(ack.error, null);
    const result = await Promise.race([exited, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("Node kept stdin alive after shutdown_ack")), 2000);
    })]);
    assert.deepEqual(result, { code: 0, signal: null });
  } finally {
    clearTimeout(timer);
    await cleanup();
  }
});
