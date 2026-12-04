// A resumed child keeps one subagent id but gains a new parent tool call. Its
// run state must be keyed by that call, never by the reused child id.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { SubagentRunStatus, SubagentExecutionEnvironment } = runtime;

function state() {
  const handle = Object.create(runtime.ConversationStateHandle.prototype);
  handle.subagentRunsByParentToolCallId = new Map();
  return handle;
}

test("a resumed child keeps its earlier terminal run and records its own", () => {
  const handle = state();
  handle.recordSubagentRunState("call-old", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.SUCCESS);
  handle.recordSubagentRunState("call-new", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.RUNNING);
  const runs = handle.subagentRunsByParentToolCallId;
  assert.equal(runs.get("call-old").status, SubagentRunStatus.SUCCESS);
  assert.equal(runs.get("call-new").status, SubagentRunStatus.RUNNING);
  assert.equal(runs.get("call-new").subagentId, "child");
  handle.recordSubagentRunState("call-new", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.BACKGROUNDED);
  assert.equal(runs.get("call-new").status, SubagentRunStatus.BACKGROUNDED);
  assert.equal(runs.get("call-new").completedTimestampMs, undefined);
});

test("a terminal run keeps its terminal state when the Task starts again", () => {
  const handle = state();
  handle.recordSubagentRunState("call", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.SUCCESS);
  handle.recordSubagentRunState("call", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.RUNNING);
  assert.equal(handle.subagentRunsByParentToolCallId.get("call").status, SubagentRunStatus.SUCCESS);
});

test("terminal states carry a completion timestamp and keep the environment", () => {
  const handle = state();
  handle.recordSubagentRunState("call", "child", SubagentExecutionEnvironment.CLOUD, SubagentRunStatus.RUNNING);
  handle.recordSubagentRunState("call", undefined, undefined, SubagentRunStatus.ERROR);
  const run = handle.subagentRunsByParentToolCallId.get("call");
  assert.equal(run.status, SubagentRunStatus.ERROR);
  assert.equal(run.environment, SubagentExecutionEnvironment.CLOUD);
  assert.equal(run.subagentId, "child");
  assert.equal(typeof run.completedTimestampMs, "bigint");
});

test("a run without a parent tool call is ignored", () => {
  const handle = state();
  handle.recordSubagentRunState(undefined, "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.RUNNING);
  handle.recordSubagentRunState("", "child", SubagentExecutionEnvironment.LOCAL, SubagentRunStatus.RUNNING);
  assert.equal(handle.subagentRunsByParentToolCallId.size, 0);
});