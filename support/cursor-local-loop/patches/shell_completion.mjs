// These functions are inserted into the extracted agent loop, where the client
// read executor, checkpoint types and interaction listener are available.
export const id = "runtime.early-shell-completion.v1";

function terminalStatusFromHeader(content) {
  const header = content.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
  return header?.[1].match(/^status:\s*(succeeded|failed|aborted)\s*$/m)?.[1];
}
function terminalExitFromSnapshot(header, footerContent) {
  const status = terminalStatusFromHeader(header);
  const footer = ("\n" + footerContent).match(/\r?\n---\r?\n(?:exit_code:\s*(-?\d+|unknown)|error:\s*([^\r\n]*))\r?\n(?:elapsed_ms:\s*\d+\r?\n)?ended_at:\s*([^\r\n]+)\r?\n---\r?\n?$/);
  const exitCode = footer?.[1] !== undefined && footer[1] !== "unknown" ? Number(footer[1]) : undefined;
  if (status === "aborted") {
    return { status: "aborted", exitCode };
  }
  if (status === void 0 || footer === null) return void 0;
  return { status, exitCode, endedAt: footer[3] };
}

async function readTerminalPart(ctx, resourceAccessor, candidate, offset, limit) {
  const result = await resourceAccessor.get(readExecutorResource).execute(ctx, new ReadArgs({
    path: candidate.path, toolCallId: candidate.toolCallId, offset, limit,
  }), {
    execId: generateSeededUuid("background-terminal-" + candidate.toolCallId + "-" + backgroundTerminalReadSequence++),
    ...(candidate.machineId !== void 0 ? {machineId: candidate.machineId} : {}),
  });
  if (result.result.case === "fileNotFound") return {exists: false};
  if (result.result.case !== "success") return {exists: true};
  const success = result.result.value;
  const content = success.output.case === "content" ? success.output.value :
    success.output.case === "data" ? Buffer.from(success.output.value).toString("utf8") : "";
  return {exists: true, content, totalLines: success.totalLines, incomplete: success.truncated || success.rangeApplied !== true};
}
async function readTerminalSnapshot(ctx, resourceAccessor, candidate) {
  const header = await readTerminalPart(ctx, resourceAccessor, candidate, 1, 9);
  if (!header.content || header.incomplete) return {exists: header.exists};
  const headerMatch = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(header.content);
  const bodyLine = headerMatch ? headerMatch[0].split("\n").length : undefined;
  if (!terminalStatusFromHeader(header.content)) return {...header, bodyLine};
  const footer = await readTerminalPart(ctx, resourceAccessor, candidate, -6, 6);
  if (footer.content === undefined || footer.incomplete) return {...header, bodyLine, exists: footer.exists};
  return {...header, bodyLine, footer: footer.content};
}

function probeShellProgress(candidate) {
  if (!candidate.watch || candidate.progressDegraded || candidate.observer) return;
  try {
    init_background_shell2();
    candidate.events = [];
    candidate.outputLength = 0;
    candidate.observer = new ShellOutputNotificationObserver({
      shellId: candidate.shellId, toolCallId: candidate.toolCallId,
      config: candidate.watch, outputPath: candidate.path,
      registry: { enqueue: ({payload}) => candidate.events.push({
        payload, lastOccurrence: candidate.observer?.matchedOccurrences,
        limit: /^Notification limit reached \(\d+\)$/.test(payload.title ?? ""),
      }) },
    });
  } catch {
    candidate.progressDegraded = true;
  }
}
function stripTerminalFooter(content) {
  const footer = /\r?\n---\r?\n(?:exit_code:\s*(?:-?\d+|unknown)|error:\s*[^\r\n]*)\r?\n(?:elapsed_ms:\s*\d+\r?\n)?ended_at:\s*[^\r\n]+\r?\n---\r?\n?$/.exec(content);
  return footer ? content.slice(0, footer.index) : content;
}
async function readTerminalProgress(ctx, resourceAccessor, candidate, bodyLine) {
  probeShellProgress(candidate);
  if (!candidate.observer || candidate.progressDegraded || bodyLine === undefined) return [];
  const chunks = [];
  for (let line = bodyLine; ; line += 200) {
    const page = await readTerminalPart(ctx, resourceAccessor, candidate, line, 200);
    if (!page.exists) return [];
    if (page.content === undefined || page.incomplete) {
      return [];
    }
    if (page.content.length > 0) chunks.push(page.content);
    if (!Number.isSafeInteger(page.totalLines)) {
      return [];
    }
    if (line + 200 > page.totalLines) break;
  }
  const body = stripTerminalFooter(chunks.join("\n"));
  if (body.length < candidate.outputLength) return [];
  if (body.includes("[stdin]")) {
    candidate.progressDegraded = true;
    return [];
  }
  const delta = body.slice(candidate.outputLength);
  candidate.outputLength = body.length;
  if (delta.includes("truncated by cursor:")) {
    candidate.progressDegraded = true;
    return [];
  }
  if (delta.length > 0) candidate.observer.observe(delta);
  return candidate.events.splice(0);
}

function earlyShellCompletionKey(completion) {
  return JSON.stringify([completion.kind, completion.reason, completion.taskId, completion.toolCallId ?? "",
    completion.status, completion.title ?? "", completion.detail ?? "", completion.outputPath ?? ""]);
}
function shellProgressSequence(completion) {
  const match = /^(\d+):task_progress:(\d+)$/.exec(completion.taskId ?? "");
  return match ? { shellId: match[1], sequence: Number(match[2]) } : undefined;
}
function isShellLimitCompletion(completion) {
  return /^Notification limit reached \(\d+\)$/.test(completion.title ?? "") &&
    completion.detail?.includes("has reached the notification limit");
}
function earlyShellCompletionReceiptId(completion) {
  if (completion.kind !== BackgroundTaskKind.SHELL) return;
  if (completion.reason === BackgroundTaskCompletionReason.TASK_FINISHED) {
    return JSON.stringify(["shell-finished", completion.taskId, completion.toolCallId]);
  }
  if (completion.reason === BackgroundTaskCompletionReason.TASK_PROGRESS && isShellLimitCompletion(completion)) {
    const shell = shellProgressSequence(completion);
    return shell && JSON.stringify(["shell-limit", shell.shellId, completion.toolCallId]);
  }
}
function earlyShellProgressReceiptId(candidate, event) {
  if (event.limit) return JSON.stringify(["shell-limit", String(candidate.shellId), candidate.toolCallId]);
  const count = event.lastOccurrence ?? Number(/ This is occurrence number (\d+)\./.exec(event.payload.detail ?? "")?.[1]);
  return count ? JSON.stringify(["shell-progress", String(candidate.shellId), candidate.toolCallId, count]) : undefined;
}
function earlyShellProgressCovered(completion, delivered) {
  const shell = shellProgressSequence(completion);
  if (!shell || !completion.toolCallId) return false;
  if (isShellLimitCompletion(completion)) {
    return delivered.has(JSON.stringify(["shell-limit", shell.shellId, completion.toolCallId]));
  }
  const key = n => JSON.stringify(["shell-progress-count", shell.shellId, completion.toolCallId, n]);
  const single = / This is occurrence number (\d+)\./.exec(completion.detail ?? "");
  const batch = / (\d+) more times since the previous notification\./.exec(completion.detail ?? "");
  let count;
  if (single) count = Number(single[1]);
  else if (batch) {
    const previous = shellProgressCounts.get(key(shell.sequence - 1));
    if (previous === undefined) return false;
    count = previous + Number(batch[1]);
  }
  if (!count) return false;
  shellProgressCounts.set(key(shell.sequence), count);
  const prefix = JSON.stringify(["shell-progress", shell.shellId, completion.toolCallId]).slice(0, -1) + ",";
  return [...delivered].some(receipt => {
    if (!receipt.startsWith(prefix)) return false;
    const suffix = receipt.slice(prefix.length);
    return /^\d+\]$/.test(suffix) && Number(suffix.slice(0, -1)) >= count;
  });
}
function recheckEarlyShellCompletionReceipts(completions, state) {
  const delivered = new Set(state.recentUserMessageIds ?? []);
  for (const completion of completions) {
    const receipt = earlyShellCompletionReceiptId(completion);
    if ((receipt !== undefined && delivered.has(receipt)) ||
        (completion.kind === BackgroundTaskKind.SHELL && completion.reason === BackgroundTaskCompletionReason.TASK_PROGRESS &&
          earlyShellProgressCovered(completion, delivered))) {
      completion.recordOnly = true;
    }
  }
}
function earlyShellProgress(candidate, event) {
  return new BackgroundTaskCompletion({
    taskId: event.payload.taskId, toolCallId: event.payload.toolCallId ?? candidate.toolCallId,
    kind: BackgroundTaskKind.SHELL, reason: BackgroundTaskCompletionReason.TASK_PROGRESS,
    status: BackgroundTaskStatus.SUCCESS, title: event.payload.title, detail: event.payload.detail,
    outputPath: event.payload.outputPath ?? candidate.path,
  });
}
function earlyShellCompletion(candidate, exit) {
  const aborted = exit.status === "aborted";
  return new BackgroundTaskCompletion({
    taskId: String(candidate.shellId), toolCallId: candidate.toolCallId,
    kind: BackgroundTaskKind.SHELL, reason: BackgroundTaskCompletionReason.TASK_FINISHED,
    status: aborted ? BackgroundTaskStatus.ABORTED :
      exit.exitCode === 0 ? BackgroundTaskStatus.SUCCESS : BackgroundTaskStatus.ERROR,
    title: candidate.title,
    ...!aborted && exit.exitCode !== undefined && exit.exitCode !== 0 ?
      {detail: `exit_code=${exit.exitCode}`} : {},
    outputPath: candidate.path,
  });
}

async function deliverFinishedShells(ctx, pending, stepRefs, turn, state, prompt, request, mcpTools, handler, onStateUpdate) {
  for (const ref of stepRefs) {
    const step = await ref.get(ctx);
    if (step.message.case !== "toolCall") continue;
    const { tool, toolCallId } = step.message.value;
    if (tool.case !== "shellToolCall" || !toolCallId) continue;
    const shell = fromRedactedToolCall(step.message.value, PrivacyCapability.UNSAFE_ALWAYS_ALLOWED).tool.value;
    const result = shell.result;
    const shellId = result?.result?.value?.shellId;
    if (!Number.isSafeInteger(shellId) || shellId <= 0) continue;
    const folder = result.terminalsFolder || request.env?.terminalsFolder;
    const path = result.result.value.outputLocation?.path || (folder && normalizePathJoin(folder, shellId + ".txt"));
    if (path) pending.set(toolCallId, { shellId, pid: result.result.value.pid ?? result.pid, path, toolCallId,
      title: shell.args?.description || shell.args?.command, machineId: shell.args?.machineId,
      watch: shell.args?.outputNotification, progressDegraded: false });
  }

  const completions = [];
  const receiptIds = new Map();
  const finished = [];
  for (const [toolCallId, candidate] of pending) {
    const now = performance.now();
    if (now < (candidate.nextCheckAt ?? 0)) continue;
    const {shellId} = candidate;
    let snapshot;
    try {
      snapshot = await readTerminalSnapshot(ctx, handler.resourceAccessor, candidate);
    } catch (error) {
      ctx.signal.throwIfAborted();
      logger53.warn(ctx, "Background terminal read failed", { shellId });
      continue;
    }
    ctx.signal.throwIfAborted();
    if (!snapshot.content) {
      candidate.nextCheckAt = now + 5_000;
      continue;
    }
    const header = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(snapshot.content)?.[1];
    if (!header) {
      candidate.nextCheckAt = now + 5_000;
      continue;
    }
    if (candidate.pid && Number(/^pid: (\d+)\r?$/m.exec(header)?.[1]) !== candidate.pid) {
      candidate.nextCheckAt = now + 5_000;
      continue;
    }

    let progress = [];
    let progressFailed = false;
    try {
      progress = await readTerminalProgress(ctx, handler.resourceAccessor, candidate, snapshot.bodyLine);
    } catch (error) {
      ctx.signal.throwIfAborted();
      logger53.warn(ctx, "Background terminal progress read failed", { shellId });
      progressFailed = true;
    }
    if (!progressFailed) candidate.nextCheckAt = now + 5_000;
    const exit = terminalExitFromSnapshot(snapshot.content, snapshot.footer ?? "");
    const status = terminalStatusFromHeader(snapshot.content);
    if ((exit || status) && candidate.observer) candidate.observer.finish();
    if ((exit || status) && candidate.events) progress = progress.concat(candidate.events.splice(0));
    for (const event of progress) {
      const completion = earlyShellProgress(candidate, event);
      completions.push(completion);
      receiptIds.set(earlyShellCompletionKey(completion), earlyShellProgressReceiptId(candidate, event));
    }
    if (!exit) continue;
    const completion = earlyShellCompletion(candidate, exit);
    completions.push(completion);
    receiptIds.set(earlyShellCompletionKey(completion), earlyShellCompletionReceiptId(completion));
    finished.push(toolCallId);
  }
  if (completions.length === 0) return turn;

  const completionHandler = new BackgroundTaskCompletionActionHandler(handler.config, handler.resourceAccessor,
    handler.interactionListener, handler.summarizationHandler, handler.conversationActionReceiver, handler.orchestrator);
  const action = toRedactedBackgroundTaskCompletionAction({ completions, requestContext: request }, state.getPrivacyMode());
  const followup = await completionHandler.prepareFollowupTurn(ctx, action, prompt, state, mcpTools, onStateUpdate, receiptIds);
  for (const toolCallId of finished) pending.delete(toolCallId);
  if (followup.kind === "ready") turn = followup.latestTurn;
  await onStateUpdate(ctx, followup.state ?? await state.computeNewStructure(ctx));
  return turn;
}

export function apply(source) {
  function insert(anchor, replacement) {
    if (source.split(anchor).length !== 2) throw new Error("shell completion patch anchor mismatch: " + anchor);
    source = source.replace(anchor, () => replacement);
  }
  const start = "let totalToolCallsInTurn=0;";
  insert(start, start + "const pendingShells=new Map();");
  const backgroundSpawn = "const backgroundArgs=new BackgroundShellSpawnArgs({command:options2.command,workingDirectory:options2.workingDirectory,toolCallId:options2.toolCallId,";
  insert(backgroundSpawn, backgroundSpawn + "suppressStdinLogging:true,");
  const sessionSpawn = "new BackgroundShellSpawnArgs({command:args.command,workingDirectory:args.workingDirectory,toolCallId:`demo-shell-${crypto.randomUUID()}`,enableWriteShellStdinTool:true})";
  insert(sessionSpawn, sessionSpawn.replace("enableWriteShellStdinTool:true}", "enableWriteShellStdinTool:true,suppressStdinLogging:true}"));
  insert("suppressStdinLogging:args.suppressStdinLogging", "suppressStdinLogging:true");
  const managedFlags = "longRunningJobs:true,nalLoopDetection:true,outputNotificationLimit:1e3,";
  insert(managedFlags, managedFlags.replace("outputNotificationLimit:1e3", "outputNotificationLimit:100"));
  const compactCommandGuidance = 'jsx("li",{children:"Run independent commands as parallel Shell calls. Chain dependent commands with `&&`."})';
  insert(compactCommandGuidance, 'jsx("li",{children:"Run independent commands as parallel Shell calls. Chain dependent commands with `&&`. Prefer running one command per call for better readability."}),jsx("li",{children:"The shell is stateful - cwd & env vars persist for subsequent calls. Use the `working_directory` parameter to run commands in different directories rather than using `cd ... &&`."}),jsx("li",{children:"Always quote paths that contain spaces."})');
  const before = "const readPathsBefore=new Set(stateHandler.readPaths);const{";
  insert(before, "const shellStepOffset=turn.steps.length;" + before);
  const queuedTurn = "if(!isLastIteration){const modeBeforeQueuedTurns=stateHandler.mode;";
  // A steer can replace the turn before this boundary; retain the tool steps
  // that backgrounded the shell so registration does not lose the old turn.
  insert(queuedTurn, "const shellSteps=turn.steps.slice(shellStepOffset);" + queuedTurn);
  const end = "if(!hasEnded){this.responseComparisonCandidate=void 0}";
  insert(end, "if(!hasEnded&&hasToolCall&&!ctx.signal.aborted){turn=await deliverFinishedShells(ctx,pendingShells,shellSteps,turn,stateHandler,rootPromptExecutor,requestContext,currentMcpTools,this,onStateUpdate)}" + end);
  const prepare = "async prepareFollowupTurn(ctx,action,rootPromptExecutor,stateHandler,mcpTools,onStateUpdate){const completionAction=fromRedactedBackgroundTaskCompletionAction(action,PrivacyCapability.UNSAFE_ALWAYS_ALLOWED);";
  insert(prepare, "async prepareFollowupTurn(ctx,action,rootPromptExecutor,stateHandler,mcpTools,onStateUpdate,earlyReceiptIds){const completionAction=fromRedactedBackgroundTaskCompletionAction(action,PrivacyCapability.UNSAFE_ALWAYS_ALLOWED);recheckEarlyShellCompletionReceipts(completionAction.completions,stateHandler);");
  const messageId = "const messageId=(0,import_node_crypto13.randomUUID)();";
  insert(messageId, "const messageId=earlyReceiptIds?.get(earlyShellCompletionKey(completion))??(0,import_node_crypto13.randomUUID)();");
  const helper = "function isShellOutputCompletion(";
  insert(helper, [terminalStatusFromHeader, terminalExitFromSnapshot, readTerminalPart, readTerminalSnapshot,
    probeShellProgress, stripTerminalFooter, readTerminalProgress,
    earlyShellCompletionKey, shellProgressSequence, isShellLimitCompletion,
    earlyShellCompletionReceiptId, earlyShellProgressReceiptId, earlyShellProgressCovered,
    recheckEarlyShellCompletionReceipts, earlyShellCompletion, earlyShellProgress, deliverFinishedShells].map(fn => fn.toString()).join("\n") +
    "\nlet backgroundTerminalReadSequence = 0;\nconst shellProgressCounts = new Map();\n\n" + helper);
  return source;
}
