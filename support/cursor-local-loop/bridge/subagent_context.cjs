"use strict";

async function prepareSubagentAction({ runtime, ctx, kind, action, resources }) {
  if (kind !== "bugbot" || action?.action?.case !== "userMessageAction") return action;
  const text = action.action.value.userMessage?.text;
  if (typeof text !== "string") throw new Error("Bugbot requires a review request");
  const repository = /^Full Repository Path:\s*(.+)$/m.exec(text)?.[1].trim();
  const mode = /^Diff:\s*(branch changes|uncommitted changes|natural language)\s*$/m.exec(text)?.[1];
  if (!repository || !mode) throw new Error("Bugbot requires Full Repository Path and Diff: branch changes, uncommitted changes or natural language");
  if (mode === "natural language") return action;
  const branch = mode === "branch changes";
  const result = await resources.get(runtime.gitDiffExecutorResource).execute(ctx, new runtime.GetDiffRequest({
    cwd: repository,
    baseRef: branch ? "" : "HEAD",
    ref: branch ? "HEAD" : "",
    mergeBase: branch,
    outputFormat: 3,
    unifiedContextLines: 5,
    includeSpaceChanges: true,
    maxUntrackedFiles: branch ? 0 : 1000,
    maxResponseBytes: 4 * 1024 * 1024,
  }));
  if (!result.diff) throw new Error("Client Git diff returned no diff result");
  const prepared = action.clone();
  prepared.action.value.userMessage.text = `${text}\n\nThe native client computed the requested Git diff below. Each file has from/to paths and unified diff chunks. Review only introduced bugs; use read-only tools for surrounding context. Report findings with file paths, line numbers and concrete impact; say explicitly if there are no findings.\n<review_diff>\n${JSON.stringify(result.diff.toJson())}\n</review_diff>`;
  return prepared;
}

// The hosted generation is already active here, so native Stop also cancels
// diff preparation through the same context and client resource lease.
function addSubagentContext(client, runtime) {
  const run = client.run.bind(client);
  client.run = async (ctx, state, action, modelDetails, listener, resources,
    blobStore, actionManager, checkpointHandler, mcpTools, runOptions) => {
    const prepared = await prepareSubagentAction({
      runtime, ctx, kind: runOptions?.subagentTypeName, action, resources,
    });
    return run(ctx, state, prepared, modelDetails, listener, resources,
      blobStore, actionManager, checkpointHandler, mcpTools, runOptions);
  };
  return client;
}

module.exports = { prepareSubagentAction, addSubagentContext };
