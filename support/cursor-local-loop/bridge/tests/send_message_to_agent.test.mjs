import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createSendMessageToAgentTool } = require("../send_message_to_agent.cjs");

async function* chunks(value) {
  const json = JSON.stringify(value);
  yield json.slice(0, 12);
  yield json.slice(12);
}

test("steer tool dispatches with server-owned sender identity and native tool-call output", async () => {
  const sent = [];
  const receipt = { agent_id: "child", injection_id: "source-run:tool", run_id: "child-run", status: "queued" };
  const tool = createSendMessageToAgentTool({ runtime, sourceSessionId: "parent", sourceRunId: "source-run", send: async (input) => { sent.push(input); return receipt; } });
  const ctx = runtime.createContext();
  let wire;
  let completed;
  const result = await tool.execute(ctx, {
    async executeToolCall(_ctx, call, id, execute, mergeResult) {
      wire = runtime.ToolCall.fromBinary(call.toBinary());
      assert.equal(id, "tool");
      const result = await execute();
      completed = runtime.ToolCall.fromBinary(mergeResult(result).toBinary());
      return result;
    },
  }, chunks({ agent_id: "child", message: "Keep the prior history; focus on the parser." }), { toolCallId: "tool" });
  assert.equal(sent.length, 1);
  assert.equal(sent[0].sourceSessionId, "parent");
  assert.equal(sent[0].sourceRunId, "source-run");
  assert.equal(sent[0].signal, ctx.signal);
  assert.equal(wire.tool.case, "sendToAgentToolCall");
  assert.equal(wire.toolCallId, "tool");
  assert.equal(wire.tool.value.args.agentId, "child");
  assert.equal(wire.tool.value.args.message, sent[0].message);
  assert.equal(result.result.case, "success");
  assert.equal(completed.tool.value.result.result.case, "success");
  assert.equal(completed.tool.value.args.agentId, "child");
  assert.equal(result.result.value.deliveredAs, "queued");
  const rendered = await tool.render(ctx, result);
  assert.deepEqual(JSON.parse(rendered.content[0].text), receipt);
  assert.equal(rendered.isError, false);
});

test("invalid or spoofed steer arguments never reach the dispatcher", async () => {
  let calls = 0;
  const tool = createSendMessageToAgentTool({ runtime, sourceSessionId: "parent", sourceRunId: "source-run", send: async () => { calls++; } });
  for (const args of [{ agent_id: "child", message: " " }, { agent_id: "child", message: "hi", sourceSessionId: "other" }, { agent_id: 3, message: "hi" }]) {
    await assert.rejects(tool.execute(runtime.createContext(), {}, chunks(args), { toolCallId: "tool" }), /requires non-empty/);
  }
  assert.equal(calls, 0);
  const failure = tool.serializeError(new Error("target_not_running"));
  const decoded = runtime.ToolCall.fromBinary(failure.toBinary());
  assert.equal(decoded.tool.value.result.result.value.error, "target_not_running");
  assert.equal((await tool.render(runtime.createContext(), decoded.tool.value.result)).isError, true);
});

test("custom steer tool honors proto restrictions and official advertisement clamping", async () => {
  const { addSendMessageToAgent } = require("../send_message_to_agent.cjs");
  const task = { toolIdentifier: "TASK", name: "Task", descriptionGenerator: () => "Task" };
  const mcp = Array.from({ length: 299 }, (_, i) => ({
    toolIdentifier: "MCP", name: `mcp_fixture_${i}`, descriptionGenerator: () => "Fixture",
  }));
  const client = { options: { createAgentConfig: async () => ({ config: {
    toolsGenerator: props => runtime.finalizeToolSet(props, [task, ...mcp]),
  } }) } };
  addSendMessageToAgent(client, runtime, async () => {});
  const built = await client.options.createAgentConfig({ runOptions: { conversationId: "parent", generationUUID: "run" } });
  const generate = featureFlags => built.config.toolsGenerator({ featureFlags, maxAdvertisedTools: 300 });
  assert.equal(generate({ excludedTools: ["send_to_agent_tool_call"] }).hasTool("SEND_TO_AGENT"), false);
  assert.equal(generate({ allowedTools: ["task_tool_call"] }).hasTool("SEND_TO_AGENT"), false);
  const allowed = generate({ allowedTools: ["task_tool_call", "send_to_agent_tool_call"] });
  assert.deepEqual(allowed.getAllTools().map(t => t.name), ["Task", "SendMessageToAgent"]);
  const full = generate({});
  assert.equal(full.getAllTools().length, 300);
  assert.equal(full.hasTool("TASK"), true);
  assert.equal(full.hasTool("SEND_TO_AGENT"), true);
  assert.equal(full.getAllTools().filter(t => t.toolIdentifier === "MCP").length, 298);
});
