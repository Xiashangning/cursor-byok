import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { createRequire } from "node:module";
import {
  CAPTURE,
  createRuntimeSource,
  findAnchor,
  initializerScope,
  resolveSource,
  resolveTarget,
  parseArgs,
  extract,
} from "./extract.mjs";
import * as serveRunPatch from "./patches/serve_run.mjs";
import * as debugModePatch from "./patches/debug_mode.mjs";
import * as noCursorGuidePatch from "./patches/no_cursor_guide.mjs";
import * as subagentsPatch from "./patches/subagents.mjs";

const require = createRequire(import.meta.url);
const capture = [{ exported: "answer", initializer: "init_answer", sourceSymbol: "answer" }];
const bundle = `#!/usr/bin/env node
function __esm(fn) { return fn; }
var answer;
var init_answer = __esm(() => { answer = 42; });
// ../agent-host/dist/local-loop.js
var stitch_exports={};
const mustNotSurvive = true;
void runDaemonProcess(process.argv.slice(2))
/*! Bundled license information:
fixture license
*/
`;

function loadRuntime(runtime) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-runtime-test-"));
  const filename = path.join(directory, "runtime.cjs");
  fs.writeFileSync(filename, runtime);
  return require(filename);
}

function syntheticBundle(brokenSymbol) {
  const groups = new Map();
  for (const [name, initializer, sourceSymbol] of CAPTURE) {
    const declaration =
      name === brokenSymbol ? `var Renamed_${sourceSymbol}=1;` : `var ${sourceSymbol}=1;`;
    if (!groups.has(initializer)) groups.set(initializer, []);
    groups.get(initializer).push(declaration);
  }
  let source = "function __esm(fn) { return fn; }\n";
  for (const [initializer, declarations] of groups) {
    source += `var ${initializer}=__esm(() => {${declarations.join("")}});\n`;
  }
  return `${source}var stitch_exports={};\nvoid runDaemonProcess(process.argv.slice(2))\n/*! Bundled license information:\nfixture license\n*/\n`;
}

test("extracts the executable closure and removes daemon startup", () => {
  const runtime = createRuntimeSource(bundle, capture);
  assert.ok(runtime.includes('capture("answer", init_answer, () => answer)'));
  assert.ok(!runtime.includes("mustNotSurvive"));
  assert.ok(!runtime.includes("void runDaemonProcess"));
  assert.equal(loadRuntime(runtime).answer, 42);
});

test("rejects missing or duplicated structural markers", () => {
  assert.throws(() => createRuntimeSource("// no markers\n", capture), /marker not found/);
  assert.throws(() => createRuntimeSource(`${bundle}\nvar stitch_exports={};`, capture), /not unique/);
});

test("does not silently extract a changed symbol shape", () => {
  const changed = bundle.replace("var answer;", "var renamedAnswer;").replace("answer = 42", "renamedAnswer = 42");
  const runtime = createRuntimeSource(changed, capture);
  assert.throws(() => loadRuntime(runtime), /answer is not defined/);
});

test("resolves a source anchor once and rejects duplicates or missing symbols", () => {
  const source = "function answer(){return 42}";
  const resolved = findAnchor(source, source, ["answer", "init_answer", "answer"]);
  assert.equal(resolved.anchor, "function answer(");
  assert.equal(resolved.anchorOffset, 0);
  assert.match(resolved.anchorContextSha256, /^[0-9a-f]{64}$/);
  assert.throws(
    () => findAnchor(`${source}\nfunction answer(){return 43}`, `${source}\nfunction answer(){return 43}`, ["answer", "init_answer", "answer"]),
    /ambiguous/,
  );
  assert.throws(() => findAnchor(source, source, ["answer", "init_answer", "missing"]), /missing/);
});

test("rejects an identifier rename that only changes the anchor prefix", () => {
  const source = "RenamedMapWritable=class{value(){return 1}}";
  assert.throws(
    () => findAnchor(source, source, ["MapWritable", "init_writable_iterable", "MapWritable"]),
    /missing/,
  );
});

test("rejects a symbol that moved out of its recorded initializer", () => {
  const source =
    "var init_one=__esm({one});\nvar init_two=__esm({Widget=class{value(){return 1}}});";
  assert.throws(
    () => findAnchor(source, initializerScope(source, "init_one"), ["Widget", "init_one", "Widget"]),
    /missing/,
  );
});

test("locates the initializer stanza and rejects an unknown initializer", () => {
  const source = "var init_one=__esm({one}) \nvar init_two=__esm({two})";
  assert.ok(initializerScope(source, "init_one").includes("one"));
  assert.throws(() => initializerScope(source, "init_three"), /not found/);
});

test("applies the runtime patches with exact anchors and fails on drift", () => {
  const source = [
    "function createManagedLocalAgentClient(options2){const toolAvailability=options2.hostContinuesGoals===true?{goalTools:true}:{};return toolAvailability;}",
    'parentRequestedModelName:wire.parentRequestedModelName===""?void 0:wire.parentRequestedModelName,models:modelsFromWire(wire)',
    'return{modelsBySlug,normalizeSlugAlias:slug=>config2.aliasToSlug.get(slug)??slug}',
    "async function*serveRun(services,requests,context2){",
    "const run=services.agentClient.run(ctx,conversationState,action,runRequest.modelDetails,listener,resources,blobStore,conversationActionManager,checkpointHandler,mcpToolsFromRequest(runRequest),runOptions).then(x=>x);",
    'case"clientHeartbeat":case"prewarmRequest":case void 0:break',
  ].join("\n");
  const patched = serveRunPatch.apply(source);
  assert.ok(patched.includes("options2.toolAvailability"));
  assert.ok(!patched.includes("options2.hostContinuesGoals!==false"));
  assert.ok(patched.includes('case"clientHeartbeat":case"prewarmRequest":case void 0:break'));
  assert.ok(patched.includes("description:wire.description"));
  assert.ok(patched.includes("description:config2.description"));
  assert.ok(patched.includes("services.agentClient.run(ctx,conversationState"));
  assert.ok(!patched.includes("services.hostedSessionRunner"));
  assert.throws(() => serveRunPatch.apply(source.replace("const toolAvailability=", "const availability=")), /not found/);
  assert.throws(
    () => serveRunPatch.apply(`${source}\n${source.split("\n")[0]}`),
    /not unique/,
  );
});

test("refreshes Debug context at the mode-change consumer with an exact anchor", () => {
  const source = "const modeReminder=stateHandler.generateModeChangeContent(this.config,requestContext,previousMode);";
  const patched = debugModePatch.apply(source);
  assert.ok(patched.includes("this.resourceAccessor.get(requestContextExecutorResource)"));
  assert.ok(patched.includes("requestContext.debugModeConfig=refreshed.result.value.requestContext.debugModeConfig"));
  assert.ok(patched.endsWith(source));
  assert.throws(() => debugModePatch.apply("const unrelated = true;"), /not found/);
  assert.throws(() => debugModePatch.apply(source + source), /not unique/);
});

test("records one subagent run state per parent tool call", () => {
  const source = [
    "includeBrowserUseSubagent:featureFlags?.enableBrowserSubagent??false,includeGrindSwarmSubagent:",
    'PAST_CONVERSATION_EXPLORER_PROMPT=`cloud`;PAST_CONVERSATION_EXPLORER_SUBAGENT_CONFIG=',
    "This subagent searches past cloud agent transcripts - the ONLY way to answer questions about agent history.",
    "}recordSubagentRunCompletion(completion){",
    "const persistClientSideSubagentState=({agentId,transcriptPath})=>{return};const finishClientSideTask=async taskResult2=>{",
    "result=await subagentExecutor.execute(ctx,new SubagentArgs({toolCallId:meta3.toolCallId,",
    "if(subagentIdToResume===void 0&&canResumeByAgentId){persistClientSideSubagentState({agentId:error63.agentId})}",
    "if(success2.backgroundReason===SubagentBackgroundReason.QUEUED_FOLLOW_UP){return await finishClientSideTask(new TaskResult({",
    "const isBackground=success2.backgroundReason!==SubagentBackgroundReason.UNSPECIFIED;const totalLoops=1;",
    "const isStreamClosed=isWritableIterableClosedError(error63);const errorMessage4=isStreamClosed?",
    'oldestPendingAdmittedAtMs("user");if(this.overduePendingSteerTimer',
    'const converted=this.injectionLedger?.retagQueuedUserInjectionsToNextTurn()??',
    'retagQueuedUserInjectionsToNextTurn(){const converted=[];',
    'entry.source!=="user"||entry.state.kind!=="queued"||entry.claimedBatchId!==void 0){continue}',
    'oldestPendingAdmittedAtMs(source){for(const id of this.order)',
    'entry.admittedAtMs!==void 0){return entry.admittedAtMs}',
    'const featureFlags={...metadata.featureFlags??MANAGED_LOCAL_FEATURE_FLAGS,...toolAvailability.connectScm===false?{enableConnectScm:false}:{},',
    'function shouldEnableJobCompletionNotifications(featureFlags){if(featureFlags?.glassMetaParentAgent===true){return true}',
    'const reminderParts=[];const reminderGenerator=subagentConfig?.systemReminder;',
    "const toolsAfterSubagentOverrides=subagentConfig!==void 0?applyToolsOverride(subagentConfig,originalTools,{...propsWithSubagentId,featureFlags},modelId):originalTools;",
    "return[...toolsAfterSubagentOverrides,...shouldInjectCommunicateUpdateTool",
    'DEFAULT_SUBAGENT_SYSTEM_REMINDER="You are running as a subagent under a parent agent. Do not spawn additional subagents unless requested by the user or by your instructions. Do not create Cursor Canvas files unless requested by the user or by your instructions.";',
    'const awaitGuidance=options2?.discourageAwait===true?" Do NOT await it; either continue with other work or end your turn.":"";',
    'Monitor backgrounded jobs as follows:\n- Never poll a task whose tool result says it was "manually backgrounded by the user".',
  ].join("\n");
  const patched = subagentsPatch.apply(source);
  assert.ok(patched.includes("recordSubagentRunState(parentToolCallId,subagentId,environment,status,details={}){"));
  assert.ok(patched.includes("new SubagentRunState({"));
  assert.ok(patched.includes("isTerminalSubagentRunStatus(existing.status)"));
  assert.ok(patched.includes("childFinishBarrier:true"));
  for (const status of ["RUNNING", "BACKGROUNDED", "SUCCESS", "ERROR", "ABORTED"]) {
    assert.ok(patched.includes(`SubagentRunStatus.${status}`), status);
  }
  assert.throws(() => subagentsPatch.apply(source.replace("recordSubagentRunCompletion(completion){", "recordCompletion(completion){")), /missing or ambiguous/);
  assert.throws(() => subagentsPatch.apply(`${source}\n${source.split("\n")[3]}`), /missing or ambiguous/);
  for (const [search, replacement] of [
    ["const featureFlags={...metadata.featureFlags??MANAGED_LOCAL_FEATURE_FLAGS,", "const flags={...metadata.featureFlags??MANAGED_LOCAL_FEATURE_FLAGS,"],
    ["function shouldEnableJobCompletionNotifications(featureFlags){", "function jobCompletionNotifications(featureFlags){"],
    ["const toolsAfterSubagentOverrides=subagentConfig!==void 0?", "const overrides=subagentConfig!==void 0?"],
    ["return[...toolsAfterSubagentOverrides", "return[...overrides"],
  ]) {
    assert.throws(() => subagentsPatch.apply(source.replace(search, replacement)), /missing or ambiguous/, search);
  }
});

test("stops advertising the Cursor Guide subagent type at every call site", () => {
  const source = [
    "buildSubagentConfigs({includeCursorGuideSubagent:true,includeCiInvestigatorSubagent:true})",
    "buildSubagentConfigs({includeCursorGuideSubagent:true})",
    "resolveManagedLocalSubagentConfig({includeCursorGuideSubagent:true})",
  ].join("\n");
  const patched = noCursorGuidePatch.apply(source);
  assert.ok(!patched.includes("includeCursorGuideSubagent:true"));
  assert.equal(patched.split("includeCursorGuideSubagent:false").length - 1, 3);
  assert.throws(() => noCursorGuidePatch.apply("const unrelated = true;"), /found 0/);
  assert.throws(() => noCursorGuidePatch.apply(`${source}\n${source}`), /found 6/);
});

test("rejects a target that does not match the host", () => {
  assert.throws(() => parseArgs(["--target", "bogus-target"]), /unsupported target/);
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-target-"));
  const appDir = path.join(root, "Contents/Resources/app");
  fs.mkdirSync(path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin"), { recursive: true });
  fs.writeFileSync(path.join(appDir, "package.json"), JSON.stringify({ version: "3.27.22" }));
  fs.writeFileSync(path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs"), "");
  try {
    assert.throws(
      () => extract({ app: root, out: path.join(root, "out"), target: "linux-x64", check: true, expectedVersion: "3.27.22" }),
      /cross-target extraction is not supported/,
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("fails extraction before writing when the bundle shape drifts", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-audit-"));
  const appDir = path.join(root, "resources/app");
  fs.mkdirSync(path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin"), {
    recursive: true,
  });
  fs.writeFileSync(path.join(appDir, "package.json"), JSON.stringify({ version: "3.27.22" }));
  fs.writeFileSync(
    path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs"),
    "var init_one=__esm({});\nvar stitch_exports={};\nvoid runDaemonProcess(process.argv.slice(2))\n",
  );
  const out = path.join(root, "out");
  try {
    assert.throws(
      () =>
        extract({
          app: root,
          out,
          check: false,
          target: resolveTarget(process.platform, process.arch),
          expectedVersion: "3.27.22",
        }),
      /initializer not found/,
    );
    assert.equal(fs.existsSync(out), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("fails extraction in the anchor audit without writing generated files", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-anchor-audit-"));
  const appDir = path.join(root, "resources/app");
  const binDir = path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin");
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(appDir, "package.json"), JSON.stringify({ version: "3.27.22" }));
  fs.writeFileSync(path.join(binDir, "daemon.cjs"), syntheticBundle("AgentClientHostAdapter"));
  const out = path.join(root, "out");
  try {
    assert.throws(
      () =>
        extract({
          app: root,
          out,
          check: false,
          target: resolveTarget(process.platform, process.arch),
          expectedVersion: "3.27.22",
        }),
      /source anchor is missing for AgentClientHostAdapter/,
    );
    assert.equal(fs.existsSync(out), false);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("resolves the three supported Cursor input layouts and rejects a wrong version", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-layouts-"));
  const layouts = [
    ["Contents/Resources/app", "macos-app"],
    ["resources/app", "unpacked-app"],
    ["usr/share/cursor/resources/app", "appimage"],
    [".", "resources-app"],
  ];
  try {
    for (const [relative, layout] of layouts) {
      const appDir = path.join(root, relative);
      fs.mkdirSync(path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin"), {
        recursive: true,
      });
      fs.writeFileSync(path.join(appDir, "package.json"), JSON.stringify({ version: "3.27.22", distro: "d" }));
      fs.writeFileSync(
        path.join(appDir, "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs"),
        "",
      );
      if (layout === "resources-app") continue;
      assert.equal(resolveSource(root, "3.27.22").sourceLayout, layout);
      fs.rmSync(appDir, { recursive: true, force: true });
    }
    assert.equal(resolveSource(root, "3.27.22").sourceLayout, "resources-app");
    assert.equal(resolveTarget("darwin", "arm64"), "darwin-arm64");
    assert.equal(resolveTarget("linux", "x64"), "linux-x64");
    assert.throws(() => resolveTarget("win32", "x64"), /unsupported extraction target/);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
