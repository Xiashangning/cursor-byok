"use strict";

const { protocolError } = require("./protocol.cjs");

function createSubagentRegistry() {
  const sessions = new Map();
  const toolCalls = new Map();

  function rootFor(sessionId, parent) {
    if (!parent) return sessionId;
    const known = sessions.get(parent.parentSessionId)?.rootSessionId;
    if (known !== undefined && parent.explicitRoot !== null && parent.explicitRoot !== known) {
      throw protocolError(
        "conversation-identity-inconsistent",
        `child session ${sessionId} names root ${parent.explicitRoot} but its parent belongs to root ${known}`,
        { retry: "never" },
      );
    }
    return parent.explicitRoot ?? known ?? parent.parentSessionId;
  }

  function register(sessionId, parent, rootSessionId) {
    const existing = sessions.get(sessionId);
    if (existing) {
      if (
        existing.parentSessionId !== (parent?.parentSessionId ?? null) ||
        existing.rootSessionId !== rootSessionId
      ) {
        throw protocolError(
          "conversation-identity-inconsistent",
          `session ${sessionId} is already registered with different lineage`,
          { retry: "never" },
        );
      }
    }
    if (parent) {
      const owner = toolCalls.get(parent.parentToolCallId);
      if (owner !== undefined && owner !== sessionId) {
        throw protocolError(
          "conversation-identity-inconsistent",
          `parent tool call ${parent.parentToolCallId} already belongs to session ${owner}`,
          { retry: "never" },
        );
      }
    }
    // A resumed Task has a fresh tool call, but the child's parent and root
    // stay fixed. Retain all call aliases so native Stop can target either card.
    if (existing) {
      if (parent) toolCalls.set(parent.parentToolCallId, sessionId);
      return existing;
    }
    const relation = {
      sessionId,
      parentSessionId: parent?.parentSessionId ?? null,
      parentToolCallId: parent?.parentToolCallId ?? null,
      rootSessionId,
    };
    sessions.set(sessionId, relation);
    if (parent) toolCalls.set(parent.parentToolCallId, sessionId);
    return relation;
  }

  function resolve(target) {
    if (typeof target !== "string" || target.trim().length === 0) return null;
    const value = target.trim();
    if (sessions.has(value)) return value;
    return toolCalls.get(value) ?? null;
  }

  function subtree(sessionId) {
    const descendants = new Set([sessionId]);
    for (const [candidate, relation] of sessions) {
      if (candidate !== sessionId && descendants.has(relation.parentSessionId)) {
        descendants.add(candidate);
      }
    }
    return descendants;
  }

  return Object.freeze({
    rootFor,
    register,
    resolve,
    subtree,
    sessionIds: () => new Set(sessions.keys()),
    get: (sessionId) => sessions.get(sessionId) ?? null,
    clear() {
      sessions.clear();
      toolCalls.clear();
    },
  });
}

module.exports = Object.freeze({ createSubagentRegistry });
