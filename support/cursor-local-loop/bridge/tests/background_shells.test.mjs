import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createBackgroundShellRegistry } = require("../background_shells.cjs");

function serverShellArgs(toolCallId = "tool-shell") {
  return new runtime.AgentServerMessage({ message: {
    case: "execServerMessage",
    value: { id: 7, execId: "exec-shell", message: {
      case: "shellStreamArgs",
      value: { command: "sleep 30", workingDirectory: "/tmp", toolCallId },
    } },
  } });
}


function clientBackgrounded(pid) {
  return new runtime.AgentClientMessage({ message: {
    case: "execClientMessage",
    value: { id: 7, execId: "exec-shell", message: {
      case: "shellStream",
      value: { event: {
        case: "backgrounded",
        value: { shellId: 41, command: "sleep 30", workingDirectory: "/tmp", pid },
      } },
    } },
  } });
}

async function observe(registry, sessionId, remote, direction, message, turnId = "turn-1") {
  await registry.observeExecEvent({
    sessionId,
    turnId,
    remote,
    direction,
    data: Buffer.from(message.toBinary()),
  });
}

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if (error.code === "ESRCH") return false;
    throw error;
  }
}

async function waitForExit(pid) {
  for (let attempt = 0; attempt < 50 && alive(pid); attempt += 1) await delay(20);
  assert.equal(alive(pid), false, `process ${pid} should exit`);
}

test("subtree cancellation terminates an owned background shell and its descendants only", {
  skip: process.platform === "win32",
  timeout: 5000,
}, async () => {
  const registry = createBackgroundShellRegistry({
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
  });
  const shell = spawn("/bin/sh", ["-c", "sleep 30 & echo $!; wait"], { stdio: ["ignore", "pipe", "ignore"] });
  const unrelated = spawn("sleep", ["30"], { stdio: "ignore" });
  let descendantPid;
  try {
    descendantPid = await new Promise((resolve, reject) => {
      shell.once("error", reject);
      shell.stdout.once("data", (chunk) => resolve(Number(chunk.toString().trim())));
    });
    assert.ok(Number.isInteger(descendantPid) && descendantPid > 0);
    await observe(registry, "child", false, "to_client", serverShellArgs());
    await observe(registry, "child", false, "from_client", clientBackgrounded(shell.pid));
    await observe(registry, "root", false, "to_client", serverShellArgs("tool-root"));
    await observe(registry, "root", false, "from_client", clientBackgrounded(unrelated.pid));

    await registry.cancelSubtree(new Set(["child"]));

    await waitForExit(shell.pid);
    await waitForExit(descendantPid);
    assert.equal(alive(unrelated.pid), true, "an unrelated root shell must keep running");
  } finally {
    try { shell.kill("SIGKILL"); } catch {}
    try { process.kill(descendantPid, "SIGKILL"); } catch {}
    try { unrelated.kill("SIGKILL"); } catch {}
  }
});

test("remote background shells fail closed without killing a local pid", async () => {
  const kills = [];
  const registry = createBackgroundShellRegistry({
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    kill: (pid, signal) => kills.push({ pid, signal }),
  });
  await observe(registry, "remote-child", true, "to_client", serverShellArgs());
  await observe(registry, "remote-child", true, "from_client", clientBackgrounded(12345));
  await assert.rejects(
    registry.cancelSubtree(new Set(["remote-child"])),
    (error) => error.code === "remote-background-shell" && /remote-child/.test(error.message),
  );
  assert.deepEqual(kills, []);
});

test("a changed process identity is never killed", async () => {
  const kills = [];
  let inspections = 0;
  const registry = createBackgroundShellRegistry({
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    inspect: async () => {
      inspections += 1;
      return inspections === 1
        ? { start: "original start", command: "original command" }
        : { start: "replacement start", command: "replacement command" };
    },
    kill: (pid, signal) => kills.push({ pid, signal }),
  });
  await observe(registry, "child", false, "to_client", serverShellArgs());
  await observe(registry, "child", false, "from_client", clientBackgrounded(12345));
  await assert.rejects(
    registry.cancelSubtree(new Set(["child"])),
    (error) => error.code === "background-shell-identity-mismatch",
  );
  assert.deepEqual(kills, []);
});

test("Exec ids reused by later turns do not erase earlier background shells", async () => {
  const killed = [];
  const registry = createBackgroundShellRegistry({
    codecs: runtime,
    inspect: async pid => ({ pid, start: `start-${pid}`, command: "sleep 30" }),
    descendants: async () => [],
    kill: pid => killed.push(pid),
  });
  const emit = (turnId, direction, message) => registry.observeExecEvent({
    sessionId: "child", turnId, direction, data: message.toBinary(),
  });
  await emit("first", "to_client", serverShellArgs("first-tool"));
  await emit("first", "from_client", clientBackgrounded(12345));
  await emit("second", "to_client", serverShellArgs("second-tool"));
  await emit("second", "from_client", new runtime.AgentClientMessage({ message: {
    case: "execClientMessage", value: { id: 7, message: {
      case: "shellStream", value: { event: { case: "exit", value: { code: 0 } } },
    } },
  } }));
  await registry.cancelSubtree(new Set(["child"]));
  assert.deepEqual(killed, [12345]);
});

test("disconnect cleanup terminates only the exact turn's shell and descendant", {
  skip: process.platform === "win32",
  timeout: 5000,
}, async () => {
  const registry = createBackgroundShellRegistry({ codecs: runtime });
  const shell = spawn("/bin/sh", ["-c", "sleep 30 & echo $!; wait"], { stdio: ["ignore", "pipe", "ignore"] });
  const otherTurn = spawn("sleep", ["30"], { stdio: "ignore" });
  const child = spawn("sleep", ["30"], { stdio: "ignore" });
  let descendantPid;
  try {
    descendantPid = await new Promise((resolve, reject) => {
      shell.once("error", reject);
      shell.stdout.once("data", (chunk) => resolve(Number(chunk.toString().trim())));
    });
    assert.ok(Number.isInteger(descendantPid) && descendantPid > 0);
    for (const [sessionId, turnId, pid] of [
      ["root", "older", otherTurn.pid],
      ["root", "detached", shell.pid],
      ["child", "detached", child.pid],
    ]) {
      for (const [direction, message] of [["to_client", serverShellArgs()], ["from_client", clientBackgrounded(pid)]]) {
        await registry.observeExecEvent({ sessionId, turnId, direction, data: message.toBinary() });
      }
    }

    await registry.cancelTurn("root", "detached");

    await waitForExit(shell.pid);
    await waitForExit(descendantPid);
    assert.equal(alive(otherTurn.pid), true, "other turn in the same session is not detached");
    assert.equal(alive(child.pid), true, "another session is not detached");
  } finally {
    shell.kill("SIGKILL");
    if (descendantPid && alive(descendantPid)) process.kill(descendantPid, "SIGKILL");
    otherTurn.kill("SIGKILL");
    child.kill("SIGKILL");
  }
});

test("terminal controls release the nested Exec id owner", async () => {
  for (const kind of ["streamClose", "throw"]) {
    let inspected = false;
    const registry = createBackgroundShellRegistry({
      codecs: runtime,
      inspect: async pid => { inspected = true; return { pid, start: "start", command: "sleep" }; },
    });
    await observe(registry, "child", false, "to_client", serverShellArgs());
    await observe(registry, "child", false, "from_client", new runtime.AgentClientMessage({ message: {
      case: "execClientControlMessage", value: { message: { case: kind, value: { id: 7 } } },
    } }));
    // A later result without a live owner must use its own transport ownership.
    await observe(registry, "child", true, "from_client", clientBackgrounded(12345));
    assert.equal(inspected, false, `${kind} must not retain a stale local owner`);
    await assert.rejects(registry.cancelSubtree(new Set(["child"])), { code: "remote-background-shell" });
  }
});
