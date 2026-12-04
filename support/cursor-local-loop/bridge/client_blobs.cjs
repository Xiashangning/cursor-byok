"use strict";

const { protocolError } = require("./protocol.cjs");

// The running loop uses serveRun's native KV. Its acknowledged bytes become
// part of the server's recovery snapshot only at a checkpoint boundary.
function createClientBlobStore(snapshotStore) {
  const snapshotBlobs = snapshotStore.getBlobStore();
  let current = null;
  let checkpointQueue = Promise.resolve();

  function active() {
    if (!current) throw protocolError("stale-request", "client KV is not bound to a turn");
    return current;
  }

  function remember(binding, id, bytes) {
    if (current !== binding) throw protocolError("stale-request", "client KV turn has ended");
    if (bytes !== undefined) {
      binding.accepted.set(Buffer.from(id).toString("hex"), {
        id: Buffer.from(id), bytes: Buffer.from(bytes),
      });
    }
  }

  const blobs = {
    async getBlob(ctx, id) {
      const binding = current;
      if (!binding) return snapshotBlobs.getBlob(ctx, id);
      const bytes = await binding.client.getBlob(ctx, id);
      remember(binding, id, bytes);
      return bytes;
    },
    async setBlob(ctx, id, bytes) {
      const binding = active();
      await binding.client.setBlob(ctx, id, bytes);
      remember(binding, id, bytes);
    },
    setBlobLocallyOnly(ctx, id, bytes) {
      return active().client.setBlobLocallyOnly(ctx, id, bytes);
    },
    flush(ctx) {
      return active().client.flush(ctx);
    },
  };

  function handleCheckpoint(ctx, checkpoint) {
    const binding = current;
    const accepted = new Map(binding?.accepted);
    const commit = async () => {
      for (const { id, bytes } of accepted.values()) {
        await snapshotBlobs.setBlob(ctx, id, bytes);
      }
      await snapshotStore.handleCheckpoint(ctx, checkpoint);
      for (const [key, value] of accepted) {
        if (binding.accepted.get(key) === value) binding.accepted.delete(key);
      }
    };
    const pending = checkpointQueue.then(commit, commit);
    checkpointQueue = pending;
    return pending;
  }

  const store = new Proxy(snapshotStore, {
    get(target, key) {
      if (key === "getBlobStore") return () => blobs;
      if (key === "handleCheckpoint") return handleCheckpoint;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });

  return Object.freeze({
    store,
    bind(client) {
      if (current) throw protocolError("protocol-error", "client KV is already bound");
      for (const method of ["getBlob", "setBlob", "setBlobLocallyOnly", "flush"]) {
        if (typeof client?.[method] !== "function") throw new TypeError(`client KV needs ${method}`);
      }
      const binding = { client, accepted: new Map() };
      current = binding;
      return () => {
        if (current === binding) current = null;
      };
    },
  });
}

module.exports = { createClientBlobStore };
