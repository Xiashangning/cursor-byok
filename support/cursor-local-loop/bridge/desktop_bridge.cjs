"use strict";

const fs = require("node:fs/promises");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");

function request(discovery, body, signal) {
  return new Promise((resolve, reject) => {
    const data = JSON.stringify(body);
    const req = http.request({
      socketPath: discovery.socketPath,
      path: "/",
      method: "POST",
      signal,
      timeout: 5_000,
      agent: false,
      headers: {
        authorization: `Bearer ${discovery.token}`,
        "content-type": "application/json",
        "content-length": Buffer.byteLength(data),
      },
    }, (response) => {
      const chunks = [];
      let size = 0;
      response.on("data", (chunk) => {
        size += chunk.length;
        if (size > 1024 * 1024) req.destroy(new Error("desktop_bridge_response_too_large"));
        else chunks.push(chunk);
      });
      response.on("error", reject);
      response.on("end", () => {
        if (response.statusCode !== 200) return reject(new Error(`desktop_bridge_http_${response.statusCode}`));
        try { resolve(JSON.parse(Buffer.concat(chunks).toString("utf8"))); }
        catch { reject(new Error("desktop_bridge_invalid_response")); }
      });
    });
    req.on("error", () => reject(new Error("desktop_bridge_unavailable: native desktop request failed")));
    req.on("timeout", () => req.destroy(new Error("desktop_bridge_timeout")));
    req.end(data);
  });
}

function createDesktopBridgeClient({ discoveryDir = process.env.CURSOR_DESKTOP_BRIDGE_DIR || path.join(os.homedir(), ".cursor", "desktop-bridge") } = {}) {
  async function discover() {
    let files;
    try { files = await fs.readdir(discoveryDir); }
    catch { throw new Error("desktop_bridge_disabled: enable Allow CLI to access desktop agents in Cursor Settings > Beta, then restart Cursor"); }
    const entries = [];
    for (const file of files.filter((name) => name.endsWith(".json"))) {
      let entry;
      try {
        const filename = path.join(discoveryDir, file);
        const stat = await fs.stat(filename);
        if (stat.size > 16 * 1024 || (process.platform !== "win32" && (stat.mode & 0o077) !== 0)) continue;
        entry = JSON.parse(await fs.readFile(filename, "utf8"));
        if (entry.protocolVersion !== 1 || !Number.isSafeInteger(entry.pid) || entry.pid <= 0 ||
            typeof entry.socketPath !== "string" || !entry.socketPath || !/^[a-f0-9]{64}$/.test(entry.token)) continue;
        process.kill(entry.pid, 0);
      } catch { continue; }
      entries.push(entry);
    }
    if (!entries.length) throw new Error("desktop_bridge_disabled: no running Cursor Desktop Bridge was found");
    return entries;
  }

  return Object.freeze({
    async sendMessage({ agentId, message, signal }) {
      if (typeof agentId !== "string" || !agentId || typeof message !== "string" || !message.trim() || Buffer.byteLength(message) > 256 * 1024) {
        throw new Error("desktop_bridge_invalid_message");
      }
      const entries = await discover();
      const listed = await Promise.allSettled(entries.map(async (entry) => ({
        entry,
        threads: (await request(entry, { type: "listThreads" }, signal)).threads,
      })));
      const matches = listed.flatMap((result) => result.status === "fulfilled" && Array.isArray(result.value.threads)
        ? result.value.threads.filter((thread) => thread.id === agentId).map((thread) => ({ entry: result.value.entry, thread }))
        : []);
      if (matches.length !== 1 || matches[0].thread.source !== "local" || matches[0].thread.status !== "running") {
        throw new Error("desktop_bridge_target: expected exactly one running local child in Cursor");
      }
      const result = await request(matches[0].entry, { type: "sendMessage", threadId: agentId, text: message, force: false }, signal);
      if (result.status !== "queued" || result.threadId !== agentId) {
        throw new Error("desktop_bridge_not_queued: the child stopped accepting in-run messages; delivery was not retried");
      }
    },
  });
}

module.exports = Object.freeze({ createDesktopBridgeClient });
