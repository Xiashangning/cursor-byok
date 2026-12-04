import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import runtime from "../../index.cjs";
import { createClientBlobStore } from "../client_blobs.cjs";

const ctx = runtime.createContext();
const bytes = Buffer.from(JSON.stringify({ role: "user", content: "client-owned" }));
const id = createHash("sha256").update(bytes).digest();
const checkpoint = () => new runtime.ConversationStateStructure({ rootPromptMessagesJson: [id] });

function fixture() {
  const snapshot = new runtime.InMemoryBlobStore();
  const client = new runtime.InMemoryBlobStore();
  const durable = runtime.createAgentSessionStore("test", snapshot, new runtime.ConversationStateStructure());
  const binding = createClientBlobStore(durable);
  return { snapshot, client, durable, binding, blobs: binding.store.getBlobStore() };
}

test("the native client is the only live read authority; idle reads use the committed snapshot", async () => {
  const f = fixture();
  await f.snapshot.setBlob(ctx, id, bytes);
  const release = f.binding.bind(f.client);
  assert.equal(await f.blobs.getBlob(ctx, id), undefined, "a client miss must not fall back to a second KV");
  release();
  assert.deepEqual(Buffer.from(await f.blobs.getBlob(ctx, id)), bytes);
  await assert.rejects(f.blobs.setBlob(ctx, id, bytes), { code: "stale-request" });
});

test("snapshot failure cannot fail an already accepted KV write and can retry its checkpoint", async () => {
  const f = fixture();
  const release = f.binding.bind(f.client);
  const write = f.snapshot.setBlob.bind(f.snapshot);
  f.snapshot.setBlob = async () => { throw new Error("snapshot disk full"); };
  await f.blobs.setBlob(ctx, id, bytes);
  assert.deepEqual(Buffer.from(await f.client.getBlob(ctx, id)), bytes);
  await assert.rejects(f.binding.store.handleCheckpoint(ctx, checkpoint()), /snapshot disk full/);
  assert.equal(f.durable.getConversationState().rootPromptMessagesJson.length, 0);
  f.snapshot.setBlob = write;
  await f.binding.store.handleCheckpoint(ctx, checkpoint());
  release();
  assert.deepEqual(Buffer.from(await f.snapshot.getBlob(ctx, id)), bytes);
  assert.deepEqual(f.durable.getConversationState().toBinary(), checkpoint().toBinary());
});

test("a late KV acknowledgement cannot enter a different turn's checkpoint", async () => {
  const f = fixture();
  const ack = Promise.withResolvers();
  f.client.setBlob = () => ack.promise;
  const release = f.binding.bind(f.client);
  const writing = f.blobs.setBlob(ctx, id, bytes);
  release();
  const next = new runtime.InMemoryBlobStore();
  const releaseNext = f.binding.bind(next);
  ack.resolve();
  await assert.rejects(writing, { code: "stale-request" });
  await f.binding.store.handleCheckpoint(ctx, new runtime.ConversationStateStructure());
  assert.equal(await f.snapshot.getBlob(ctx, id), undefined);
  assert.equal(await next.getBlob(ctx, id), undefined);
  releaseNext();
});
