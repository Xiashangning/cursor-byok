import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { createDesktopBridgeClient } = require("../desktop_bridge.cjs");

async function desktop(t, { status = "running", sendStatus = "queued", duplicate = false } = {}) {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), "byok-desktop-"));
  const socketPath = path.join(directory, "bridge.sock");
  const calls = [];
  const token = "a".repeat(64);
  const server = http.createServer(async (request, response) => {
    assert.equal(request.headers.authorization, `Bearer ${token}`);
    let body = "";
    for await (const chunk of request) body += chunk;
    const input = JSON.parse(body);
    calls.push(input);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify(input.type === "listThreads"
      ? { threads: [{ id: "child", source: "local", status, title: "Child" }] }
      : { status: sendStatus, threadId: input.threadId }));
  });
  await new Promise((resolve) => server.listen(socketPath, resolve));
  t.after(async () => {
    await new Promise((resolve) => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
  });
  const discovery = { protocolVersion: 1, pid: process.pid, socketPath, token };
  await fs.writeFile(path.join(directory, "cursor.json"), JSON.stringify(discovery), { mode: 0o600 });
  if (duplicate) await fs.writeFile(path.join(directory, "other.json"), JSON.stringify(discovery), { mode: 0o600 });
  return { client: createDesktopBridgeClient({ discoveryDir: directory }), calls };
}

test("native desktop delivery authenticates, selects the running child and never forces a new turn", async (t) => {
  const { client, calls } = await desktop(t);
  await client.sendMessage({ agentId: "child", message: "Message from parent" });
  assert.deepEqual(calls, [
    { type: "listThreads" },
    { type: "sendMessage", threadId: "child", text: "Message from parent", force: false },
  ]);
});

test("completed, unknown and ambiguous desktop targets are rejected before submission", async (t) => {
  for (const options of [{ status: "completed" }, { duplicate: true }, {}]) {
    const { client, calls } = await desktop(t, options);
    await assert.rejects(client.sendMessage({ agentId: Object.keys(options).length ? "child" : "missing", message: "do work" }), /desktop_bridge_target/);
    assert.equal(calls.filter((call) => call.type === "sendMessage").length, 0);
  }
});

test("a submitted response is not reported as an in-run steer and is not retried", async (t) => {
  const { client, calls } = await desktop(t, { sendStatus: "submitted" });
  await assert.rejects(client.sendMessage({ agentId: "child", message: "do work" }), /desktop_bridge_not_queued/);
  assert.equal(calls.filter((call) => call.type === "sendMessage").length, 1);
});
