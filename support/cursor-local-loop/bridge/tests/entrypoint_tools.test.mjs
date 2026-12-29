// Drives the real entrypoint through WebSearch, GenerateImage, AskQuestion,
// and a client Read tool. The Rust side is a frame peer here; the Node runtime,
// serveRun, hosted session, resource lease, agent tools client, and frame
// protocol are the production implementations.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHash, randomUUID } from "node:crypto";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");

const ENTRYPOINT = path.join(path.dirname(new URL(import.meta.url).pathname), "..", "entrypoint.cjs");
const LIFECYCLE = "77777777-7777-4777-8777-777777777777";

function frame(type, fields) {
  const body = Buffer.from(
    JSON.stringify({ protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields }),
    "utf8",
  );
  const prefix = Buffer.alloc(4);
  prefix.writeUInt32BE(body.length, 0);
  return Buffer.concat([prefix, body]);
}

function varint(value) {
  const bytes = [];
  while (value > 0x7f) {
    bytes.push((value & 0x7f) | 0x80);
    value = Math.floor(value / 128);
  }
  bytes.push(value);
  return Buffer.from(bytes);
}

function field(number, payload) {
  return Buffer.concat([varint(number * 8 + 2), varint(payload.length), Buffer.from(payload)]);
}

function stringField(number, value) {
  return field(number, Buffer.from(value, "utf8"));
}

function varintField(number, value) {
  return Buffer.concat([varint(number * 8), varint(value)]);
}

function imageSuccessBytes(imageData, mimeType) {
  return field(1, Buffer.concat([stringField(1, imageData), stringField(2, mimeType)]));
}

function imageErrorBytes({ error, modelRestricted = false, providerStatusCode, contentSafetyBlocked = false }) {
  return field(2, Buffer.concat([
    stringField(1, error),
    varintField(2, modelRestricted ? 1 : 0),
    ...(providerStatusCode === undefined ? [] : [varintField(3, providerStatusCode)]),
    varintField(4, contentSafetyBlocked ? 1 : 0),
  ]));
}

function searchBytes(documents) {
  const parts = [];
  for (const document of documents) {
    parts.push(
      field(
        2,
        Buffer.concat([
          stringField(1, document.url),
          stringField(2, document.title),
          stringField(3, document.text),
        ]),
      ),
    );
  }
  return Buffer.concat(parts);
}

function fetchErrorBytes(message, isTimeout) {
  return field(2, Buffer.concat([stringField(1, message), Buffer.from([0x10, isTimeout ? 1 : 0])]));
}

class Harness {
  constructor(child) {
    this.child = child;
    this.buffer = Buffer.alloc(0);
    this.frames = [];
    this.waiters = [];
    this.seenTools = [];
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

  async next(predicate, timeoutMs = 30_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const index = this.frames.findIndex(predicate);
      if (index >= 0) {
        const found = this.frames.splice(index, 1)[0];
        return found;
      }
      if (Date.now() > deadline) {
        throw new Error(
          `timed out waiting for frame; seen ${JSON.stringify(this.frames).slice(0, 2000)}; stderr ${this.stderr}`,
        );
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

async function startEntrypoint({ steerClock = false } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "byok-entrypoint-tools-"));
  const storageDir = path.join(root, "storage");
  const dataDir = path.join(root, "data");
  fs.mkdirSync(storageDir, { recursive: true });
  fs.mkdirSync(dataDir, { recursive: true });
  const lockPath = path.join(root, "local-loop.lock");
  fs.writeFileSync(lockPath, "");
  const fd = fs.openSync(lockPath, "r");
  // Only advance the five-minute steer deadline; transport/tool clocks stay real.
  const clockModule = `
    const originalSetTimeout = globalThis.setTimeout;
    const originalClearTimeout = globalThis.clearTimeout;
    const deadlines = new Map();
    globalThis.setTimeout = (callback, delay, ...args) => {
      if (delay < 299000 || delay > 300000) return originalSetTimeout(callback, delay, ...args);
      const timer = { unref() { return this; } };
      deadlines.set(timer, () => callback(...args));
      return timer;
    };
    globalThis.clearTimeout = timer => {
      if (!deadlines.delete(timer)) originalClearTimeout(timer);
    };
    process.on('message', message => {
      if (message !== 'advance-steer-deadline') return;
      const callbacks = [...deadlines.values()];
      deadlines.clear();
      for (const callback of callbacks) callback();
      setImmediate(() => process.send('steer-deadline-advanced'));
    });
  `;
  const child = spawn(process.execPath, [
    ...(steerClock ? ["--import", `data:text/javascript,${encodeURIComponent(clockModule)}`] : []),
    ENTRYPOINT,
  ], {
    env: {
      ...process.env,
      BYOK_LOCAL_LOOP_LOCK_FD: "3",
      BYOK_LOCAL_LOOP_LOCK_PATH: lockPath,
    },
    stdio: ["pipe", "pipe", "pipe", fd, ...(steerClock ? ["ipc"] : [])],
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
  return { harness, cleanup, storageDir, dataDir };
}

const ROOT_PROMPT_MESSAGE = Buffer.from(JSON.stringify({ role: "user", content: "use a tool" }));

function userState() {
  return new runtime.ConversationStateStructure({
    rootPromptMessagesJson: [ROOT_PROMPT_MESSAGE],
  });
}

function runRequestMessage(inlineAgentContext = false, runId, sessionId = "conversation-tools", maxMode = false, userMessage = "use a tool") {
  return new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationId: sessionId,
        runId,
        conversationState: userState(),
        action: new runtime.ConversationAction({
          action: {
            case: "userMessageAction",
            value: {
              userMessage: inlineAgentContext
                ? { text: userMessage, messageId: "user-tools", mode: runtime.AgentMode.AGENT }
                : userMessage,
              requestContext: inlineAgentContext
                ? {
                    env: {
                      osVersion: "test",
                      workspacePaths: [],
                      shell: "/bin/sh",
                      timeZone: "UTC",
                      projectFolder: "/tmp",
                      terminalsFolder: "/ssh/terminals",
                    },
                  }
                : undefined,
            },
          },
        }),
        modelDetails: new runtime.ModelDetails({ modelId: "byok-model", maxMode }),
        requestedModel: new runtime.RequestedModel({ modelId: "byok-model", maxMode }),
      }),
    },
  }).toBinary();
}

function backgroundCompletionMessage(completions) {
  return new runtime.AgentClientMessage({
    message: {
      case: "conversationAction",
      value: {
        action: {
          case: "backgroundTaskCompletionAction",
          value: { completions },
        },
      },
    },
  }).toBinary();
}

function readyBytes(withSwitchMode = false, nativeSubagents = false, maxMode = false) {
  return new runtime.RunInferenceRunReady({
    resolvedModel: new runtime.InferenceRequestedModel({ modelId: "byok-model", builtInModel: true, maxMode }),
    acceptsClientHeartbeat: true,
    acceptsAbortedFinish: true,
    promptModelMetadata: runtime.RunInferencePromptModelMetadata.fromJson({
      vendor: "openai",
      promptVersion: "gpt5-codex",
      isCodexFamily: true,
      isGpt53Codex: true,
      featureFlags: nativeSubagents
        ? {
            useClientSideSubagent: { boolValue: true },
            subagentSupportInterrupt: { boolValue: true },
            enableNestedSubagents: { boolValue: true },
            enableAwaitForSubagents: { boolValue: true },
            enableBoundedSubagentAwait: { boolValue: true },
            longRunningJobs: { boolValue: true },
          }
        : {},
      agentModeConfigs: withSwitchMode
        ? ["agent", "chat", "plan", "debug", "triage", "multitask"].map((modeId) => ({
            modeId,
            enableAskQuestionTool: true,
            switchModeToolConfig: { targetModes: ["plan", "debug"] },
          }))
        : [],
    }),
  }).toBinary();
}

function textBytes(text, isFinal) {
  return new runtime.InferenceStreamResponse({
    response: { case: "textPart", value: { text, isFinal } },
  }).toBinary();
}

function toolCallBytes(name, args, toolCallId = "call-1", callSignature) {
  return new runtime.InferenceStreamResponse({
    response: {
      case: "toolCallPart",
      value: {
        toolCallId,
        toolName: name,
        args: JSON.stringify(args),
        isComplete: true,
        toolIndex: 0,
        callSignature,
      },
    },
  }).toBinary();
}

function emptyEnd() {
  return new runtime.InferenceStreamResponse().toBinary();
}

function usageBytes(prompt, completion) {
  return new runtime.InferenceStreamResponse({
    response: {
      case: "usage",
      value: { promptTokens: prompt, completionTokens: completion, totalTokens: prompt + completion },
    },
  }).toBinary();
}

function requestContextResult(id, debugModeConfig) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id,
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
                    terminalsFolder: "/ssh/terminals",
                  },
                  debugModeConfig,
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
  }).toBinary();
}

function readResult(id, execId, overrides = {}) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id,
        execId,
        message: {
          case: "readResult",
          value: {
            result: {
              case: "success",
              value: {
                path: overrides.path ?? "/tmp/client-tools.txt",
                output: overrides.output ?? { case: "content", value: "Client tool read content" },
                totalLines: 1,
                fileSize: 15,
                truncated: false,
                rangeApplied: false,
              },
            },
          },
        },
      }),
    },
  }).toBinary();
}

function writeResult(id, execId, path, fileSize) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id,
        execId,
        message: {
          case: "writeResult",
          value: { result: { case: "success", value: { path, linesCreated: 0, fileSize } } },
        },
      }),
    },
  }).toBinary();
}

function terminalReadResult(id, execId, content, offset, limit) {
  const lines = content.split("\n");
  const selected = offset < 0 ? lines.slice(offset) : lines.slice(offset - 1, offset - 1 + limit);
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id,
        execId,
        message: {
          case: "readResult",
          value: {
            result: {
              case: "success",
              value: {
                path: "/ssh/terminals/41.txt",
                output: { case: "content", value: selected.join("\n") },
                totalLines: lines.length,
                fileSize: content.length,
                truncated: false,
                rangeApplied: true,
              },
            },
          },
        },
      }),
    },
  }).toBinary();
}

function execControl(kind, id, extra = {}) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientControlMessage",
      value: new runtime.ExecClientControlMessage({
        message: { case: kind, value: { id, ...extra } },
      }),
    },
  }).toBinary();
}

function approvedSearch(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: { case: "webSearchRequestResponse", value: { result: { case: "approved", value: {} } } },
      }),
    },
  }).toBinary();
}

function askQuestionResult(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "askQuestionInteractionResponse",
          value: {
            result: {
              case: "success",
              value: {
                answers: [{ questionId: "q1", selectedOptionIds: ["yes"], freeformText: "" }],
              },
            },
          },
        },
      }),
    },
  }).toBinary();
}

function rejectedFetch(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "webFetchRequestResponse",
          value: { result: { case: "rejected", value: { reason: "user rejected" } } },
        },
      }),
    },
  }).toBinary();
}

function rejectedAskQuestion(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "askQuestionInteractionResponse",
          value: { result: { case: "rejected", value: { reason: "user rejected" } } },
        },
      }),
    },
  }).toBinary();
}

function approvedGenerateImage(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "generateImageRequestResponse",
          value: { result: { case: "approved", value: { description: "A detailed watercolor illustration of a curious cat" } } },
        },
      }),
    },
  }).toBinary();
}

function approvedFetch(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "webFetchRequestResponse",
          value: { result: { case: "approved", value: {} } },
        },
      }),
    },
  }).toBinary();
}

function approvedSwitchMode(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "interactionResponse",
      value: new runtime.InteractionResponse({
        id,
        result: {
          case: "switchModeRequestResponse",
          value: { result: { case: "approved", value: {} } },
        },
      }),
    },
  }).toBinary();
}

async function drive(script) {
  const { harness, cleanup, storageDir, dataDir } = await startEntrypoint({ steerClock: script.overdueSteer });
  try {
    harness.send("hello", {
      client_version: "3.27.22",
      target: require("../../generated/manifest.json").target,
      storage_dir: storageDir,
      data_dir: dataDir,
      model_catalog_version: "1",
      node_version: process.versions.node,
      runtime_sha256: require("../../generated/manifest.json").files.find((file) => file.path === "runtime.cjs").sha256,
      manifest_sha256: createHash("sha256")
        .update(fs.readFileSync(path.join(path.dirname(ENTRYPOINT), "../generated/manifest.json")))
        .digest("hex"),
    });
    await harness.next((value) => value.type === "hello_ready");

    let requestId = "request-tools";
    const sessionId = script.sessionId ?? "conversation-tools";
    let turnId = "turn-tools";
    let generateImageEnabled = script.generateImageEnabled === true;
    let correlation = 0;
    const startTurn = (data) => harness.send("run_request", {
      correlation_id: ++correlation,
      request_id: requestId,
      session_id: sessionId,
      turn_id: turnId,
      data_base64: Buffer.from(data).toString("base64"),
      model_selection: { kind: "local", id: "byok-model", parameters: {} },
      model_config_fingerprint: "a".repeat(64),
      conversation_identity: script.childIdentity ? {
        subagent_kind: "general_purpose",
        parent_conversation_id: "root-tools",
        parent_tool_call_id: script.parentToolCallId ?? "call-child",
        root_conversation_id: "root-tools",
      } : { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
      workspace_override: null,
      switch_revision: null,
      generate_image_enabled: generateImageEnabled,
    });

    startTurn(runRequestMessage(script.inlineAgentContext, script.clientRunId, sessionId, script.maxMode, script.userMessage));
    let invocation = 0;
    let checkpoint;
    const continuations = [...(script.continuations ?? [])];
    let terminal = null;
    let toolResult = null;
    let readExecs = 0;
    let subagentExecs = 0;
    let contextExecs = 0;
    let controlSent = false;
    let shellExec = null;
    let overdueRead = null;
    let steerDeadlineAdvanced = false;
    let queuedSteers = 0;
    let forceBackgroundShells = 0;
    const shellBackgroundEvents = [];
    const taskUpdates = [];
    const injectionUpdates = [];
    const subagentRequests = [];
    const subagentAwaits = [];
    const modelRequests = [];
    const readRequests = [];
    const writeRequests = [];
    const completionNotices = [];
    const clientBlobs = new Map([[ROOT_PROMPT_MESSAGE.toString("hex"), ROOT_PROMPT_MESSAGE]]);
    const runSessions = new Map();
    const sessionInvocations = new Map();
    const timeline = [];
    const deferred = [];
    for (;;) {
      const value = await harness.next(() => true);
      if (value.type === "turn_end") {
        timeline.push({ type: "turn_end" });
        terminal = value;
        if (terminal.outcome !== "completed" || continuations.length === 0) break;
        assert.ok(checkpoint, "a continuation needs the preceding durable checkpoint");
        const queued = continuations.shift();
        const next = typeof queued === "function" ? queued() : queued;
        requestId = next.id;
        turnId = `turn-${requestId}`;
        if (Object.hasOwn(next, "generateImageEnabled")) generateImageEnabled = next.generateImageEnabled;
        const request = runtime.AgentClientMessage.fromBinary(runRequestMessage(false, undefined, sessionId));
        request.message.value.conversationState = checkpoint;
        if (next.action.action.case === "backgroundTaskCompletionAction") {
          for (const completion of next.action.action.value.completions) {
            timeline.push({ type: "native_completion", taskId: completion.taskId });
          }
        }
        request.message.value.action = next.action;
        checkpoint = undefined;
        startTurn(request.toBinary());
        continue;
      }
      if (value.type === "agent_tool_request") {
        harness.seenTools.push(value.tool);
        toolResult = script.toolResult(value);
        harness.send("agent_tool_result", {
          response_to: value.correlation_id,
          tool: value.tool,
          data_base64: toolResult === null ? null : toolResult.toString("base64"),
          error: toolResult === null ? { code: "unsupported-tool", message: "no", retry: "never" } : null,
        });
        continue;
      }
      if (value.type === "server_message") {
        const message = runtime.AgentServerMessage.fromBinary(Buffer.from(value.data_base64, "base64"));
        if (message.message?.case === "conversationCheckpointUpdate") {
          checkpoint = message.message.value;
        }
        if (message.message?.case === "interactionUpdate") {
          const update = message.message.value.message;
          if (["contextInjectionState", "userMessageAppended"].includes(update?.case)) {
            injectionUpdates.push({ case: update.case, value: update.value.toJson() });
          }
          if (update?.case === "userMessageAppended" && update.value.userMessage?.isSimulatedMsg) {
            timeline.push({
              type: "background_completion",
              taskId: update.value.userMessage.simulatedMessageMetadata?.taskId,
            });
          }
          if (update?.case === "textDelta" && update.value.isServerNotice) {
            completionNotices.push(update.value.text);
            timeline.push({ type: "completion_notice", text: update.value.text });
          }
          if (script.overdueSteer && update?.case === "contextInjectionState" && update.value.state?.state?.case === "queued" &&
              ++queuedSteers === script.injectDuringRead.length) {
            deferred.push(new Promise(resolve => {
              harness.child.once("message", () => {
                steerDeadlineAdvanced = true;
                harness.send("client_message", {
                  request_id: requestId, session_id: sessionId, turn_id: turnId,
                  data_base64: Buffer.from(readResult(overdueRead.id, overdueRead.execId)).toString("base64"),
                });
                resolve();
              });
              harness.child.send("advance-steer-deadline");
            }));
          }
          if (script.resumeReadAfterSteer && overdueRead && update?.case === "contextInjectionState" &&
              update.value.state?.state?.case === "queued") {
            const exec = overdueRead;
            overdueRead = null;
            harness.send("client_message", {
              request_id: requestId, session_id: sessionId, turn_id: turnId,
              data_base64: Buffer.from(readResult(exec.id, exec.execId)).toString("base64"),
            });
          }
          if (script.steerDuringShell && update?.case === "contextInjectionState" && update.value.state?.state?.case === "queued") {
            const exec = shellExec;
            deferred.push(new Promise((resolve) => setTimeout(() => {
              const event = script.steerBackgroundsShell || script.cancelShellAfterBackground
                ? { case: "backgrounded", value: { shellId: 41, command: exec.message.value.command, workingDirectory: exec.message.value.workingDirectory, pid: script.backgroundPid ?? 771,
                  ...(script.steerBackgroundsShell ? { msToWait: 60_000, reason: 2 } : {}) } }
                : { case: "exit", value: { code: 0, cwd: "/tmp" } };
              if (event.case === "backgrounded") {
                shellBackgroundEvents.push(event.value.shellId);
                timeline.push({ type: "shell_backgrounded", shellId: event.value.shellId });
              }
              const reply = new runtime.AgentClientMessage({ message: {
                case: "execClientMessage", value: { id: exec.id, execId: exec.execId, message: {
                  case: "shellStream", value: { event },
                } },
              } });
              for (const bytes of [reply.toBinary(), execControl("streamClose", exec.id)]) {
                harness.send("client_message", { request_id: requestId, session_id: sessionId, turn_id: turnId, data_base64: Buffer.from(bytes).toString("base64") });
              }
              if (script.cancelShellAfterBackground) {
                const cancel = new runtime.AgentClientMessage({ message: {
                  case: "conversationAction",
                  value: { action: { case: "cancelSubagentAction", value: { subagentId: "call-child" } } },
                } });
                harness.send("client_message", { request_id: requestId, session_id: sessionId, turn_id: turnId, data_base64: Buffer.from(cancel.toBinary()).toString("base64") });
              }
              resolve();
            }, 100)));
          }
          const tool = message.message.value.message?.value?.toolCall?.tool;
          if (tool?.case === "taskToolCall") {
            taskUpdates.push({
              callId: message.message.value.message.value.callId,
              modelCallId: message.message.value.message.value.modelCallId,
              toolCallId: message.message.value.message.value.toolCall.toolCallId,
              ...tool.value.toJson(),
            });
          }
        }
        if (message.message?.case === "kvServerMessage") {
          const kv = message.message.value;
          let result;
          if (kv.message.case === "setBlobArgs") {
            clientBlobs.set(
              Buffer.from(kv.message.value.blobId).toString("hex"),
              Buffer.from(kv.message.value.blobData),
            );
            result = { case: "setBlobResult", value: { error: null } };
          } else {
            const blobData = clientBlobs.get(Buffer.from(kv.message.value.blobId).toString("hex"));
            assert.ok(blobData, "client KV getBlob must return the bytes from the matching setBlob");
            result = { case: "getBlobResult", value: { blobData, error: null } };
          }
          const reply = new runtime.AgentClientMessage({
            message: {
              case: "kvClientMessage",
              value: new runtime.KvClientMessage({ id: kv.id, message: result }),
            },
          });
          harness.send("client_message", {
            request_id: requestId,
            session_id: sessionId,
            turn_id: turnId,
            data_base64: Buffer.from(reply.toBinary()).toString("base64"),
          });
          continue;
        }
        if (message.message?.case === "execServerMessage") {
          const exec = message.message.value;
          let reply = null;
          if (exec.message.case === "requestContextArgs") {
            contextExecs += 1;
            reply = requestContextResult(exec.id, script.debugModeConfig);
          } else if (exec.message.case === "forceBackgroundShellArgs") {
            forceBackgroundShells++;
            reply = new runtime.AgentClientMessage({ message: { case: "execClientMessage", value: { id: exec.id, execId: exec.execId, message: { case: "forceBackgroundShellResult", value: { status: script.steerBackgroundsShell ? 1 : 2 } } } } }).toBinary();
          } else if (exec.message.case === "shellStreamArgs" && (script.steerDuringShell || script.foregroundShell)) {
            shellExec = exec;
            if (script.steerDuringShell) {
              const injection = script.steerDuringShell === true ? {
                injectionId: "shell-steer", expectedRunId: "request-tools",
                payload: { case: "userContext", value: { userMessage: { text: "WAIT_FOR_FOREGROUND_SHELL", messageId: "shell-steer" } } },
              } : script.steerDuringShell;
              const action = new runtime.AgentClientMessage({ message: { case: "conversationAction", value: { action: {
                case: "injectContextAction", value: injection,
              } } } });
              harness.send("client_message", { request_id: requestId, session_id: sessionId, turn_id: turnId, data_base64: Buffer.from(action.toBinary()).toString("base64") });
            }
            if (script.foregroundShell) {
              deferred.push(new Promise(resolve => setTimeout(() => {
                const reply = new runtime.AgentClientMessage({ message: {
                  case: "execClientMessage", value: { id: exec.id, execId: exec.execId, message: {
                    case: "shellStream", value: { event: { case: "exit", value: { code: 0, cwd: "/tmp" } } },
                  } },
                } });
                for (const bytes of [reply.toBinary(), execControl("streamClose", exec.id)]) {
                  harness.send("client_message", { request_id: requestId, session_id: sessionId, turn_id: turnId, data_base64: Buffer.from(bytes).toString("base64") });
                }
                resolve();
              }, 100)));
            }
          } else if (exec.message.case === "shellStreamArgs" && script.backgroundShell) {
            const backgrounded = new runtime.AgentClientMessage({ message: { case: "execClientMessage", value: { id: exec.id, execId: exec.execId, message: { case: "shellStream", value: { event: { case: "backgrounded", value: {
              shellId: 41, command: exec.message.value.command, workingDirectory: exec.message.value.workingDirectory, pid: 771,
            } } } } } } }).toBinary();
            harness.send("client_message", { request_id: requestId, session_id: sessionId, turn_id: turnId, data_base64: Buffer.from(backgrounded).toString("base64") });
            reply = execControl("streamClose", exec.id);
          } else if (exec.message.case === "shellArgs" && script.backgroundShell) {
            reply = new runtime.AgentClientMessage({ message: { case: "execClientMessage", value: { id: exec.id, execId: exec.execId, message: { case: "shellResult", value: {
              isBackground: true,
              terminalsFolder: "/ssh/terminals",
              pid: 771,
              result: { case: "success", value: {
                shellId: 41,
                outputLocation: { path: "/ssh/terminals/41.txt" },
                command: exec.message.value.command,
                workingDirectory: exec.message.value.workingDirectory,
                backgroundReason: "timeout",
              } },
            } } } } }).toBinary();
          } else if (exec.message.case === "subagentArgs") {
            subagentExecs += 1;
            subagentRequests.push(exec.message.value.clone());
            const finished = typeof script.subagentArgs === "function"
              ? await script.subagentArgs(exec.message.value)
              : { agentId: "child-native", finalMessage: "Native child completed" };
            reply = new runtime.AgentClientMessage({
              message: {
                case: "execClientMessage",
                value: new runtime.ExecClientMessage({
                  id: exec.id,
                  execId: exec.execId,
                  message: {
                    case: "subagentResult",
                    value: { result: { case: "success", value: finished } },
                  },
                }),
              },
            }).toBinary();
          } else if (exec.message.case === "subagentAwaitArgs") {
            subagentAwaits.push(exec.message.value.clone());
            const result = script.subagentAwait?.(exec.message.value, subagentAwaits.length) ?? {
              case: "complete",
              value: { agentId: exec.message.value.agentId, finalMessage: "done" },
            };
            reply = new runtime.AgentClientMessage({ message: { case: "execClientMessage", value: {
              id: exec.id, execId: exec.execId, message: { case: "subagentAwaitResult", value: { result } },
            } } }).toBinary();
          } else if (exec.message.case === "writeArgs") {
            const args = exec.message.value;
            writeRequests.push({ path: args.path, fileBytes: Buffer.from(args.fileBytes), toolCallId: args.toolCallId });
            reply = writeResult(exec.id, exec.execId, args.path, args.fileBytes.length);
          } else if (exec.message.case === "readArgs") {
            readExecs += 1;
            readRequests.push({
              path: exec.message.value.path,
              toolCallId: exec.message.value.toolCallId,
              machineId: exec.machineId,
              offset: exec.message.value.offset,
              limit: exec.message.value.limit,
            });
            const readCompletions = typeof script.backgroundCompletionsDuringRead === "function"
              ? script.backgroundCompletionsDuringRead(exec.message.value, readRequests.length)
              : script.backgroundCompletionsDuringRead ?? [];
            for (const completion of readCompletions) {
              harness.send("client_message", {
                request_id: requestId,
                session_id: sessionId,
                turn_id: turnId,
                data_base64: Buffer.from(backgroundCompletionMessage([completion])).toString("base64"),
              });
            }
            const readInjections = typeof script.injectDuringRead === "function"
              ? script.injectDuringRead(exec.message.value, readRequests.length)
              : script.injectDuringRead ?? [];
            for (const injection of readInjections) {
              const action = new runtime.AgentClientMessage({
                message: {
                  case: "conversationAction",
                  value: { action: { case: "injectContextAction", value: injection } },
                },
              });
              harness.send("client_message", {
                request_id: requestId,
                session_id: sessionId,
                turn_id: turnId,
                data_base64: Buffer.from(action.toBinary()).toString("base64"),
              });
            }
            if (script.readDelayMs && exec.message.value.path === "/tmp/client-tools.txt") {
              await new Promise(resolve => setTimeout(resolve, script.readDelayMs));
            }
            if (exec.message.value.path === "/ssh/terminals/41.txt" && script.terminalText) {
              const terminalRead = readRequests.filter(request => request.path === exec.message.value.path).length;
              const content = typeof script.terminalText === "function"
                ? script.terminalText(exec.message.value, terminalRead)
                : Array.isArray(script.terminalText)
                  ? script.terminalText[Math.min(terminalRead - 1, script.terminalText.length - 1)]
                  : script.terminalText;
              reply = terminalReadResult(exec.id, exec.execId, content, exec.message.value.offset, exec.message.value.limit);
            } else if (script.control && !controlSent) {
              controlSent = true;
              reply = execControl(
                script.control,
                exec.id,
                script.control === "throw" ? { error: "client aborted the read" } : {},
              );
              if (script.control === "heartbeat") {
                harness.send("client_message", {
                  request_id: requestId,
                  session_id: sessionId,
                  turn_id: turnId,
                  data_base64: Buffer.from(reply).toString("base64"),
                });
                reply = readResult(exec.id, exec.execId);
              }
            } else if (script.overdueSteer || script.resumeReadAfterSteer) {
              overdueRead = exec;
            } else {
              reply = readResult(exec.id, exec.execId, script.readResult?.(exec.message.value));
            }
          }
          if (reply) {
            harness.send("client_message", {
              request_id: requestId,
              session_id: sessionId,
              turn_id: turnId,
              data_base64: Buffer.from(reply).toString("base64"),
            });
          }
          continue;
        }
        if (message.message?.case === "interactionQuery") {
          const query = message.message.value;
          let reply = null;
          if (query.query.case === "webSearchRequestQuery") reply = approvedSearch(query.id);
          else if (query.query.case === "webFetchRequestQuery") {
            reply = script.rejectFetch ? rejectedFetch(query.id) : approvedFetch(query.id);
          } else if (query.query.case === "generateImageRequestQuery") reply = approvedGenerateImage(query.id);
          else if (query.query.case === "askQuestionInteractionQuery") {
            reply = script.rejectAsk ? rejectedAskQuestion(query.id) : askQuestionResult(query.id);
          }
          else if (query.query.case === "switchModeRequestQuery") {
            reply = approvedSwitchMode(query.id);
          }
          if (reply) {
            harness.send("client_message", {
              request_id: requestId,
              session_id: sessionId,
              turn_id: turnId,
              data_base64: Buffer.from(reply).toString("base64"),
            });
          }
          continue;
        }
        continue;
      }
      if (value.type === "inference_run_request") {
        const runRequest = runtime.RunInferenceRunRequest.fromBinary(Buffer.from(value.data_base64, "base64"));
        runSessions.set(value.inference_run_id, runRequest.conversationId);
        harness.send("inference_run_ready", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          data_base64: Buffer.from(
            readyBytes(script.name === "SwitchMode", script.nativeSubagents, script.maxMode === true),
          ).toString("base64"),
        });
        continue;
      }
      if (value.type === "inference_invoke") {
        invocation += 1;
        const invoke = runtime.RunInferenceInvokeModel.fromBinary(
          Buffer.from(value.data_base64, "base64"),
        );
        assert.equal(invoke.invocationId, value.wire_invocation_id);
        const request = invoke.request;
        const requestJson = request.toJson();
        modelRequests.push(requestJson);
        const sessionId = runSessions.get(value.inference_run_id);
        const sessionInvocation = (sessionInvocations.get(sessionId) || 0) + 1;
        sessionInvocations.set(sessionId, sessionInvocation);
        const sessionResponses = script.responsesBySession?.[sessionId] ?? script.responsesBySession?.["*"];
        const scripted = sessionResponses
          ? sessionResponses[sessionInvocation - 1]
          : script.responses?.[invocation - 1];
        if (scripted) {
          scripted.onRequest?.(requestJson, { invocation });
          timeline.push({ type: "inference", sessionId, invocation, response: scripted.name || scripted.text });
          const respond = () => {
            scripted.assert?.(requestJson, { checkpoint, injectionUpdates });
            if (scripted.name) {
              harness.send("inference_stream", {
                response_to: value.correlation_id,
                inference_run_id: value.inference_run_id,
                wire_invocation_id: value.wire_invocation_id,
                data_base64: Buffer.from(toolCallBytes(scripted.name, scripted.args, scripted.toolCallId)).toString("base64"),
              });
              harness.send("inference_stream", {
                response_to: value.correlation_id,
                inference_run_id: value.inference_run_id,
                wire_invocation_id: value.wire_invocation_id,
                data_base64: Buffer.from(emptyEnd()).toString("base64"),
                end: true,
              });
            } else {
              harness.send("inference_stream", {
                response_to: value.correlation_id,
                inference_run_id: value.inference_run_id,
                wire_invocation_id: value.wire_invocation_id,
                data_base64: Buffer.from(textBytes(scripted.text, false)).toString("base64"),
              });
              harness.send("inference_stream", {
                response_to: value.correlation_id,
                inference_run_id: value.inference_run_id,
                wire_invocation_id: value.wire_invocation_id,
                data_base64: Buffer.from(textBytes("", true)).toString("base64"),
              });
              harness.send("inference_stream", {
                response_to: value.correlation_id,
                inference_run_id: value.inference_run_id,
                wire_invocation_id: value.wire_invocation_id,
                data_base64: Buffer.from(usageBytes(11, 7)).toString("base64"),
                end: true,
              });
            }
            scripted.after?.((completions) => {
              harness.send("client_message", {
                request_id: requestId,
                session_id: sessionId,
                turn_id: turnId,
                data_base64: Buffer.from(backgroundCompletionMessage(completions)).toString("base64"),
              });
            });
          };
          if (scripted.when) {
            deferred.push((async () => {
              await scripted.when();
              respond();
            })());
          } else {
            respond();
          }
          continue;
        }
        if (invocation === 1) {
          harness.send("inference_stream", {
            response_to: value.correlation_id,
            inference_run_id: value.inference_run_id,
            wire_invocation_id: value.wire_invocation_id,
            data_base64: Buffer.from(toolCallBytes(script.name, script.args, "call-1", script.callSignature)).toString("base64"),
          });
          harness.send("inference_stream", {
            response_to: value.correlation_id,
            inference_run_id: value.inference_run_id,
            wire_invocation_id: value.wire_invocation_id,
            data_base64: Buffer.from(emptyEnd()).toString("base64"),
            end: true,
          });
          continue;
        }
        script.assertSecondRequest?.(request.toJson());
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(textBytes("tool result accepted", false)).toString("base64"),
        });
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(textBytes("", true)).toString("base64"),
        });
        harness.send("inference_stream", {
          response_to: value.correlation_id,
          inference_run_id: value.inference_run_id,
          wire_invocation_id: value.wire_invocation_id,
          data_base64: Buffer.from(usageBytes(11, 7)).toString("base64"),
          end: true,
        });
      }
    }
    await Promise.all(deferred);
    return { terminal, invocation, seenTools: harness.seenTools, readExecs, readRequests, writeRequests, subagentExecs, subagentAwaits, contextExecs, taskUpdates, injectionUpdates, forceBackgroundShells, shellBackgroundEvents, subagentRequests, modelRequests, completionNotices, checkpoint, timeline, steerDeadlineAdvanced, stderr: harness.stderr };
  } finally {
    await cleanup();
  }
}

test("real entrypoint runs WebSearch through the agent tool frame and the next model turn", async () => {
  const output = await drive({
    name: "WebSearch",
    args: { search_term: "cursor local loop" },
    callSignature: "signed-web-search-test",
    toolResult: (frame) => {
      const wire = Buffer.from(frame.data_base64, "base64");
      assert.ok(wire.includes(field(5, Buffer.from("signed-web-search-test"))), "the official ledger must forward the inference call signature in WebSearch field 5");
      return searchBytes([
      { url: "https://example.com/local-loop", title: "Local loop docs", text: "Deterministic result" },
      ]);
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the second model turn carries the tool history");
      assert.ok(
        request.messages.some((message) => message.role === "INFERENCE_MESSAGE_ROLE_TOOL"),
        "the second model turn carries a tool result message",
      );
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, ["web_search"]);
});

test("GenerateImage uses the real RPC contract and returns the saved image to the model", async () => {
  const referenceBytes = Buffer.from("head");
  const generatedBytes = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    "base64",
  );
  const output = await drive({
    name: "GenerateImage",
    generateImageEnabled: true,
    maxMode: true,
    userMessage: "Generate an image of a cat",
    args: {
      description: "A detailed watercolor illustration of a curious cat",
      filename: "cat.png",
      reference_image_paths: ["/tmp/reference.png"],
      aspect_ratio: "16:9",
    },
    readResult(args) {
      assert.equal(args.path, "/tmp/reference.png");
      return { path: args.path, output: { case: "data", value: referenceBytes } };
    },
    toolResult(frame) {
      assert.equal(frame.tool, "generate_image");
      const wire = Buffer.from(frame.data_base64, "base64");
      const expected = Buffer.concat([
        stringField(1, "A detailed watercolor illustration of a curious cat"),
        field(2, Buffer.concat([
          stringField(1, referenceBytes.toString("base64")),
          stringField(2, "image/png"),
        ])),
        stringField(3, "byok-model"),
        varintField(4, 1),
        stringField(5, "16:9"),
      ]);
      assert.deepEqual(wire, expected, "RunGenerateImageRequest must contain only the official RPC fields");
      return imageSuccessBytes(generatedBytes.toString("base64"), "image/png");
    },
    assertSecondRequest(request) {
      assert.ok(request.tools.some(tool => tool.name === "GenerateImage"));
      const result = request.messages.find(message => message.role === "INFERENCE_MESSAGE_ROLE_TOOL");
      assert.ok(result, "the generated image must produce a tool result");
      assert.ok(JSON.stringify(result).includes("/tmp/assets/cat.png"), "the model must receive the saved image path");
    },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, ["generate_image"], JSON.stringify(output.modelRequests.at(-1)?.messages.at(-1)));
  assert.deepEqual(output.readRequests.map(request => request.path), ["/tmp/reference.png"]);
  assert.equal(output.writeRequests.length, 1);
  assert.equal(output.writeRequests[0].path, "/tmp/assets/cat.png");
  assert.deepEqual(output.writeRequests[0].fileBytes, generatedBytes);
});

test("GenerateImage RPC errors reach the next model request", async () => {
  const output = await drive({
    name: "GenerateImage",
    generateImageEnabled: true,
    userMessage: "Generate an image of a cat",
    args: { description: "A detailed watercolor illustration of a curious cat", filename: "cat.png" },
    toolResult: () => imageErrorBytes({
      error: "image provider busy",
      providerStatusCode: 429,
      contentSafetyBlocked: false,
    }),
    assertSecondRequest(request) {
      assert.ok(request.messages.some(message => message.role === "INFERENCE_MESSAGE_ROLE_TOOL"));
      assert.ok(JSON.stringify(request.messages).includes("image provider busy"), JSON.stringify(request.messages));
    },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, ["generate_image"]);
  assert.equal(output.writeRequests.length, 0);
});

test("GenerateImage availability changes on a continuation without replacing the session", async () => {
  const output = await drive({
    name: "GenerateImage",
    responses: [
      {
        text: "image tools disabled",
        assert(request) {
          assert.equal(request.tools.some(tool => tool.name === "GenerateImage"), false);
        },
      },
      {
        name: "GenerateImage",
        args: { description: "A detailed watercolor illustration of a curious cat", filename: "cat.png" },
        toolCallId: "image-toggle",
        assert(request) {
          assert.ok(request.tools.some(tool => tool.name === "GenerateImage"));
        },
      },
      { text: "image tool enabled" },
    ],
    continuations: [{
      id: "request-image-enabled",
      generateImageEnabled: true,
      action: new runtime.ConversationAction({
        action: {
          case: "userMessageAction",
          value: {
            userMessage: {
              text: "Generate an image of a cat now that image generation is enabled",
              messageId: "user-image-enabled",
              mode: runtime.AgentMode.AGENT,
            },
            requestContext: {
              env: {
                osVersion: "test",
                workspacePaths: [],
                shell: "/bin/sh",
                timeZone: "UTC",
                projectFolder: "/tmp",
              },
            },
          },
        },
      }),
    }],
    toolResult: () => imageErrorBytes({ error: "offline fixture" }),
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.invocation, 3);
  assert.deepEqual(output.seenTools, ["generate_image"]);
  assert.match(output.stderr, /session\.continue/);
});

test("GenerateImage is not advertised and fails locally without an agent tool frame", async () => {
  const output = await drive({
    name: "GenerateImage",
    assertSecondRequest(request) {
      const names = request.tools.map(tool => tool.name);
      assert.ok(names.includes("WebSearch"));
      assert.ok(names.includes("ReadFile"));
      assert.equal(names.includes("GenerateImage"), false);
    },
    args: { description: "A detailed watercolor illustration of a curious cat" },
    toolResult: () => {
      throw new Error("GenerateImage must not reach the transport");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, []);
});

test("AskQuestion accept flows through the real interaction listener", async () => {
  const output = await drive({
    name: "AskQuestion",
    args: {
      title: "Need input",
      questions: [{
        id: "q1",
        prompt: "Continue?",
        options: [{ id: "yes", label: "Yes" }, { id: "no", label: "No" }],
      }],
    },
    toolResult: () => {
      throw new Error("AskQuestion is client-side and must not reach the agent tool transport");
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the second model turn carries the answer");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
});

test("client Read exec returns to the model in the same turn", async () => {
  const output = await drive({
    name: "ReadFile",
    args: { path: "/tmp/client-tools.txt" },
    toolResult: () => {
      throw new Error("Read is client-side and must not reach the agent tool transport");
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the second model turn carries the read result");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.equal(output.readExecs, 1);
});

test("native steer targets the actual hosted generation and rejects an old generation", async () => {
  const injection = (id, expectedRunId, text) => ({
    injectionId: id,
    expectedRunId,
    payload: { case: "userContext", value: { userMessage: { messageId: id, text } } },
  });
  const output = await drive({
    name: "ReadFile",
    args: { path: "/tmp/client-tools.txt" },
    inlineAgentContext: true,
    clientRunId: "renderer-generation",
    injectDuringRead: [
      injection("old-steer", "old-request", "REJECT_STALE_STEER"),
      injection("transport-steer", "request-tools", "REJECT_TRANSPORT_ID"),
      injection("current-steer", "renderer-generation", "KEEP_CURRENT_RUN_STEER"),
    ],
    assertSecondRequest(request) {
      const messages = JSON.stringify(request.messages);
      assert.match(messages, /KEEP_CURRENT_RUN_STEER/);
      assert.doesNotMatch(messages, /REJECT_STALE_STEER|REJECT_TRANSPORT_ID/);
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  const states = output.injectionUpdates.filter((update) => update.case === "contextInjectionState");
  assert.ok(states.some(({ value }) => value.injectionId === "current-steer" && value.state?.queued));
  assert.ok(states.some(({ value }) => value.injectionId === "old-steer" && value.state?.rejected?.reason === "run_mismatch"));
  assert.equal(output.injectionUpdates.filter((update) => update.case === "userMessageAppended" && update.value.userMessage?.messageId === "current-steer").length, 1);
  assert.equal(output.readExecs, 1);
});

test("an overdue parent steer stays in the child run until its safe boundary", { timeout: 60_000 }, async () => {
  let output;
  const parent = await drive({
    sessionId: "root-tools",
    nativeSubagents: true,
    responses: [
      { name: "Subagent", args: { description: "Steered child", prompt: "Read then finish.", subagent_type: "generalPurpose", run_in_background: true } },
      { text: "Parent continued" },
      { text: "Parent received child success" },
    ],
    async subagentArgs(args) {
      output = await drive({
        name: "ReadFile", args: { path: "/tmp/client-tools.txt" },
        parentToolCallId: args.toolCallId,
        inlineAgentContext: true, childIdentity: true, overdueSteer: true,
        injectDuringRead: [{
          injectionId: "parent-steer", expectedRunId: "request-tools",
          payload: { case: "userContext", value: { userMessage: {
            messageId: "parent-steer", sentByAgentId: "root-tools",
            text: "Stop adding parallel work; do not interrupt running work.",
          } } },
        }],
      });
      return { agentId: "conversation-tools", backgroundReason: BACKGROUND_AGENT_REQUEST };
    },
    // Cursor is the external notification producer. Derive its input from the
    // real child terminal, then exercise the real parent completion handler.
    continuations: [() => completionRun("child-finished", {
      taskId: "conversation-tools", toolCallId: "call-1", kind: 2, reason: 1,
      status: output.terminal.outcome === "completed" ? 1 : 3,
      title: "Steered child finished", detail: "Child execution settled",
    })],
  });
  assert.equal(output.steerDeadlineAdvanced, true);
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const states = output.injectionUpdates.filter(update => update.case === "contextInjectionState");
  assert.equal(states.some(update => update.value.state?.queuedForNextTurn), false,
    "an active parent's steer must not trigger the client's cancel-and-follow-up path");
  assert.ok(states.some(update => update.value.state?.delivered));
  assert.equal(output.injectionUpdates.filter(update => update.case === "userMessageAppended" &&
    update.value.userMessage?.messageId === "parent-steer").length, 1);
  assert.ok(output.modelRequests.some(request => JSON.stringify(request.messages).includes("Stop adding parallel work")));
  assert.equal(parent.terminal.outcome, "completed", parent.stderr);
  assert.equal(parent.checkpoint.subagentRunsByParentToolCallId["call-1"].status, runtime.SubagentRunStatus.SUCCESS);
  const notifications = parent.injectionUpdates.filter(update => update.case === "userMessageAppended" &&
    update.value.userMessage?.simulatedMessageMetadata?.taskId === "conversation-tools");
  assert.equal(notifications.length, 1);
  assert.match(notifications[0].value.userMessage.text, /status: success/);
  assert.doesNotMatch(notifications[0].value.userMessage.text, /status: aborted/);
});

test("an overdue user message does not carry a queued parent steer into a new turn", { timeout: 15_000 }, async () => {
  const output = await drive({
    name: "ReadFile", args: { path: "/tmp/client-tools.txt" },
    inlineAgentContext: true, childIdentity: true, overdueSteer: true,
    injectDuringRead: [
      { injectionId: "parent-steer", expectedRunId: "request-tools", payload: {
        case: "userContext", value: { userMessage: { messageId: "parent-steer", sentByAgentId: "root-tools", text: "Finish existing work." } },
      } },
      { injectionId: "user-message", expectedRunId: "request-tools", payload: {
        case: "userContext", value: { userMessage: { messageId: "user-message", text: "A separate user follow-up." } },
      } },
    ],
  });
  assert.equal(output.steerDeadlineAdvanced, true);
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const states = id => output.injectionUpdates.filter(update => update.case === "contextInjectionState" && update.value.injectionId === id)
    .map(update => Object.keys(update.value.state)[0]);
  assert.deepEqual(states("parent-steer"), ["queued", "delivered"]);
  assert.deepEqual(states("user-message"), ["queued", "queuedForNextTurn"]);
});

test("subagent Stop terminates a foreground Shell that steering moved to the background", { timeout: 60_000 }, async () => {
  const shell = spawn("sleep", ["30"], { stdio: "ignore" });
  try {
    const output = await drive({
      name: "Shell",
      args: { command: "sleep 30", block_until_ms: 60_000 },
      inlineAgentContext: true,
      childIdentity: true,
      steerDuringShell: true,
      cancelShellAfterBackground: true,
      backgroundPid: shell.pid,
    });
    assert.equal(output.terminal.outcome, "cancelled");
    assert.equal(output.forceBackgroundShells, 1, "steer keeps the native foreground-to-background handoff");
    for (let attempt = 0; attempt < 50; attempt += 1) {
      let running = true;
      try { process.kill(shell.pid, 0); } catch (error) { if (error.code === "ESRCH") running = false; else throw error; }
      if (!running) break;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    assert.throws(() => process.kill(shell.pid, 0), (error) => error.code === "ESRCH");
    assert.equal(output.injectionUpdates.filter((update) => update.case === "userMessageAppended" && update.value.userMessage?.messageId === "shell-steer").length, 1);
    const parent = await drive({
      sessionId: "root-tools",
      responses: [{ text: "Parent waiting" }, { text: "Parent received Stop" }],
      continuations: [completionRun("child-stopped", {
        taskId: "conversation-tools", toolCallId: "call-child", kind: 2, reason: 1,
        status: output.terminal.outcome === "cancelled" ? 3 : 1, title: "Child stopped",
      })],
    });
    assert.equal(parent.terminal.outcome, "completed", parent.stderr);
    assert.equal(parent.checkpoint.subagentRunsByParentToolCallId["call-child"].status, runtime.SubagentRunStatus.ABORTED);
    const notifications = parent.injectionUpdates.filter(update => update.case === "userMessageAppended" &&
      update.value.userMessage?.simulatedMessageMetadata?.taskId === "conversation-tools");
    assert.equal(notifications.length, 1);
    assert.match(notifications[0].value.userMessage.text, /status: aborted/);
  } finally {
    try { shell.kill("SIGKILL"); } catch {}
  }
});
test("WebFetch error result returns to the model without a fabricated page", async () => {
  const output = await drive({
    name: "WebFetch",
    args: { url: "https://client-tools.invalid/private" },
    toolResult: () => fetchErrorBytes("Cannot fetch from localhost", false),
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the second model turn carries the fetch error");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, ["web_fetch"]);
});

test("a rejected WebFetch approval never reaches the agent tool transport", async () => {
  const output = await drive({
    name: "WebFetch",
    args: { url: "https://example.com/private" },
    rejectFetch: true,
    toolResult: () => {
      throw new Error("a rejected WebFetch must not reach the transport");
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the rejection returns to the model");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.deepEqual(output.seenTools, []);
});

test("a rejected AskQuestion returns to the model", async () => {
  const output = await drive({
    name: "AskQuestion",
    args: {
      title: "Need input",
      questions: [{
        id: "q1",
        prompt: "Continue?",
        options: [{ id: "yes", label: "Yes" }, { id: "no", label: "No" }],
      }],
    },
    rejectAsk: true,
    toolResult: () => {
      throw new Error("AskQuestion is client-side");
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0, "the rejection returns to the model");
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
});

test("read exec heartbeat is a non-terminal client control and the read still completes", async () => {
  const output = await drive({
    name: "ReadFile",
    args: { path: "/tmp/client-tools.txt" },
    control: "heartbeat",
    toolResult: () => {
      throw new Error("Read is client-side");
    },
    assertSecondRequest(request) {
      assert.ok(request.messages.length > 0);
    },
  });
  assert.equal(output.terminal.outcome, "completed");
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.equal(output.readExecs, 1);
});

test("read exec streamClose and throw are terminal client controls", async () => {
  for (const control of ["streamClose", "throw"]) {
    const output = await drive({
      name: "ReadFile",
      args: { path: "/tmp/client-tools.txt" },
      control,
      toolResult: () => {
        throw new Error("Read is client-side");
      },
      assertSecondRequest(request) {
        assert.ok(request.messages.length > 0);
      },
    });
    assert.equal(output.terminal.outcome, "completed", control);
    assert.equal(output.terminal.error, null, control);
    assert.equal(output.invocation, 2, control);
    assert.equal(output.readExecs, 1, control);
  }
});

test("SwitchMode to Debug refreshes the client debug config before the next model turn", async () => {
  const output = await drive({
    name: "SwitchMode",
    args: { target_mode_id: "debug", explanation: "inspect the failure", tool_call_id: "call-1" },
    inlineAgentContext: true,
    debugModeConfig: {
      logPath: "/tmp/byok-debug.log",
      serverEndpoint: "http://127.0.0.1:7729",
      sessionId: "test-debug",
    },
    toolResult: () => {
      throw new Error("SwitchMode is client-side and must not reach the agent tool transport");
    },
    assertSecondRequest(request) {
      const serialized = JSON.stringify(request);
      assert.ok(
        serialized.includes("You are now in **DEBUG MODE**"),
        JSON.stringify(request.messages.slice(-4)),
      );
      assert.ok(serialized.includes("http://127.0.0.1:7729"));
      assert.ok(serialized.includes("test-debug"));
    },
  });
  assert.equal(output.terminal.outcome, "completed", JSON.stringify(output.terminal));
  assert.equal(output.terminal.error, null);
  assert.equal(output.invocation, 2);
  assert.equal(output.contextExecs, 1);
});

test("native Task keeps its toolCallId and returns subagentArgs to Cursor", { timeout: 60_000 }, async () => {
  const output = await drive({
    nativeSubagents: true,
    responses: [
      {
        name: "Subagent",
        args: {
          description: "Read through a native child",
          prompt: "Read /tmp/client-tools.txt and return its content.",
          subagent_type: "generalPurpose",
        },
      },
      {
        text: "Parent received the native child result",
        assert(request) {
          const messages = JSON.stringify(request.messages);
          assert.ok(messages.includes("child-native"), messages.slice(-4000));
          assert.ok(messages.includes("Native child completed"), messages.slice(-4000));
        },
      },
    ],
    toolResult: () => {
      throw new Error("native Task must use the Cursor subagent executor, not service tools");
    },
  });
  assert.equal(output.terminal.outcome, "completed", JSON.stringify({ terminal: output.terminal, taskUpdates: output.taskUpdates, stderr: output.stderr }));
  assert.equal(output.invocation, 2);
  assert.equal(output.subagentExecs, 1);
  assert.equal(output.readExecs, 0, "the child is a separate Cursor-created Run");
  assert.deepEqual(output.seenTools, []);
  assert.equal(output.subagentRequests.length, 1);
  assert.equal(output.subagentRequests[0].toolCallId, "call-1");
  assert.equal(output.subagentRequests[0].parentConversationId, "conversation-tools");
  assert.ok(output.taskUpdates.some(call => call.args?.description === "Read through a native child"));
  assert.ok(output.taskUpdates.some((call) => call.callId === "call-1"), JSON.stringify(output.taskUpdates));
  assert.ok(output.taskUpdates.every((call) => call.toolCallId === "call-1"), JSON.stringify(output.taskUpdates));
  const completed = output.taskUpdates.find((call) => call.result?.success?.agentId);
  assert.equal(completed?.result?.success?.agentId, "child-native", JSON.stringify(output.taskUpdates));
});

// SubagentBackgroundReason.SUBAGENT_BACKGROUND_REASON_AGENT_REQUEST
const BACKGROUND_AGENT_REQUEST = 1;

test("a backgrounded Task records its own run state in the checkpoint", { timeout: 60_000 }, async () => {
  const output = await drive({
    nativeSubagents: true,
    responses: [
      { name: "Subagent", args: { description: "Background child", prompt: "Work.", subagent_type: "generalPurpose" } },
      { text: "Parent continued" },
    ],
    subagentArgs: () => ({ agentId: "child-native", backgroundReason: BACKGROUND_AGENT_REQUEST }),
    toolResult: () => { throw new Error("native Task must use the Cursor subagent executor"); },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const runs = output.checkpoint.subagentRunsByParentToolCallId;
  assert.equal(runs["call-1"].status, runtime.SubagentRunStatus.BACKGROUNDED, JSON.stringify(runs));
  assert.equal(runs["call-1"].subagentId, "child-native");
});

test("a foreground Task records a terminal run state in the checkpoint", { timeout: 60_000 }, async () => {
  const output = await drive({
    nativeSubagents: true,
    responses: [
      { name: "Subagent", args: { description: "Foreground child", prompt: "Work.", subagent_type: "generalPurpose" } },
      { text: "Parent continued" },
    ],
    subagentArgs: () => ({ agentId: "child-native", finalMessage: "Native child completed" }),
    toolResult: () => { throw new Error("native Task must use the Cursor subagent executor"); },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const runs = output.checkpoint.subagentRunsByParentToolCallId;
  assert.equal(runs["call-1"].status, runtime.SubagentRunStatus.SUCCESS, JSON.stringify(runs));
});

test("Await polls a background child with a bounded wait and exposes its output path", { timeout: 60_000 }, async () => {
  const output = await drive({
    nativeSubagents: true,
    responses: [
      { name: "Subagent", args: { description: "Child", prompt: "Work.", subagent_type: "generalPurpose" } },
      { name: "Await", args: { task_id: "child-native", block_until_ms: 60_000 } },
      { name: "Await", args: { task_id: "child-native", block_until_ms: 60_000 } },
      { text: "Child summarized" },
    ],
    subagentArgs: () => ({ agentId: "child-native", backgroundReason: BACKGROUND_AGENT_REQUEST, transcriptPath: "/tmp/child-transcript.txt" }),
    subagentAwait: (args, count) => count === 1
      ? { case: "still_running", value: { agentId: args.agentId, transcriptPath: "/tmp/child-transcript.txt" } }
      : { case: "complete", value: { agentId: args.agentId, transcriptPath: "/tmp/child-transcript.txt", toolCallCount: 3, finalMessage: "Child done" } },
    toolResult: () => { throw new Error("native Task must use the Cursor subagent executor"); },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.subagentAwaits.length, 2);
  assert.ok(output.subagentAwaits.every(args => args.timeoutMs === 60_000));
  assert.match(JSON.stringify(output.modelRequests[2].messages), /child-transcript\.txt/);
  assert.match(JSON.stringify(output.modelRequests[3].messages), /child-transcript\.txt/);
});

const shellFinish = { taskId: "41", toolCallId: "shell-call", kind: 1, status: 2, reason: 1, title: "sleep", detail: "exit_code=7" };
const childFinish = { taskId: "child", toolCallId: "child-call", kind: 2, status: 1, reason: 1, title: "Child result" };

function completionRun(id, ...items) {
  return { id, action: runtime.AgentClientMessage.fromBinary(backgroundCompletionMessage(items)).message.value };
}

test("an idle wakeup preserves the prefix and a mixed replay only delivers the fresh child", async () => {
  const output = await drive({
    continuations: [
      completionRun("shell", shellFinish),
      completionRun("mixed", shellFinish, childFinish),
      completionRun("retry", childFinish),
    ],
    responses: [{ text: "Initial response" }, { text: "Shell handled" }, { text: "Child handled" }],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.invocation, 3);
  const [initial, shell, child] = output.modelRequests;
  assert.deepEqual(shell.messages.slice(0, initial.messages.length), initial.messages);
  assert.deepEqual(child.messages.slice(0, shell.messages.length), shell.messages);
  assert.ok(shell.messages.some(message => message.text?.includes("exit_code=7")));
  assert.ok(child.messages.some(message => message.text?.includes("Child result")));
  const messages = output.injectionUpdates.filter(update => update.case === "userMessageAppended")
    .map(update => update.value.userMessage).filter(message => message.isSimulatedMsg);
  assert.deepEqual(messages.map(message => message.simulatedMessageMetadata.taskId), ["41", "child"]);
});

test("a Shell action arriving during a Read waits for the active response to finish", async () => {
  const output = await drive({
    backgroundCompletionsDuringRead: [shellFinish],
    responses: [
      { name: "ReadFile", args: { path: "/tmp/client-tools.txt" } },
      { text: "Final response", assert(request) {
        assert.ok(!request.messages.some(message => message.text?.includes("exit_code=7")));
      } },
      { text: "Wakeup handled", assert(request) {
        assert.ok(request.messages.some(message => message.text?.includes("exit_code=7")));
      } },
    ],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });
  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.invocation, 3);
  assert.deepEqual(output.readRequests.map(request => request.path), ["/tmp/client-tools.txt"]);
});

test("a watch match reaches the active Run before native dispatch", { timeout: 60_000 }, async () => {
  const terminal = `---\npid: 771\ncwd: "/tmp"\ncommand: "sleep"\nstatus: running\nstarted_at: 2026-01-01T00:00:00.000Z\nrunning_for_ms: 12\n---\nREADY\n`;
  const output = await drive({
    backgroundShell: true,
    terminalText: terminal,
    responses: [
      { name: "Shell", args: { command: "sleep", working_directory: "/tmp", notify_on_output: { pattern: "READY", reason: "ready" } }, toolCallId: "shell-call" },
      { text: "Final response", assert(request) {
        const serialized = JSON.stringify(request.messages);
        assert.match(serialized, /task_id: 41:task_progress:1/);
        assert.match(serialized, /This is occurrence number 1/);
      } },
    ],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });

  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.invocation, 2);
  const messages = output.injectionUpdates.filter(update => update.case === "userMessageAppended")
    .map(update => update.value.userMessage)
    .filter(message => message.isSimulatedMsg && message.simulatedMessageMetadata?.taskId === "41:task_progress:1");
  assert.equal(messages.length, 1);
  const receipt = JSON.stringify(["shell-progress", "41", "shell-call", 1]);
  assert.equal(messages[0].messageId, receipt);
  assert.ok(output.checkpoint.recentUserMessageIds.includes(receipt));
});

function a2Injection() {
  return {
    injectionId: "user-a2", expectedRunId: "renderer-generation",
    payload: { case: "userContext", value: {
      userMessage: { messageId: "user-a2", text: "A2", mode: runtime.AgentMode.AGENT },
      requestContext: { env: {
        osVersion: "test", workspacePaths: [], shell: "/bin/sh", timeZone: "UTC", projectFolder: "/tmp",
        terminalsFolder: "/ssh/terminals",
      } },
    } },
  };
}

function steerA2DuringRead(args) {
  return args.path === "/tmp/client-tools.txt" ? [a2Injection()] : [];
}

const runningSteeredTerminal = `---\npid: 771\ncwd: "/tmp"\ncommand: "sleep"\nstatus: running\nstarted_at: 2026-01-01T00:00:00.000Z\nrunning_for_ms: 12\n---\n`;
const finishedSteeredTerminal = runningSteeredTerminal.replace("status: running", "status: failed") +
  `---\nexit_code: 7\nelapsed_ms: 12\nended_at: 2026-01-01T00:00:01.000Z\n---\n`;

test("steer backgrounds a foreground shell and preserves four-request completion delivery", { timeout: 60_000 }, async (t) => {
  const rounds = [];
  let terminal = runningSteeredTerminal;
  const observe = (request, invocation) => {
    const serialized = JSON.stringify(request.messages);
    const round = {
      request: invocation,
      a1: serialized.includes("A1"),
      a2: serialized.includes("A2"),
      completions: serialized.match(/task_id: 41/g)?.length ?? 0,
    };
    rounds.push(round);
    return round;
  };
  const shellResponse = {
    name: "Shell",
    args: { command: "sleep 30", working_directory: "/tmp", block_until_ms: 60_000 },
    toolCallId: "shell-call",
  };
  const output = await drive({
    sessionId: "conversation-a1",
    userMessage: "A1",
    clientRunId: "renderer-generation",
    inlineAgentContext: true,
    steerDuringShell: a2Injection(),
    steerBackgroundsShell: true,
    readDelayMs: 5_100,
    terminalText: () => terminal,
    continuations: [completionRun("native-after-turn-end", shellFinish)],
    responses: [
      {
        ...shellResponse,
        onRequest(request, { invocation }) {
          assert.deepEqual(observe(request, invocation), { request: 1, a1: true, a2: false, completions: 0 });
        },
      },
      {
        name: "ReadFile", args: { path: "/tmp/client-tools.txt" }, toolCallId: "read-finish",
        onRequest(request, { invocation }) {
          assert.deepEqual(observe(request, invocation), { request: 2, a1: true, a2: true, completions: 0 });
          terminal = finishedSteeredTerminal;
        },
      },
      {
        name: "ReadFile", args: { path: "/tmp/client-tools.txt" }, toolCallId: "read-next-step",
        onRequest(request, { invocation }) {
          assert.deepEqual(observe(request, invocation), { request: 3, a1: true, a2: true, completions: 1 });
        },
      },
      {
        text: "Final response",
        onRequest(request, { invocation }) {
          assert.deepEqual(observe(request, invocation), { request: 4, a1: true, a2: true, completions: 1 });
        },
      },
    ],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });

  assert.equal(output.terminal.outcome, "completed", output.stderr);
  assert.equal(output.forceBackgroundShells, 1, "A2 must trigger the native foreground-to-background handoff");
  assert.deepEqual(output.shellBackgroundEvents, [41]);
  assert.equal(output.invocation, 4, "the post-turn native replay must not create a fifth model request");
  assert.deepEqual(rounds, [
    { request: 1, a1: true, a2: false, completions: 0 },
    { request: 2, a1: true, a2: true, completions: 0 },
    { request: 3, a1: true, a2: true, completions: 1 },
    { request: 4, a1: true, a2: true, completions: 1 },
  ]);
  const backgrounded = output.timeline.findIndex(event => event.type === "shell_backgrounded" && event.shellId === 41);
  const secondRequest = output.timeline.findIndex(event => event.type === "inference" && event.invocation === 2);
  const thirdRequest = output.timeline.findIndex(event => event.type === "inference" && event.invocation === 3);
  const fourthRequest = output.timeline.findIndex(event => event.type === "inference" && event.invocation === 4);
  const firstTurnEnd = output.timeline.findIndex(event => event.type === "turn_end");
  const earlyDelivery = output.timeline.findIndex(event => event.type === "background_completion" && event.taskId === "41");
  const nativeReplay = output.timeline.findIndex(event => event.type === "native_completion" && event.taskId === "41");
  assert.ok(backgrounded >= 0 && backgrounded < secondRequest, JSON.stringify(output.timeline));
  assert.ok(earlyDelivery > secondRequest && earlyDelivery < thirdRequest, JSON.stringify(output.timeline));
  assert.ok(thirdRequest < fourthRequest && fourthRequest < firstTurnEnd, JSON.stringify(output.timeline));
  assert.ok(nativeReplay > firstTurnEnd, JSON.stringify(output.timeline));
  assert.deepEqual([...new Set(output.timeline.filter(event => event.type === "inference").map(event => event.sessionId))],
    ["conversation-a1"]);
  const notifications = output.injectionUpdates.filter(update => update.case === "userMessageAppended")
    .map(update => update.value.userMessage)
    .filter(message => message.isSimulatedMsg && message.simulatedMessageMetadata?.taskId === "41");
  assert.equal(notifications.length, 1, "the native replay must be suppressed after early delivery");

  const control = await drive({
    sessionId: "foreground-control",
    userMessage: "A1",
    clientRunId: "renderer-generation",
    inlineAgentContext: true,
    foregroundShell: true,
    responses: [shellResponse, { text: "Foreground finished" }],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });
  assert.equal(control.terminal.outcome, "completed", control.stderr);
  assert.equal(control.forceBackgroundShells, 0, "without A2 the same foreground Shell must not background itself");
  assert.deepEqual(control.shellBackgroundEvents, []);
  assert.equal(control.invocation, 2);
  t.diagnostic(JSON.stringify({
    rounds,
    timeline: output.timeline,
    control: { forceBackgroundShells: control.forceBackgroundShells, shellBackgroundEvents: control.shellBackgroundEvents },
  }));
});

test("a shell that finishes only after a user-steered turn keeps turn-end delivery", { timeout: 60_000 }, async () => {
  const output = await drive({
    sessionId: "conversation-a1",
    userMessage: "A1",
    clientRunId: "renderer-generation",
    resumeReadAfterSteer: true,
    backgroundShell: true,
    terminalText: runningSteeredTerminal,
    injectDuringRead: steerA2DuringRead,
    continuations: [completionRun("turn-end-shell", shellFinish)],
    responses: [
      { name: "Shell", args: { command: "sleep", working_directory: "/tmp" }, toolCallId: "shell-call" },
      { name: "ReadFile", args: { path: "/tmp/client-tools.txt" }, toolCallId: "read-call" },
      { text: "Final response" },
      { text: "Turn-end completion handled" },
    ],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });

  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const a2Request = output.modelRequests.findIndex(request => JSON.stringify(request.messages).includes("A2"));
  assert.equal(a2Request, 2, "the turn-end control must use the same current-run A2 steer");
  const firstTurnEnd = output.timeline.findIndex(event => event.type === "turn_end");
  const delivery = output.timeline.findIndex(event => event.type === "background_completion" && event.taskId === "41");
  assert.ok(firstTurnEnd >= 0 && delivery > firstTurnEnd, JSON.stringify(output.timeline));
  assert.ok(output.modelRequests.slice(0, -1).every(request => !JSON.stringify(request.messages).includes("task_id: 41")),
    "a still-running shell must not be fabricated into earlier model contexts");
  assert.match(JSON.stringify(output.modelRequests.at(-1).messages), /task_id: 41/);
  const messages = output.injectionUpdates.filter(update => update.case === "userMessageAppended")
    .map(update => update.value.userMessage)
    .filter(message => message.isSimulatedMsg && message.simulatedMessageMetadata?.taskId === "41");
  assert.equal(messages.length, 1);
  assert.equal(output.invocation, 4, "only the real turn-end completion may wake the model");
});

test("early shell delivery wins a queued-native race and hydrates as record-only on resume", { timeout: 60_000 }, async () => {
  const running = `---\npid: 771\ncwd: "/tmp"\ncommand: "sleep"\nstatus: running\nstarted_at: 2026-01-01T00:00:00.000Z\nrunning_for_ms: 12\n---\n`;
  const finished = running.replace("status: running", "status: failed") +
    `---\nexit_code: 7\nelapsed_ms: 12\nended_at: 2026-01-01T00:00:01.000Z\n---\n`;
  const output = await drive({
    backgroundShell: true,
    readDelayMs: 5_100,
    terminalText: [running, finished],
    backgroundCompletionsDuringRead: args => args.path === "/tmp/client-tools.txt" ? [shellFinish] : [],
    continuations: [completionRun("resume-early-shell", shellFinish)],
    responses: [
      { name: "Shell", args: { command: "sleep", working_directory: "/tmp" }, toolCallId: "shell-call" },
      { name: "ReadFile", args: { path: "/tmp/client-tools.txt" }, toolCallId: "read-call" },
      { text: "Final response" },
    ],
    toolResult: () => { throw new Error("unexpected tool call"); },
  });

  assert.equal(output.terminal.outcome, "completed", output.stderr);
  const serialized = JSON.stringify(output.modelRequests[2].messages);
  assert.equal(serialized.match(/task_id: 41/g)?.length, 1, JSON.stringify({ reads: output.readRequests, stderr: output.stderr }));
  assert.match(serialized, /The following task has finished/);
  assert.match(serialized, /Briefly inform the user about the task result/);
  assert.equal(output.invocation, 3, "the queued native action and hydrated replay must not invoke inference");
  const messages = output.injectionUpdates.filter(update => update.case === "userMessageAppended")
    .map(update => update.value.userMessage)
    .filter(message => message.isSimulatedMsg && message.simulatedMessageMetadata?.taskId === "41");
  assert.equal(messages.length, 1);
  assert.equal(messages[0].simulatedMessageMetadata.title, "sleep");
  assert.match(messages[0].text, /^<system_notification>/);
  const earlyId = JSON.stringify(["shell-finished", "41", "shell-call"]);
  assert.equal(messages[0].messageId, earlyId);
  assert.ok(output.checkpoint.recentUserMessageIds.includes(earlyId));
});
