import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import Module from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import vm from "node:vm";

import { defaultApp, resolveSource } from "../../extract.mjs";

const generatedPath = fileURLToPath(new URL("../../generated/runtime.cjs", import.meta.url));
const extractedSource = readFileSync(generatedPath, "utf8");
const manifest = JSON.parse(readFileSync(new URL("../../generated/manifest.json", import.meta.url)));
let oraclePath;
try {
  oraclePath = join(
    resolveSource(process.env.CURSOR_APP ?? defaultApp(), manifest.clientVersion).appDir,
    manifest.bundle.path,
  );
} catch {
  oraclePath = undefined;
}
const bundle = oraclePath && existsSync(oraclePath) ? readFileSync(oraclePath, "utf8") : undefined;
if (bundle) assert.equal(createHash("sha256").update(bundle).digest("hex"), manifest.bundle.sha256);

function loadNativeFormatter() {
  const marker = "  module.exports = Object.freeze(captured);";
  const instrumented = extractedSource.replace(marker, `  init_background_task_completion_action_handler();
  captured.nativeCompletion = {
    formatBackgroundCompletionsBody, formatMetaParentBackgroundCompletionsBody,
    formatConsolidatedWakeBody, composeCompletionPromptMessage,
    getNotificationAcknowledgementUserQuery, ensureUserMessageTiming,
  };
${marker}`);
  assert.notEqual(instrumented, extractedSource);
  const loaded = new Module(generatedPath);
  loaded.filename = generatedPath;
  loaded.paths = Module._nodeModulePaths(dirname(generatedPath));
  loaded._compile(instrumented, generatedPath);
  return loaded.exports.nativeCompletion;
}
const native = loadNativeFormatter();

// Keep the actual extracted preparation, native formatting and checkpoint message
// construction. Replace collaborators only at state, I/O and inference boundaries.
const noop = () => {};
const identity = value => value;
class Turn {}
class Message {
  constructor(fields) { Object.assign(this, fields); }
}
function section(source, from, to) {
  const start = source.indexOf(from);
  assert.ok(start >= 0, from);
  const end = source.indexOf(to, start + from.length);
  assert.ok(end > start, to);
  return source.slice(start, end);
}
function loadHandler(source) {
  const early = source.includes("function terminalStatusFromHeader(")
    ? section(source, "function terminalStatusFromHeader(", "function isShellOutputCompletion(")
    : "function terminalExitFromSnapshot(){} function deliverFinishedShells(){}";
  const helpers = section(source, "function isShellOutputCompletion(", "function isWorkerMessageCompletion(");
  const metadata = section(source, "function getBackgroundTaskCompletionMetadata(", "var import_node_crypto13");
  const handler = section(source, "BackgroundTaskCompletionActionHandler=class extends", "async handleSingleStep(");
  return vm.runInNewContext(early + helpers + metadata + "\nlet " + handler +
    "}; ({ Handler: BackgroundTaskCompletionActionHandler, deliverFinishedShells, terminalExitFromSnapshot })", {
    AbstractUserMessageActionHandler: class {
      constructor(config, resourceAccessor, interactionListener) {
        Object.assign(this, { config, resourceAccessor, interactionListener });
      }
      mergeRequestContextTools() {}
    }, AgentConversationTurnHandle: Turn,
    BackgroundTaskCompletionReason: { TASK_FINISHED: 1, TASK_PROGRESS: 2 },
    BackgroundTaskKind: { SHELL: 1, SUBAGENT: 2 }, BackgroundTaskStatus: { SUCCESS: 1, ERROR: 2, ABORTED: 3 },
    BackgroundTaskNotificationContext: { UNSPECIFIED: 0 }, BackgroundTaskCompletion: Message,
    UserMessage: Message, SelectedContext: Message, AgentMode: { AGENT: 1 }, AgentType: { IDE: 1 },
    SimulatedMsgReason: { BACKGROUND_TASK_COMPLETION: 1 }, PrivacyCapability: {},
    fromRedactedBackgroundTaskCompletionAction: identity, toRedactedBackgroundTaskCompletionAction: identity,
    toRedactedInteractionUpdate: identity, Updates: { userMessageAppended: identity }, toRedactedCoreMessages: identity,
    createSpan: ctx => ({ ctx }), __addDisposableResource26: (_, span) => span,
    __disposeResources26: env => { if (env.hasError) throw env.error; },
    summarizeBackgroundTaskCompletions: noop, logBackgroundTaskCompletionOutcome: noop,
    recordShellCompletionExit: noop, reactivatePausedGoalForTurn: noop, buildRequestContextOptions: noop,
    resolveRequestContext: () => ({ requestContext: {} }), resolveProjectConversationContext: () => ({ isRootProjectConversation: false }),
    isProjectSendMessageEnabled: () => false, getDynamicToolTurnSnapshot: noop,
    fromRedactedSelectedContext: identity, fromRedactedRequestContext: identity, FileOperationLockManager: class {},
    formatBackgroundCompletionsBody: native.formatBackgroundCompletionsBody,
    formatMetaParentBackgroundCompletionsBody: native.formatMetaParentBackgroundCompletionsBody,
    formatConsolidatedWakeBody: native.formatConsolidatedWakeBody,
    composeCompletionPromptMessage: native.composeCompletionPromptMessage,
    getNotificationAcknowledgementUserQuery: native.getNotificationAcknowledgementUserQuery,
    ensureUserMessageTiming: native.ensureUserMessageTiming,
    import_node_crypto13: { randomUUID: () => "test-message" },
    readExecutorResource: {}, ReadArgs: Message, generateSeededUuid: identity,
    logger53: { warn: noop }, performance, init_background_shell2: noop,
    ShellOutputNotificationObserver: class {
      constructor(args) { this.args = args; this.matchedOccurrences = 0; this.carryover = ""; }
      observe(data) {
        const text = this.carryover + data;
        const pattern = new RegExp(this.args.config.pattern, "gm");
        let match;
        while ((match = pattern.exec(text)) !== null) {
          this.matchedOccurrences += 1;
          const occurrence = this.matchedOccurrences;
          const taskId = `${this.args.shellId}:task_progress:${occurrence}`;
          this.args.registry.enqueue({ payload: { taskId, toolCallId: this.args.toolCallId, kind: "shell",
            status: "success", title: this.args.config.reason, outputPath: this.args.outputPath,
            detail: `Shell output has pattern /${this.args.config.pattern}/. This is occurrence number ${occurrence}. Matched text: ${match[0]}. The title message is being displayed to the user.` } });
        }
        this.carryover = text.slice(-1024);
      }
      finish() {}
    },
  });
}

function terminalText(status, firstFooterLine, body = "") {
  const header = `---\npid: 771\ncwd: "/tmp"\ncommand: "sleep"\nstatus: ${status}\nstarted_at: 2026-01-01T00:00:00.000Z\nrunning_for_ms: 12\n---\n`;
  const footer = firstFooterLine === undefined ? "" :
    `---\n${firstFooterLine}\nelapsed_ms: 12\nended_at: 2026-01-01T00:00:01.000Z\n---\n`;
  return header + body + footer;
}
function readResult(content, offset, limit) {
  const lines = content.split("\n");
  const selected = offset < 0 ? lines.slice(offset) : lines.slice(offset - 1, offset - 1 + limit);
  return { result: { case: "success", value: {
    output: { case: "content", value: selected.join("\n") },
    totalLines: lines.length, truncated: false, rangeApplied: true,
  } } };
}

const ctx = { withName: () => ({}), signal: { aborted: false, throwIfAborted: noop } };
function session(Handler, options = {}) {
  const bubbles = [], turns = [], loops = [], checkpoints = [], reads = [];
  const prompt = { messages: [], appendMessages(messages) { this.messages.push(...messages); } };
  const state = {
    turns: [], messages: [], recentUserMessageIds: options.recentUserMessageIds ?? [], mode: 1,
    isRootProjectConversation: false,
    ensureSubagentStatesLoaded: noop, recordSubagentRunCompletion: noop,
    settleVoiceCallTimeTask: noop, getPrivacyMode: noop,
    getBlobStore: noop, resolveStepMode: noop, noteSendToCallToolName: noop,
    isDsv3: () => false, getSubagentThreadId: noop,
    async computeNewStructure() {
      return { recentUserMessageIds: [...this.recentUserMessageIds], userMessages: [...this.messages] };
    },
    createBackgroundTaskCompletionTurn(_, message) {
      turns.push(message.text);
      const turn = Object.assign(new Turn(), { userMessage: { get: () => message }, steps: [] });
      this.turns.push({ get: () => turn });
      this.messages.push(message);
      this.recentUserMessageIds.push(message.messageId);
      return { turn };
    },
  };
  const handler = Object.assign(new Handler(), {
    config: { featureFlags: { enableBackgroundTaskProgress: true }, toolsGenerator: () => ({ getTool: noop }), agentType: 1 },
    mergeRequestContextTools: noop,
    interactionListener: { sendUpdate: (_, message) => bubbles.push(message) },
    runTurnLoop: async (_, executor, state, latest) => loops.push((await latest.userMessage.get()).text),
    resourceAccessor: { get: () => ({ async execute(_, args) {
      reads.push({ offset: args.offset, limit: args.limit });
      if (options.failReads?.()) throw new Error("transient read failure");
      return readResult(options.terminal ?? "", args.offset, args.limit);
    } }) },
  });
  handler.actionHandlers = new Map([["backgroundTaskCompletionAction", handler]]);
  const onStateUpdate = async (_, checkpoint) => { checkpoints.push(checkpoint); };
  return { bubbles, turns, loops, checkpoints, prompt, state, reads,
    async send(completions) {
      await handler.handle(ctx, { completions }, prompt, state, [], onStateUpdate);
    },
    async early(deliverFinishedShells, candidate = {}, pending = new Map([["shell-call", {
        shellId: 41, pid: 771, path: "/tmp/41.txt", toolCallId: "shell-call", title: "sleep", ...candidate,
      }]])) {
      const turn = await deliverFinishedShells(ctx, pending, [], new Turn(), state, prompt, {}, [], handler, onStateUpdate);
      return { turn, remaining: pending.size, pending };
    },
  };
}

const finish = { taskId: "41", toolCallId: "shell-call", kind: 1, reason: 1, status: 2,
  title: "sleep", detail: "exit_code=7", outputPath: "/tmp/41.txt", notificationContext: 0 };
const progress = { ...finish, taskId: "41:task_progress:1", reason: 2, status: 1,
  title: "Ready", detail: "Shell output has pattern /READY/. This is occurrence number 1. Matched text: READY." };
const child = { ...finish, taskId: "child", toolCallId: "child-call", kind: 2, status: 1,
  title: "child", detail: undefined, outputPath: undefined };
const extracted = loadHandler(extractedSource);
const official = bundle && loadHandler(bundle);

function latestPrompt(s) {
  return s.prompt.messages.at(-1)?.content;
}
function comparable(s) {
  return JSON.parse(JSON.stringify({
    bubbles: s.bubbles.map(message => ({ text: message.text, metadata: message.simulatedMessageMetadata,
      reason: message.simulatedMsgReason, threadId: message.threadId })),
    turns: s.turns, loops: s.loops, prompt: s.prompt.messages,
  }));
}

test("official and extracted idle completions use identical native formatting", { skip: !official }, async () => {
  const left = session(official.Handler), right = session(extracted.Handler);
  await left.send([finish]);
  await right.send([finish]);
  assert.deepEqual(comparable(right), comparable(left));
  assert.equal(right.loops.length, 1);
  assert.match(right.turns[0], /^<system_notification>/);
  assert.match(right.turns[0], /title: sleep/);
  assert.match(latestPrompt(right), /<user_query>Briefly inform the user/);
});

test("early and idle native delivery produce the same text, prompt and metadata without early inference", async () => {
  const early = session(extracted.Handler, { terminal: terminalText("failed", "exit_code: 7") });
  const idle = session(extracted.Handler);
  const earlyResult = await early.early(extracted.deliverFinishedShells);
  await idle.send([finish]);

  assert.equal(earlyResult.remaining, 0);
  assert.equal(early.loops.length, 0);
  assert.equal(early.bubbles.length, 1);
  assert.equal(early.bubbles[0].text, idle.bubbles[0].text);
  assert.deepEqual(early.bubbles[0].simulatedMessageMetadata, idle.bubbles[0].simulatedMessageMetadata);
  assert.equal(latestPrompt(early), latestPrompt(idle));
  assert.equal(early.bubbles[0].messageId, JSON.stringify(["shell-finished", "41", "shell-call"]));
  assert.notEqual(idle.bubbles[0].messageId, early.bubbles[0].messageId);
  assert.deepEqual(early.checkpoints.at(-1).recentUserMessageIds, [early.bubbles[0].messageId]);
  assert.equal(early.checkpoints.at(-1).userMessages[0].text, idle.bubbles[0].text);
});

test("a native completion queued before early delivery drains as record-only with no duplicate or inference", async () => {
  const s = session(extracted.Handler, { terminal: terminalText("failed", "exit_code: 7") });
  const queuedNative = { ...finish };
  await s.early(extracted.deliverFinishedShells);
  await s.send([queuedNative]);

  assert.equal(queuedNative.recordOnly, true);
  assert.equal(s.bubbles.length, 1);
  assert.equal(s.turns.length, 1);
  assert.equal(s.prompt.messages.length, 1);
  assert.equal(s.loops.length, 0);
});

test("checkpoint receipt scope survives resume but not Revert to a branch without it", async () => {
  const early = session(extracted.Handler, { terminal: terminalText("failed", "exit_code: 7") });
  await early.early(extracted.deliverFinishedShells);
  const receipt = early.checkpoints.at(-1).recentUserMessageIds[0];

  const resumed = session(extracted.Handler, { recentUserMessageIds: [receipt] });
  await resumed.send([{ ...finish }]);
  assert.equal(resumed.bubbles.length, 0);
  assert.equal(resumed.loops.length, 0);

  const rewound = session(extracted.Handler, { recentUserMessageIds: [] });
  await rewound.send([{ ...finish }]);
  assert.equal(rewound.bubbles.length, 1);
  assert.equal(rewound.loops.length, 1);
});

test("mixed native replay still delivers a fresh child and native progress", async () => {
  const s = session(extracted.Handler, { terminal: terminalText("failed", "exit_code: 7") });
  await s.early(extracted.deliverFinishedShells);
  await s.send([{ ...finish }, { ...progress }, { ...child }]);

  assert.equal(s.bubbles.length, 3);
  assert.deepEqual(s.bubbles.map(message => message.simulatedMessageMetadata.taskId), ["41", "41:task_progress:1", "child"]);
  assert.equal(s.loops.length, 1);
  assert.match(s.loops[0], /title: child/);
});

test("terminal failure footers accept unknown exits and errors while running output stays pending", () => {
  for (const [footer, expected] of [
    ["exit_code: 7", { status: "failed", exitCode: 7 }],
    ["exit_code: unknown", { status: "failed", exitCode: undefined }],
    ['error: "spawn failed"', { status: "failed", exitCode: undefined }],
  ]) {
    const text = terminalText("failed", footer);
    assert.deepEqual({ ...extracted.terminalExitFromSnapshot(text, text.slice(text.indexOf("---\n" + footer))) },
      { ...expected, endedAt: "2026-01-01T00:00:01.000Z" });
  }
  const running = terminalText("running", undefined, '[stdin] READY\nerror: "not a footer"\n');
  assert.equal(extracted.terminalExitFromSnapshot(running, ""), undefined);
  const aborted = terminalText("aborted", undefined);
  assert.deepEqual({ ...extracted.terminalExitFromSnapshot(aborted, "") }, { status: "aborted", exitCode: undefined });
});

test("unknown exits and native error footers become failed native notifications", async () => {
  for (const footer of ["exit_code: unknown", 'error: "spawn failed"']) {
    const s = session(extracted.Handler, { terminal: terminalText("failed", footer) });
    await s.early(extracted.deliverFinishedShells);

    assert.equal(s.bubbles.length, 1, footer);
    assert.match(s.bubbles[0].text, /status: error/, footer);
    assert.doesNotMatch(s.bubbles[0].text, /exit_code=undefined/, footer);
    assert.equal(s.loops.length, 0, footer);
  }
});

test("BYOK background spawns suppress stdin logging and use the native notification limit", () => {
  assert.ok(extractedSource.includes("toolCallId:options2.toolCallId,suppressStdinLogging:true"));
  assert.ok(extractedSource.includes("enableWriteShellStdinTool:true,suppressStdinLogging:true"));
  assert.ok(extractedSource.includes("suppressStdinLogging:true,description:args.description"));
  assert.ok(extractedSource.includes("MANAGED_LOCAL_FEATURE_FLAGS={closeStdin:true") &&
    extractedSource.includes("outputNotificationLimit:100,subagentSupportInterrupt:true"));
});

test("early watch matches reach the next model step before native delivery", async () => {
  const s = session(extracted.Handler, { terminal: terminalText("running", undefined, "READY\n") });
  const result = await s.early(extracted.deliverFinishedShells, { watch: { pattern: "READY", reason: "ready" } });

  assert.equal(result.remaining, 1);
  assert.equal(s.bubbles.length, 1);
  assert.equal(s.loops.length, 0);
  assert.equal(s.bubbles[0].simulatedMessageMetadata.taskId, "41:task_progress:1");
  assert.match(s.bubbles[0].text, /This is occurrence number 1/);
  const receipt = JSON.stringify(["shell-progress", "41", "shell-call", 1]);
  assert.equal(s.bubbles[0].messageId, receipt);
  assert.ok(s.checkpoints.at(-1).recentUserMessageIds.includes(receipt));

  const queued = { taskId: "41:task_progress:1", toolCallId: "shell-call", kind: 1, reason: 2, status: 1,
    title: "ready", outputPath: "/tmp/41.txt",
    detail: "Shell output has pattern /READY/. This is occurrence number 1. Matched text: READY. The title message is being displayed to the user." };
  await s.send([queued]);
  assert.equal(queued.recordOnly, true);
  assert.equal(s.bubbles.length, 1);
  assert.equal(s.loops.length, 0);
});

test("a truncated terminal body defers early watch delivery to the native stream", async () => {
  const body = "[stdout truncated by cursor: the command wrote too much]\nREADY\n";
  const s = session(extracted.Handler, { terminal: terminalText("running", undefined, body) });
  const result = await s.early(extracted.deliverFinishedShells, { watch: { pattern: "READY", reason: "ready" } });

  assert.equal(result.remaining, 1);
  assert.equal(s.bubbles.length, 0);
  assert.equal(s.prompt.messages.length, 0);
});

test("terminal checks are throttled per shell until five seconds elapse", async () => {
  const s = session(extracted.Handler, { terminal: terminalText("running", undefined, "") });
  const first = await s.early(extracted.deliverFinishedShells);
  const reads = s.reads.length;
  await s.early(extracted.deliverFinishedShells, {}, first.pending);
  assert.equal(s.reads.length, reads);

  first.pending.get("shell-call").nextCheckAt = 0;
  await s.early(extracted.deliverFinishedShells, {}, first.pending);
  assert.ok(s.reads.length > reads);
});

test("a failed terminal read retries at the next safe boundary", async () => {
  let failing = true;
  const s = session(extracted.Handler, { terminal: terminalText("running", undefined, "READY\n"),
    failReads: () => failing });
  const first = await s.early(extracted.deliverFinishedShells, { watch: { pattern: "READY", reason: "ready" } });
  assert.equal(s.bubbles.length, 0);
  const failedReads = s.reads.length;

  failing = false;
  await s.early(extracted.deliverFinishedShells, { watch: { pattern: "READY", reason: "ready" } }, first.pending);
  assert.ok(s.reads.length > failedReads);
  assert.equal(s.bubbles.length, 1);
});

test("a queued native progress batch is covered by an early cumulative marker", async () => {
  const marker = JSON.stringify(["shell-progress", "41", "shell-call", 3]);
  const s = session(extracted.Handler, { recentUserMessageIds: [marker] });
  const first = { ...progress, detail: "Shell output has pattern /READY/. This is occurrence number 1." };
  const batch = { ...progress, taskId: "41:task_progress:2", detail: "Shell output matched /READY/ 2 more times since the previous notification." };
  await s.send([first, batch]);

  assert.equal(first.recordOnly, true);
  assert.equal(batch.recordOnly, true);
  assert.equal(s.bubbles.length, 0);
  assert.equal(s.loops.length, 0);

  const limit = { ...progress, taskId: "41:task_progress:2", title: "Notification limit reached (100)",
    detail: "Shell output matched /READY/ 100 times and has reached the notification limit. No further notifications will be sent for this pattern." };
  const limited = session(extracted.Handler, { recentUserMessageIds: [JSON.stringify(["shell-limit", "41", "shell-call"])] });
  await limited.send([limit]);
  assert.equal(limit.recordOnly, true);
  assert.equal(limited.bubbles.length, 0);
});

test("ambiguous stdin is never scanned for early watch matches", async () => {
  const s = session(extracted.Handler, {
    terminal: terminalText("running", undefined, "[stdin] READY\ncontinuation READY\n"),
  });
  const result = await s.early(extracted.deliverFinishedShells, {
    watch: { pattern: "READY", reason: "ready" },
  });

  assert.equal(result.remaining, 1);
  assert.equal(s.bubbles.length, 0);
  assert.equal(s.prompt.messages.length, 0);
  assert.deepEqual(s.reads, [{ offset: 1, limit: 9 }, { offset: 9, limit: 200 }]);
});
