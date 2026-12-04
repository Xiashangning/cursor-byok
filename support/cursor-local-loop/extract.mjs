#!/usr/bin/env node
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import * as serveRunPatch from "./patches/serve_run.mjs";
import * as shellCompletionPatch from "./patches/shell_completion.mjs";
import * as debugModePatch from "./patches/debug_mode.mjs";
import * as subagentsPatch from "./patches/subagents.mjs";
import * as noCursorGuidePatch from "./patches/no_cursor_guide.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_APP = "/Applications/Cursor.app";
const DEFAULT_OUT = path.join(HERE, "generated");
const EXPECTED_VERSION = "3.27.22";
const BUNDLE_RELATIVE = "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs";
const PACKAGE_RELATIVE = "package.json";
const EXEC_MODULES_RELATIVE = "extensions/cursor-agent-exec/dist/node_modules";
const CUT_MARKER = "var stitch_exports={};";
const DAEMON_ENTRY = "void runDaemonProcess(process.argv.slice(2))";
const LICENSE_MARKER = "/*! Bundled license information:";
const WORKERS = ["diff-patch-worker.js", "diff-worker.js", "pdf-worker.js", "worker.js"];
const EXTERNAL_PACKAGES = ["tree-sitter", "tree-sitter-bash", "node-gyp-build"];
const SOURCE_PATCHES = [
  { path: "patches/subagents.mjs", module: subagentsPatch },
  { path: "patches/serve_run.mjs", module: serveRunPatch },
  { path: "patches/shell_completion.mjs", module: shellCompletionPatch },
  { path: "patches/debug_mode.mjs", module: debugModePatch },
  { path: "patches/no_cursor_guide.mjs", module: noCursorGuidePatch },
];

const APP_LAYOUTS = [
  { sourceLayout: "macos-app", relative: "Contents/Resources/app" },
  { sourceLayout: "unpacked-app", relative: "resources/app" },
  { sourceLayout: "appimage", relative: "usr/share/cursor/resources/app" },
  { sourceLayout: "resources-app", relative: "." },
];

const TARGETS = {
  "darwin:arm64": "darwin-arm64",
  "darwin:x64": "darwin-x64",
  "linux:x64": "linux-x64",
  "linux:arm64": "linux-arm64",
};
const VALID_TARGETS = new Set(Object.values(TARGETS));
const TOP_LEVEL = new Set([
  "createManagedLocalAgentClient",
  "AnysphereAgent",
  "createHostedSession",
  "runSession",
  "runTurn",
  "createAgentHost",
  "createDefaultModelDetails",
  "createAgentSessionStore",
  "createDaemonSessionStorage",
  "createResources",
  "InMemoryBlobStore",
  "createContext",
  "serveRun",
  "createWritableIterable",
  "RequestedModel",
  "TtftBreakdown",
  "jsonSchema",
  "createStringResult",
  "finalizeToolSet",
]);

// The original bundle symbols, not reimplementations. Each initializer makes
// the lazy esm module ready before its value is captured. Dependencies are the
// other extracted symbols the initializer's module needs.
export const CAPTURE = [
  ["gitDiffExecutorResource", "init_git_diff2", "gitDiffExecutorResource", []],
  ["GetDiffRequest", "init_utils_pb2", "GetDiffRequest", []],
  ["ConnectError", "init_connect_error", "ConnectError", []],
  ["Code", "init_code", "Code", []],
  ["createManagedLocalAgentClient", "init_managed_local_agent_client", "createManagedLocalAgentClient", ["LocalLoopAgentClient"]],
  ["LocalLoopAgentClient", "init_local_loop_agent_client", "LocalLoopAgentClient", ["AnysphereAgent"]],
  ["AgentClientHostAdapter", "init_agent_client_host_adapter", "AgentClientHostAdapter", []],
  ["AnysphereAgent", "init_dist33", "AnysphereAgent", []],
  ["ConversationStateHandle", "init_state", "ConversationStateHandle", []],
  ["createHostedSession", "init_session_wiring", "createHostedSession", ["runSession", "createAgentSessionStore", "InMemoryBlobStore", "subagentExecutorResource", "subagentAwaitExecutorResource", "forceBackgroundSubagentExecutorResource"]],
  ["runSession", "init_session_runner", "runSession", ["runTurn"]],
  ["runTurn", "init_turn_runner2", "runTurn", []],
  ["createAgentHost", "init_agent_host", "createAgentHost", ["createHostedSession"]],
  ["createDefaultModelDetails", "init_default_model", "createDefaultModelDetails", ["ModelDetails"]],
  ["createAgentSessionStore", "init_store", "createAgentSessionStore", ["ConversationStateStructure"]],
  ["ControlledConversationActionManager", "init_controlled3", "ControlledConversationActionManager", ["ConversationAction"]],
  ["RemoteConversationActionManager", "init_remote2", "RemoteConversationActionManager", ["ConversationAction"]],
  ["BoundedConversationActionMailbox", "init_remote2", "BoundedConversationActionMailbox", []],
  ["AgentHostInteractionListener", "init_interaction_listener2", "AgentHostInteractionListener", []],
  ["AgentHostInteractionRegistry", "init_interaction_registry", "AgentHostInteractionRegistry", []],
  ["AgentHostSessionEventLog", "init_session_event_log", "AgentHostSessionEventLog", []],
  ["AgentHostStorage", "init_agent_host_storage", "AgentHostStorage", []],
  ["HostSessionRegistry", "init_host_session_registry", "HostSessionRegistry", ["AgentHostStorage"]],
  ["createDaemonSessionStorage", "init_session_storage", "createDaemonSessionStorage", ["AgentHostStorage", "HostSessionRegistry", "DaemonSessionRecords"]],
  ["DaemonSessionRecords", "init_session_storage", "DaemonSessionRecords", []],
  ["createResources", "init_agent_host_factory", "createResources", ["AgentHostResourceProviderAdapter", "subagentExecutorResource", "subagentAwaitExecutorResource", "forceBackgroundSubagentExecutorResource"]],
  ["AgentHostResourceProviderAdapter", "init_agent_host_factory", "AgentHostResourceProviderAdapter", []],
  ["LocalGitExecutor", "init_local_git_executor", "LocalGitExecutor", []],
  ["NoopHostMcpProvider", "init_mcp3", "NoopHostMcpProvider", []],
  ["InMemoryBlobStore", "init_dist5", "InMemoryBlobStore", []],
  ["createContext", "init_core", "createContext", []],
  ["serveRun", "init_serve_run", "serveRun", ["SimpleExecManager", "RemoteExecManager", "RemoteKvManager", "StreamInteractionListener", "RemoteResourceAccessor", "MapWritable", "createWritableIterable", "ControlledConversationActionManager", "AgentRunRequest", "AgentClientMessage", "AgentServerMessage"]],
  ["SimpleExecManager", "init_simple_exec_manager", "SimpleExecManager", ["createWritableIterable"]],
  ["RemoteExecManager", "init_server4", "RedactedToPlainExecManagerAdapter", ["SimpleExecManager"]],
  ["RemoteKvManager", "init_remote3", "RemoteKvManager", ["KvClientMessage", "KvServerMessage"]],
  ["StreamInteractionListener", "init_stream_interaction_listener", "StreamInteractionListener", ["InteractionQuery", "InteractionResponse"]],
  ["RemoteResourceAccessor", "init_resource_provider", "RemoteResourceAccessor", ["RemoteExecManager"]],
  ["MapWritable", "init_writable_iterable", "MapWritable", ["createWritableIterable"]],
  ["createWritableIterable", "init_writable_iterable", "createWritableIterable2", []],
  ["subagentExecutorResource", "init_subagent", "subagentExecutorResource", ["SubagentArgs", "SubagentResult"]],
  ["subagentAwaitExecutorResource", "init_subagent_await", "subagentAwaitExecutorResource", ["SubagentAwaitArgs", "SubagentAwaitResult"]],
  ["forceBackgroundSubagentExecutorResource", "init_subagent_control", "forceBackgroundSubagentExecutorResource", ["ForceBackgroundSubagentArgs", "ForceBackgroundSubagentResult"]],
  ["ConversationStateStructure", "init_agent_pb", "ConversationStateStructure", []],
  ["SubagentRunState", "init_agent_pb", "SubagentRunState", []],
  ["SubagentRunStatus", "init_agent_pb", "SubagentRunStatus", []],
  ["SubagentExecutionEnvironment", "init_subagents_pb", "SubagentExecutionEnvironment", []],
  ["ConversationAction", "init_agent_pb", "ConversationAction", []],
  ["ToolCall", "init_agent_pb", "ToolCall", ["SendToAgentToolCall"]],
  ["SendToAgentArgs", "init_coordinator_tools_pb", "SendToAgentArgs", []],
  ["SendToAgentResult", "init_coordinator_tools_pb", "SendToAgentResult", []],
  ["SendToAgentToolCall", "init_coordinator_tools_pb", "SendToAgentToolCall", ["SendToAgentArgs", "SendToAgentResult"]],
  ["ToolSetHandle", "init_core4", "ToolSetHandle", []],
  ["finalizeToolSet", "init_tool_set_finalization", "finalizeToolSet", ["ToolSetHandle"]],
  ["jsonSchema", "init_json_schema2", "jsonSchema", []],
  ["createStringResult", "init_prompt_executor", "createStringResult", []],
  ["AgentRunRequest", "init_agent_pb", "AgentRunRequest", ["ConversationStateStructure", "ConversationAction", "ModelDetails"]],
  ["PreFetchedBlob", "init_agent_pb", "PreFetchedBlob", []],
  ["RequestedModel", "init_agent_pb", "RequestedModel", []],
  ["ModelDetails", "init_agent_pb", "ModelDetails2", ["RequestedModel"]],
  ["InteractionUpdate", "init_agent_pb", "InteractionUpdate", []],
  ["InteractionQuery", "init_agent_pb", "InteractionQuery", []],
  ["InteractionResponse", "init_agent_pb", "InteractionResponse", []],
  ["HeartbeatUpdate", "init_agent_pb", "HeartbeatUpdate", []],
  ["TtftBreakdown", "init_agent_pb", "TtftBreakdown", []],
  ["AgentMode", "init_agent_pb", "AgentMode", []],
  ["PrivacyMode", "init_privacy_mode_pb", "PrivacyMode", []],
  ["RequestContext", "init_request_context_exec_pb", "RequestContext", []],
  ["AgentClientMessage", "init_agent_service_pb", "AgentClientMessage", ["AgentRunRequest", "ExecClientMessage", "ExecClientControlMessage", "KvClientMessage", "ConversationAction", "InteractionResponse"]],
  ["AgentServerMessage", "init_agent_service_pb", "AgentServerMessage", ["ConversationStateStructure", "ExecServerMessage", "ExecServerControlMessage", "KvServerMessage", "InteractionQuery", "InteractionUpdate"]],
  ["ExecClientMessage", "init_exec_pb", "ExecClientMessage", []],
  ["ExecClientControlMessage", "init_exec_pb", "ExecClientControlMessage", []],
  ["ExecServerMessage", "init_exec_pb", "ExecServerMessage", []],
  ["ExecServerControlMessage", "init_exec_pb", "ExecServerControlMessage", []],
  ["KvClientMessage", "init_kv_pb", "KvClientMessage", []],
  ["KvServerMessage", "init_kv_pb", "KvServerMessage", []],
  ["SubagentArgs", "init_subagent_exec_pb", "SubagentArgs", []],
  ["SubagentResult", "init_subagent_exec_pb", "SubagentResult", []],
  ["SubagentAwaitArgs", "init_subagent_exec_pb", "SubagentAwaitArgs", []],
  ["SubagentAwaitResult", "init_subagent_exec_pb", "SubagentAwaitResult", []],
  ["ForceBackgroundSubagentArgs", "init_subagent_exec_pb", "ForceBackgroundSubagentArgs", []],
  ["ForceBackgroundSubagentResult", "init_subagent_exec_pb", "ForceBackgroundSubagentResult", []],
  ["BidiRequestId", "init_bidi_pb", "BidiRequestId", []],
  ["BidiAppendRequest", "init_bidi_pb", "BidiAppendRequest", []],
  ["BidiAppendResponse", "init_bidi_pb", "BidiAppendResponse", []],
  ["BidiPollRequest", "init_bidi_pb", "BidiPollRequest", []],
  ["BidiPollResponse", "init_bidi_pb", "BidiPollResponse", []],
  ["InferenceStreamRequest", "init_inference_pb", "InferenceStreamRequest", []],
  ["InferenceStreamResponse", "init_inference_pb", "InferenceStreamResponse", []],
  ["InferenceRequestedModel", "init_inference_pb", "InferenceRequestedModel", []],
  ["RunInferenceClientMessage", "init_inference_pb", "RunInferenceClientMessage", ["RunInferenceRunRequest", "RunInferenceInvokeModel", "RunInferenceCancelInvocation", "RunInferenceFinishRun", "RunInferenceClientHeartbeat"]],
  ["RunInferenceServerMessage", "init_inference_pb", "RunInferenceServerMessage", ["RunInferenceRunReady", "RunInferenceInvocationResponse", "RunInferenceInvocationEnd", "RunInferenceHeartbeat", "RunInferenceSubagentModelsResolved"]],
  ["RunInferenceRunRequest", "init_inference_pb", "RunInferenceRunRequest", []],
  ["RunInferenceRunReady", "init_inference_pb", "RunInferenceRunReady", []],
  ["RunInferencePromptModelMetadata", "init_inference_pb", "RunInferencePromptModelMetadata", []],
  ["RunInferenceInvokeModel", "init_inference_pb", "RunInferenceInvokeModel", []],
  ["RunInferenceInvocationResponse", "init_inference_pb", "RunInferenceInvocationResponse", []],
  ["RunInferenceInvocationEnd", "init_inference_pb", "RunInferenceInvocationEnd", []],
  ["RunInferenceCancelInvocation", "init_inference_pb", "RunInferenceCancelInvocation", []],
  ["RunInferenceFinishRun", "init_inference_pb", "RunInferenceFinishRun", []],
  ["RunInferenceClientHeartbeat", "init_inference_pb", "RunInferenceClientHeartbeat", []],
  ["RunInferenceHeartbeat", "init_inference_pb", "RunInferenceHeartbeat", []],
  ["RunInferenceSubagentModelsResolved", "init_inference_pb", "RunInferenceSubagentModelsResolved", []],
  ["RunInferenceInvocationPurpose", "init_inference_pb", "RunInferenceInvocationPurpose", []],
];

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function assertSingleMarker(source, marker) {
  const first = source.indexOf(marker);
  if (first < 0) throw new Error(`daemon bundle marker not found: ${JSON.stringify(marker)}`);
  if (source.indexOf(marker, first + marker.length) >= 0) {
    throw new Error(`daemon bundle marker is not unique: ${JSON.stringify(marker)}`);
  }
  return first;
}

export function initializerScope(source, initializer) {
  const marker = `var ${initializer}=__esm(`;
  const start = source.indexOf(marker);
  if (start < 0) throw new Error(`initializer not found: ${initializer}`);
  if (source.indexOf(marker, start + marker.length) >= 0) {
    throw new Error(`initializer is not unique: ${initializer}`);
  }
  const next = source.indexOf("var init_", start + marker.length);
  return source.slice(start, next < 0 ? source.length : next);
}

function anchorPatterns(symbol) {
  return [
    `async function*${symbol}(`,
    `async function ${symbol}(`,
    `function*${symbol}(`,
    `function ${symbol}(`,
    `${symbol}=class _${symbol}`,
    `${symbol}=class{`,
    `${symbol}=enumType`,
    `(${symbol}||(${symbol}={}))`,
    `${symbol}=createResource`,
    `${symbol}=class`,
    `var ${symbol}=`,
  ];
}

function isIdentifierChar(character) {
  return character !== undefined && /[A-Za-z0-9_$]/.test(character);
}

function patternOccurrences(text, pattern) {
  const positions = [];
  const checkBefore = isIdentifierChar(pattern[0]);
  const checkAfter = isIdentifierChar(pattern[pattern.length - 1]);
  let index = -1;
  while ((index = text.indexOf(pattern, index + 1)) >= 0) {
    const before = index > 0 ? text[index - 1] : undefined;
    const after = text[index + pattern.length];
    if (checkBefore && isIdentifierChar(before)) continue;
    if (checkAfter && isIdentifierChar(after)) continue;
    positions.push(index);
  }
  return positions;
}

export function findAnchor(source, scope, capture) {
  for (const pattern of anchorPatterns(capture[2])) {
    const scopeHits = patternOccurrences(scope, pattern);
    const sourceHits = patternOccurrences(source, pattern);
    if (scopeHits.length === 1 && sourceHits.length === 1) {
      const offset = sourceHits[0];
      return {
        anchor: pattern,
        anchorOffset: offset,
        anchorContextSha256: sha256(source.slice(Math.max(0, offset - 32), offset + pattern.length + 32)),
      };
    }
    if (scopeHits.length > 1 || sourceHits.length > 1) {
      throw new Error(
        `source anchor is ambiguous for ${capture[0]}: ${JSON.stringify(pattern)} scope=${scopeHits.length} source=${sourceHits.length}`,
      );
    }
    if (scopeHits.length === 0 && sourceHits.length === 1 && TOP_LEVEL.has(capture[0])) {
      const offset = sourceHits[0];
      return {
        anchor: pattern,
        anchorOffset: offset,
        anchorContextSha256: sha256(source.slice(Math.max(0, offset - 32), offset + pattern.length + 32)),
      };
    }
  }
  throw new Error(`source anchor is missing for ${capture[0]} (${capture[2]})`);
}

function auditCaptures(source) {
  const exported = new Set();
  const captures = CAPTURE.map(([name, initializer, sourceSymbol, dependencies]) => {
    if (exported.has(name)) throw new Error(`duplicate captured symbol: ${name}`);
    exported.add(name);
    const scope = initializerScope(source, initializer);
    const resolved = findAnchor(source, scope, [name, initializer, sourceSymbol]);
    return {
      exported: name,
      initializer,
      sourceSymbol,
      anchor: resolved.anchor,
      anchorOffset: resolved.anchorOffset,
      anchorContextSha256: resolved.anchorContextSha256,
      dependencies,
    };
  });
  for (const capture of captures) {
    for (const dependency of capture.dependencies) {
      if (!exported.has(dependency)) {
        throw new Error(`captured dependency is missing: ${capture.exported} -> ${dependency}`);
      }
    }
  }
  return captures;
}

export function createRuntimeSource(source, captures) {
  const cut = assertSingleMarker(source, CUT_MARKER);
  const entry = assertSingleMarker(source, DAEMON_ENTRY);
  if (entry < cut) throw new Error("daemon entry precedes the local-loop cut marker");
  const head = source.slice(0, cut);
  const epilogue = `\n// Generated by support/cursor-local-loop/extract.mjs.\n(() => {\n  const captured = {};\n  const capture = (name, initialize, read) => {\n    initialize();\n    const value = read();\n    if (value === undefined) throw new Error("Missing extracted local-loop symbol: " + name);\n    captured[name] = value;\n  };\n${captures
    .map(
      (capture) =>
        `  capture(${JSON.stringify(capture.exported)}, ${capture.initializer}, () => ${capture.sourceSymbol});`,
    )
    .join("\n")}\n  module.exports = Object.freeze(captured);\n})();\n`;
  const runtime = `${head.trimEnd()}\n${epilogue}`;
  if (runtime.includes(DAEMON_ENTRY)) throw new Error("daemon entry survived extraction");
  return runtime;
}

function noticesSource(source) {
  const entry = assertSingleMarker(source, DAEMON_ENTRY);
  const start = assertSingleMarker(source, LICENSE_MARKER);
  if (start < entry) throw new Error("license block precedes the daemon entry");
  return `${source.slice(start).trim()}\n`;
}

function addPackageFiles(files, modulesRoot, packageName) {
  const source = path.join(modulesRoot, packageName);
  if (!fs.statSync(source).isDirectory()) {
    throw new Error(`external runtime package is missing: ${source}`);
  }
  const visit = (relative) => {
    for (const entry of fs.readdirSync(path.join(source, relative), { withFileTypes: true })) {
      const child = path.join(relative, entry.name);
      if (entry.isDirectory()) visit(child);
      else if (entry.isFile()) {
        files.set(path.join("node_modules", packageName, child), fs.readFileSync(path.join(source, child)));
      } else {
        throw new Error(`external runtime package contains a non-file: ${path.join(source, child)}`);
      }
    }
  };
  visit(".");
}

export function resolveSource(input, expectedVersion) {
  if (!fs.existsSync(input) || !fs.statSync(input).isDirectory()) {
    throw new Error(`Cursor input is not a directory: ${input}`);
  }
  for (const { sourceLayout, relative } of APP_LAYOUTS) {
    const appDir = path.resolve(input, relative);
    const packageJson = path.join(appDir, PACKAGE_RELATIVE);
    const bundle = path.join(appDir, BUNDLE_RELATIVE);
    if (!fs.existsSync(packageJson) || !fs.existsSync(bundle)) continue;
    const packageData = JSON.parse(fs.readFileSync(packageJson, "utf8"));
    if (packageData.version !== expectedVersion) {
      throw new Error(`unsupported Cursor version ${packageData.version}; expected ${expectedVersion}`);
    }
    return { appDir, sourceLayout, packageData, bundlePath: bundle };
  }
  throw new Error(
    `no Cursor app layout found under ${input}; tried ${APP_LAYOUTS.map((entry) => entry.relative).join(", ")}`,
  );
}

export function resolveTarget(platform, arch) {
  const target = TARGETS[`${platform}:${arch}`];
  if (!target) throw new Error(`unsupported extraction target: ${platform}-${arch}`);
  return target;
}

export function parseArgs(argv) {
  const options = {
    app: process.env.CURSOR_APP || DEFAULT_APP,
    out: DEFAULT_OUT,
    check: false,
    expectedVersion: EXPECTED_VERSION,
    target: resolveTarget(process.platform, process.arch),
  };
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === "--check") options.check = true;
    else if (argument === "--app" || argument === "--out" || argument === "--expect-version" || argument === "--target") {
      const value = argv[++index];
      if (!value) throw new Error(`${argument} requires a value`);
      if (argument === "--app") options.app = path.resolve(value);
      else if (argument === "--out") options.out = path.resolve(value);
      else if (argument === "--expect-version") options.expectedVersion = value;
      else {
        options.target = value;
        if (!VALID_TARGETS.has(value)) throw new Error(`unsupported target: ${value}`);
      }
    } else if (argument === "--help" || argument === "-h") options.help = true;
    else throw new Error(`unknown argument: ${argument}`);
  }
  return options;
}

function desiredFiles(options) {
  const hostTarget = resolveTarget(process.platform, process.arch);
  if (options.target !== hostTarget) {
    throw new Error(
      `cross-target extraction is not supported: requested ${options.target}, host is ${hostTarget}`,
    );
  }
  const source = resolveSource(options.app, options.expectedVersion);
  const bundle = fs.readFileSync(source.bundlePath, "utf8");
  const captures = auditCaptures(bundle);
  let patched = bundle;
  for (const patch of SOURCE_PATCHES) patched = patch.module.apply(patched);
  const runtime = createRuntimeSource(patched, captures);
  const files = new Map([
    ["runtime.cjs", Buffer.from(runtime)],
    ["THIRD_PARTY_NOTICES.txt", Buffer.from(noticesSource(bundle))],
  ]);
  const binDir = path.dirname(source.bundlePath);
  const nativeAssets = fs.readdirSync(binDir).filter((name) => name.endsWith(".node")).sort();
  if (nativeAssets.length === 0) throw new Error("no native .node assets found beside daemon.cjs");
  for (const name of [...WORKERS, ...nativeAssets]) {
    const assetPath = path.join(binDir, name);
    if (!fs.statSync(assetPath).isFile()) throw new Error(`runtime asset is not a file: ${assetPath}`);
    files.set(name, fs.readFileSync(assetPath));
  }
  const modulesRoot = path.join(source.appDir, EXEC_MODULES_RELATIVE);
  for (const packageName of EXTERNAL_PACKAGES) addPackageFiles(files, modulesRoot, packageName);
  const records = [...files]
    .map(([name, contents]) => ({ path: name, bytes: contents.length, sha256: sha256(contents) }))
    .sort((left, right) => left.path.localeCompare(right.path));
  const manifest = {
    formatVersion: 2,
    clientVersion: source.packageData.version,
    clientDistro: source.packageData.distro || null,
    target: options.target,
    sourceLayout: source.sourceLayout,
    bundle: { path: BUNDLE_RELATIVE, sha256: sha256(bundle) },
    extractor: { path: "extract.mjs", sha256: sha256(fs.readFileSync(path.join(HERE, "extract.mjs"))) },
    sourcePatches: SOURCE_PATCHES.map((patch) => ({
      path: patch.path,
      sha256: sha256(fs.readFileSync(path.join(HERE, patch.path))),
      id: patch.module.id,
    })),
    extraction: {
      cutMarker: CUT_MARKER.trim(),
      daemonEntryRemoved: true,
      captureCount: captures.length,
      captures,
      externalPackages: EXTERNAL_PACKAGES,
    },
    files: records,
  };
  files.set("manifest.json", Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`));
  return { files, manifest };
}

function existingFiles(directory) {
  if (!fs.existsSync(directory)) return new Map();
  const result = new Map();
  const visit = (relative) => {
    const absolute = path.join(directory, relative);
    for (const entry of fs.readdirSync(absolute, { withFileTypes: true })) {
      const child = path.join(relative, entry.name);
      if (entry.isDirectory()) visit(child);
      else if (entry.isFile()) result.set(child, fs.readFileSync(path.join(directory, child)));
      else throw new Error(`unexpected non-file in generated module: ${path.join(directory, child)}`);
    }
  };
  visit(".");
  return result;
}

function compareDirectories(out, desired) {
  const existing = existingFiles(out);
  const differences = [];
  for (const [name, contents] of desired) {
    const current = existing.get(name);
    if (!current) differences.push(`missing ${name}`);
    else if (!current.equals(contents)) differences.push(`changed ${name}`);
    existing.delete(name);
  }
  for (const name of existing.keys()) differences.push(`stale ${name}`);
  return differences.sort();
}

function writeAtomically(out, files) {
  const parent = path.dirname(out);
  fs.mkdirSync(parent, { recursive: true });
  const temporary = fs.mkdtempSync(path.join(parent, ".local-loop-new-"));
  const backup = `${out}.old-${process.pid}-${Date.now()}`;
  let movedOld = false;
  try {
    for (const [name, contents] of files) {
      const destination = path.join(temporary, name);
      fs.mkdirSync(path.dirname(destination), { recursive: true });
      fs.writeFileSync(destination, contents);
    }
    if (fs.existsSync(out)) {
      fs.renameSync(out, backup);
      movedOld = true;
    }
    fs.renameSync(temporary, out);
    if (movedOld) fs.rmSync(backup, { recursive: true, force: true });
  } catch (error) {
    fs.rmSync(temporary, { recursive: true, force: true });
    if (movedOld && !fs.existsSync(out)) fs.renameSync(backup, out);
    throw error;
  }
}

export function extract(options) {
  const { files, manifest } = desiredFiles(options);
  if (options.check) {
    const differences = compareDirectories(options.out, files);
    if (differences.length > 0) {
      throw new Error(`generated local-loop module is stale:\n${differences.join("\n")}`);
    }
  } else {
    writeAtomically(options.out, files);
  }
  return manifest;
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    console.log(
      `Usage: node extract.mjs [--app ${DEFAULT_APP}] [--out generated] [--expect-version ${EXPECTED_VERSION}] [--target ${options.target}] [--check]`,
    );
    return;
  }
  const manifest = extract(options);
  console.log(
    JSON.stringify(
      {
        check: options.check,
        out: options.out,
        clientVersion: manifest.clientVersion,
        target: manifest.target,
        sourceLayout: manifest.sourceLayout,
        bundleSha256: manifest.bundle.sha256,
        captures: manifest.extraction.captureCount,
        patches: manifest.sourcePatches.map((patch) => patch.id),
        files: manifest.files.length + 1,
      },
      null,
      2,
    ),
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(error instanceof Error ? error.stack : error);
    process.exitCode = 1;
  }
}
