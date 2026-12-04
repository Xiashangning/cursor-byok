"use strict";

const SHELL = 1;
const SUBAGENT = 2;
const FINISHED = 1;
const PROGRESS = 2;
const BACKGROUND_TASK_COMPLETION = 3;

// A receipt is the message id of an appended completion notification. It only
// suppresses redelivery while the incoming client checkpoint still carries that
// message, so a Revert to an older branch presents the notification again.
function shellReceiptId(item) {
  if (item.kind !== SHELL) return;
  if (item.reason === FINISHED) {
    return JSON.stringify(["shell-finished", item.taskId, item.toolCallId]);
  }
  if (item.reason === PROGRESS && /^Notification limit reached \(\d+\)$/.test(item.title ?? "") &&
      item.detail?.includes("has reached the notification limit")) {
    const match = /^(\d+):task_progress:\d+$/.exec(item.taskId ?? "");
    return match && JSON.stringify(["shell-limit", match[1], item.toolCallId]);
  }
}

class CompletionReceipts {
  constructor(items, sessionId, checkpoint) {
    this.items = items;
    this.sessionId = sessionId;
    this.checkpoint = checkpoint;
    this.pending = [];
  }

  progressCovered(item) {
    const match = /^(\d+):task_progress:(\d+)$/.exec(item.taskId);
    if (!match || !item.toolCallId) return false;
    const [, shellId, sequence] = match;
    if (/^Notification limit reached \(\d+\)$/.test(item.title ?? "") &&
        item.detail?.includes("has reached the notification limit")) {
      return this.checkpoint.recentUserMessageIds.includes(
        JSON.stringify(["shell-limit", shellId, item.toolCallId]));
    }
    const key = n => JSON.stringify(["shell-progress-count", this.sessionId, shellId, item.toolCallId, n]);
    const single = / This is occurrence number (\d+)\./.exec(item.detail ?? "");
    const batch = / (\d+) more times since the previous notification\./.exec(item.detail ?? "");
    let count;
    if (single) count = Number(single[1]);
    else if (batch) {
      const previous = this.items.get(key(Number(sequence) - 1));
      if (previous === undefined) return false;
      count = previous + Number(batch[1]);
    }
    if (!count) return false;
    this.items.set(key(Number(sequence)), count);
    const prefix = JSON.stringify(["shell-progress", shellId, item.toolCallId]).slice(0, -1) + ",";
    return this.checkpoint.recentUserMessageIds.some(receipt => {
      if (!receipt.startsWith(prefix)) return false;
      const suffix = receipt.slice(prefix.length);
      return /^\d+\]$/.test(suffix) && Number(suffix.slice(0, -1)) >= count;
    });
  }

  prepare(action) {
    if (action?.case !== "backgroundTaskCompletionAction") return;
    const delivered = new Set(this.checkpoint.recentUserMessageIds);
    const batch = new Set();
    for (const item of action.value.completions) {
      if (item.recordOnly || !item.taskId) continue;
      const shell = item.kind === SHELL && (item.reason === FINISHED ||
        (item.reason === PROGRESS && /:task_progress:\d+$/.test(item.taskId)));
      const childRun = item.kind === SUBAGENT && item.reason === FINISHED && item.toolCallId && !item.notificationContext;
      if (!shell && !childRun) continue;
      const key = JSON.stringify(["background-completion", this.sessionId, item.kind,
        item.reason, item.taskId, item.toolCallId ?? ""]);
      const receipt = this.items.get(key);
      const earlyReceipt = shellReceiptId(item);
      const progressCovered = shell && item.reason === PROGRESS && this.progressCovered(item);
      if (progressCovered || (earlyReceipt !== undefined && delivered.has(earlyReceipt)) ||
          batch.has(key) || delivered.has(receipt)) {
        item.recordOnly = true;
        continue;
      }
      batch.add(key);
      this.pending.push({ key, taskId: item.taskId, toolCallId: item.toolCallId });
    }
  }

  observe(message) {
    if (message.case === "conversationCheckpointUpdate") {
      this.checkpoint = message.value;
      return;
    }
    const update = message.case === "interactionUpdate" && message.value.message;
    if (update?.case !== "userMessageAppended") return;
    const user = update.value.userMessage;
    const metadata = user?.simulatedMessageMetadata;
    if (user?.simulatedMsgReason !== BACKGROUND_TASK_COMPLETION || !metadata) return;
    const index = this.pending.findIndex(item =>
      item.taskId === metadata.taskId && item.toolCallId === metadata.toolCallId);
    if (index < 0) return;
    const [item] = this.pending.splice(index, 1);
    this.items.set(item.key, user.messageId);
  }
}

module.exports = { CompletionReceipts };
