import assert from "node:assert/strict";
import test from "node:test";
import { moveModelHash } from "../src/features/models/modelOrder.ts";

test("keyboard reorder moves a model without changing group membership", () => {
  const hashes = ["a", "b", "c"];
  assert.deepEqual(moveModelHash(hashes, 0, 1), ["b", "a", "c"]);
  assert.deepEqual(moveModelHash(hashes, 1, 2), ["a", "c", "b"]);
  assert.deepEqual(hashes, ["a", "b", "c"], "the store snapshot is not mutated");
});

test("keyboard reorder clamps Home, End, and grid arrow destinations", () => {
  assert.deepEqual(moveModelHash(["a", "b", "c"], 2, 0), ["c", "a", "b"]);
  assert.deepEqual(moveModelHash(["a", "b", "c"], 0, 2), ["b", "c", "a"]);
  assert.deepEqual(moveModelHash(["a", "b"], 0, -1), ["a", "b"]);
  assert.deepEqual(moveModelHash(["a", "b"], 1, 2), ["a", "b"]);
});
