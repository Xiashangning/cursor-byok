"use strict";

const { execFile } = require("node:child_process");
const { promisify } = require("node:util");

const execFileAsync = promisify(execFile);

async function execute(command, args) {
  const { stdout } = await execFileAsync(command, args, { encoding: "utf8" });
  return stdout;
}

function parseIdentity(line) {
  const fields = line.trim().split(/\s+/);
  if (fields.length < 5) return null;
  return {
    start: fields.slice(0, 5).join(" "),
    command: fields.slice(5).join(" "),
  };
}

async function inspectProcess(pid) {
  let output;
  try {
    output = await execute("/bin/ps", ["-o", "lstart=,command=", "-p", String(pid)]);
  } catch (error) {
    if (error.code === 1) error.code = "ESRCH";
    throw error;
  }
  const identity = parseIdentity(output);
  if (!identity) {
    const error = new Error(`process ${pid} does not exist`);
    error.code = "ESRCH";
    throw error;
  }
  return { pid, ...identity };
}

async function descendantProcesses(pid) {
  const output = await execute("/bin/ps", ["-axo", "pid=,ppid=,lstart=,command="]);
  const children = new Map();
  const records = new Map();
  for (const line of output.split("\n")) {
    const fields = line.trim().split(/\s+/);
    if (fields.length < 7) continue;
    const process = { pid: Number(fields[0]), ppid: Number(fields[1]), ...parseIdentity(fields.slice(2).join(" ")) };
    if (!Number.isInteger(process.pid) || !Number.isInteger(process.ppid) || !process.start) continue;
    records.set(process.pid, process);
    const siblings = children.get(process.ppid) || [];
    siblings.push(process.pid);
    children.set(process.ppid, siblings);
  }
  const descendants = [];
  const visited = new Set();
  const visit = (parent) => {
    for (const child of children.get(parent) || []) {
      if (visited.has(child)) continue;
      visited.add(child);
      visit(child);
      const record = records.get(child);
      descendants.push({ pid: record.pid, start: record.start, command: record.command });
    }
  };
  visit(pid);
  return descendants;
}

function sameIdentity(left, right) {
  return left.start === right.start && left.command === right.command;
}

function identityMismatch(record) {
  const error = new Error(`background shell ${record.shellId} PID ${record.pid} changed identity; refusing to kill it`);
  error.code = "background-shell-identity-mismatch";
  return error;
}

function createBackgroundShellRegistry(options) {
  const codecs = options?.codecs;
  if (typeof codecs?.AgentClientMessage?.fromBinary !== "function" || typeof codecs?.AgentServerMessage?.fromBinary !== "function") {
    throw new TypeError("createBackgroundShellRegistry requires the real Exec codecs");
  }
  const inspect = options?.inspect ?? inspectProcess;
  const descendantsOf = options?.descendants ?? descendantProcesses;
  const kill = options?.kill ?? process.kill.bind(process);
  const log = options?.log;
  const pending = new Map();
  const shells = new Map();

  function execKey(owner, id) {
    return `${owner.sessionId}:${owner.turnId}:${id}`;
  }

  function shellKey(record) {
    return `${record.sessionId}:${record.turnId}:${record.toolCallId}:${record.shellId}`;
  }

  async function track(exec, owner, value) {
    const pid = value.pid;
    const shellId = Number.isInteger(value.shellId) ? value.shellId : -Math.max(1, exec.id);
    if (!Number.isInteger(pid) || pid <= 0 || !Number.isInteger(shellId) || shellId === 0) return;
    const record = {
      sessionId: owner.sessionId,
      turnId: owner.turnId,
      toolCallId: owner.toolCallId,
      remote: owner.remote === true,
      execKey: execKey(owner, exec.id),
      shellId,
      pid,
      command: value.command || owner.command || "",
      identity: null,
      identityError: null,
    };
    const key = shellKey(record);
    if (shells.has(key)) return;
    if (!record.remote) {
      try {
        record.identity = await inspect(pid);
      } catch (error) {
        if (error.code === "ESRCH") return;
        record.identityError = error;
      }
    }
    shells.set(key, record);
  }

  function ownerFor(event, exec) {
    const key = execKey(event, exec.id);
    const known = pending.get(key);
    if (known) return known;
    const toolCallId = exec.execId || String(exec.id);
    return {
      sessionId: event.sessionId,
      turnId: event.turnId,
      toolCallId,
      remote: event.remote === true,
      command: "",
    };
  }

  function observeServer(event) {
    const message = codecs.AgentServerMessage.fromBinary(event.data);
    if (message.message?.case !== "execServerMessage") return;
    const exec = message.message.value;
    if (!["shellArgs", "shellStreamArgs", "backgroundShellSpawnArgs"].includes(exec.message?.case)) return;
    const args = exec.message.value;
    pending.set(execKey(event, exec.id), {
      sessionId: event.sessionId,
      turnId: event.turnId,
      toolCallId: args.toolCallId || exec.execId || String(exec.id),
      remote: event.remote === true,
      command: args.command || "",
    });
  }

  async function observeClient(event) {
    const message = codecs.AgentClientMessage.fromBinary(event.data);
    if (message.message?.case === "execClientControlMessage") {
      const control = message.message.value;
      if (["streamClose", "throw"].includes(control.message?.case)) {
        pending.delete(execKey(event, control.message.value.id));
      }
      return event;
    }
    if (message.message?.case !== "execClientMessage") return event;
    const exec = message.message.value;
    const key = execKey(event, exec.id);
    if (exec.message?.case === "shellStream") {
      const shellEvent = exec.message.value.event;
      if (shellEvent?.case === "start" && Number.isInteger(shellEvent.value.pid) && shellEvent.value.pid > 0) {
        await track(exec, ownerFor(event, exec), {
          shellId: -Math.max(1, exec.id),
          pid: shellEvent.value.pid,
          command: shellEvent.value.command,
        });
      } else if (shellEvent?.case === "backgrounded") {
        await track(exec, ownerFor(event, exec), shellEvent.value);
      } else if (shellEvent?.case === "exit") {
        for (const [id, record] of shells) {
          if (record.execKey === key) shells.delete(id);
        }
        pending.delete(key);
      }
      return { ...event, data: Buffer.from(message.toBinary()) };
    }
    if (exec.message?.case === "shellResult") {
      const result = exec.message.value;
      const outcome = result.result;
      if (result.isBackground && ["success", "failure"].includes(outcome?.case)) {
        await track(exec, ownerFor(event, exec), {
          shellId: outcome.value.shellId,
          pid: outcome.value.pid ?? result.pid,
          command: outcome.value.command,
        });
      }
      pending.delete(key);
      return { ...event, data: Buffer.from(message.toBinary()) };
    }
    if (exec.message?.case === "backgroundShellSpawnResult") {
      const result = exec.message.value.result;
      if (result?.case === "success") await track(exec, ownerFor(event, exec), result.value);
      pending.delete(key);
    }
    return { ...event, data: Buffer.from(message.toBinary()) };
  }

  async function terminate(record) {
    if (record.remote) {
      const error = new Error(`cannot cancel remote background shell ${record.shellId} owned by ${record.sessionId}; no remote process killer is available`);
      error.code = "remote-background-shell";
      throw error;
    }
    if (record.identityError) {
      const error = new Error(`cannot verify background shell ${record.shellId} PID ${record.pid}: ${record.identityError.message}`);
      error.code = "background-shell-unverified";
      throw error;
    }
    let current;
    try {
      current = await inspect(record.pid);
    } catch (error) {
      if (error.code === "ESRCH") return;
      throw error;
    }
    if (!sameIdentity(current, record.identity)) throw identityMismatch(record);
    const descendants = await descendantsOf(record.pid);
    const verified = [];
    for (const candidate of [...descendants, current]) {
      let identity;
      try {
        identity = await inspect(candidate.pid);
      } catch (error) {
        if (error.code === "ESRCH") continue;
        throw error;
      }
      if (!sameIdentity(identity, candidate)) throw identityMismatch({ ...record, pid: candidate.pid });
      verified.push(identity);
    }
    for (const target of verified) {
      try {
        kill(target.pid, "SIGKILL");
      } catch (error) {
        if (error.code !== "ESRCH") throw error;
      }
    }
  }

  async function cancelMatching(matches) {
    const errors = [];
    for (const [key, record] of [...shells]) {
      if (!matches(record)) continue;
      try {
        await terminate(record);
        shells.delete(key);
      } catch (error) {
        log?.(`background shell ${record.shellId} cancellation failed: ${error.message}`);
        errors.push(error);
      }
    }
    if (errors.length > 0) throw errors[0];
  }

  return Object.freeze({
    async observeExecEvent(event) {
      if (event.direction === "to_client") await observeServer(event);
      else if (event.direction === "from_client") await observeClient(event);
    },

    cancelSubtree(sessionIds) {
      return cancelMatching((record) => sessionIds.has(record.sessionId));
    },

    cancelTurn(sessionId, turnId) {
      return cancelMatching((record) => record.sessionId === sessionId && record.turnId === turnId);
    },
  });
}

module.exports = Object.freeze({ createBackgroundShellRegistry });
