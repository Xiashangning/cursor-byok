import test from "node:test";
import assert from "node:assert/strict";
import { CompletionReceipts } from "../completion_receipts.cjs";

const finish = { taskId: "41", toolCallId: "tool", kind: 1, reason: 1 };
const progress = { ...finish, taskId: "41:task_progress:1", reason: 2 };
const child = { ...finish, kind: 2, taskId: "child", toolCallId: "spawn" };
const checkpoint = { turns: [], recentUserMessageIds: ["visible"] };
const before = { turns: [], recentUserMessageIds: [] };
function prepare(receipts, ...items) {
  const completions = items.map(item => ({ ...item }));
  receipts.prepare({ case: "backgroundTaskCompletionAction", value: { completions } });
  return completions.map(item => Boolean(item.recordOnly));
}
function observe(receipts, item, messageId = "visible") {
  receipts.observe({ case: "interactionUpdate", value: { message: { case: "userMessageAppended",
    value: { userMessage: { simulatedMsgReason: 3, messageId, simulatedMessageMetadata: item } },
  } } });
}

test("a notification is suppressed once the client checkpoint carries its message", () => {
  const items = new Map();
  const run = new CompletionReceipts(items, "parent", before);
  assert.deepEqual(prepare(run, progress), [false]);
  observe(run, progress);
  const replay = state => new CompletionReceipts(items, "parent", state);
  assert.deepEqual(prepare(replay(checkpoint), progress), [true]);
  assert.deepEqual(prepare(replay(checkpoint), progress, finish, child), [true, false, false]);
  assert.deepEqual(prepare(replay(before), progress), [false]);
  assert.deepEqual(prepare(new CompletionReceipts(items, "another", checkpoint), progress), [false]);
});

test("observation alone never suppresses redelivery before the client confirms it", () => {
  const items = new Map();
  const run = new CompletionReceipts(items, "parent", before);
  prepare(run, finish);
  observe(run, finish);
  assert.equal(items.size, 1);
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", before), finish), [false]);
});

test("a revoked notification is delivered again on the branch that lacks it", () => {
  const items = new Map();
  const run = new CompletionReceipts(items, "parent", before);
  prepare(run, finish);
  observe(run, finish);
  const rewound = { turns: [], recentUserMessageIds: ["other"] };
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", rewound), finish), [false]);
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", checkpoint), finish), [true]);
});

test("a resumed child, interactive children and workers retain their native visibility", () => {
  const items = new Map();
  const first = new CompletionReceipts(items, "parent", before);
  assert.deepEqual(prepare(first, child, child), [false, true]);
  observe(first, child);
  const replay = new CompletionReceipts(items, "parent", checkpoint);
  assert.deepEqual(prepare(replay, child, { ...child, toolCallId: "resume" },
    { ...child, notificationContext: 1 }, { ...child, reason: 4 },
    { ...child, toolCallId: undefined }), [true, false, false, false, false]);
});

test("each notification in one batch is proven by its own message", () => {
  const items = new Map();
  const second = { ...finish, taskId: "42", toolCallId: "tool-2" };
  const run = new CompletionReceipts(items, "parent", before);
  assert.deepEqual(prepare(run, finish, second), [false, false]);
  observe(run, finish);
  observe(run, second, "visible-2");
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", checkpoint), finish, second), [true, false]);
  const confirmed = { ...checkpoint, recentUserMessageIds: ["visible", "visible-2"] };
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", confirmed), finish, second), [true, true]);
});

test("early shell finish uses the receipt in the current checkpoint only", () => {
  const earlyId = JSON.stringify(["shell-finished", "41", "tool"]);
  const replay = new CompletionReceipts(new Map(), "parent", { ...checkpoint, recentUserMessageIds: [earlyId] });
  assert.deepEqual(prepare(replay, finish, { ...finish, status: 3 }, progress, { ...finish, toolCallId: "other" }), [true, true, false, false]);
  assert.deepEqual(prepare(new CompletionReceipts(new Map(), "parent", before), finish), [false]);
});

test("early progress markers cover native occurrences up to the delivered count", () => {
  const state = { ...checkpoint, recentUserMessageIds: [JSON.stringify(["shell-progress", "41", "tool", 3])] };
  const items = new Map();
  const first = { ...progress, detail: "Shell output has pattern /READY/. This is occurrence number 1." };
  const batch = { ...progress, taskId: "41:task_progress:2", detail: "Shell output matched /READY/ 2 more times since the previous notification." };
  const later = { ...progress, taskId: "41:task_progress:3", detail: "Shell output has pattern /READY/. This is occurrence number 4." };
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", state), first, batch, later), [true, true, false]);
  assert.deepEqual(prepare(new CompletionReceipts(items, "parent", before), first), [false]);
});

test("limit notification is suppressed by shell and tool call", () => {
  const limit = { ...progress, taskId: "41:task_progress:2", title: "Notification limit reached (100)",
    detail: "Shell output matched /READY/ 100 times and has reached the notification limit. No further notifications will be sent for this pattern." };
  const receipt = JSON.stringify(["shell-limit", "41", "tool"]);
  const replay = ids => new CompletionReceipts(new Map(), "parent", { ...checkpoint, recentUserMessageIds: ids });
  assert.deepEqual(prepare(replay([JSON.stringify(["shell-progress", "41", "tool", 1])]), limit), [false]);
  assert.deepEqual(prepare(replay([receipt]), limit, { ...limit, toolCallId: "other" }), [true, false]);
});