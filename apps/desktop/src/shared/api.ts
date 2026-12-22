import type { Locale } from "../i18n/runtime";
import type { ThemeId } from "./theme/theme";
import { invoke } from "@tauri-apps/api/core";
import { openExternalUrl, reserveExternalUrl } from "./native/externalUrl";
import { appStore } from "./store/appStore";

export interface Model {
  model_hash: string;
  sort_order: number;
  display_name: string;
  group_name: string | null;
  base_url: string;
  use_full_url: boolean;
  api_key: string;
  tooltip_data: string;
  model_id: string;
  fast_model_id: string;
  default_context: string | null;
  default_effort: string | null;
  effort_options: string[];
  context_options: string[];
  openai_endpoint: string;
  openai_extra_params_enabled: boolean;
  openai_extra_params: Record<string, unknown>;
  custom_headers_enabled: boolean;
  custom_headers: Record<string, string>;
  context_window_tokens: number | null;
  max_completion_tokens: number | null;
  supports_images: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

export type SecretOperation =
  | { op: "preserve" }
  | { op: "replace"; value: string }
  | { op: "clear" };

export type HeaderTarget = string | { op: "preserve" };

export type HeaderTargetMap = Record<string, HeaderTarget>;

export interface ModelTargetInput {
  sort_order: number;
  display_name: string;
  group_name: string | null;
  base_url: string;
  use_full_url: boolean;
  api_key: SecretOperation;
  tooltip_data: string;
  model_id: string;
  fast_model_id: string;
  default_context: string | null;
  default_effort: string | null;
  effort_options: string[];
  context_options: string[];
  openai_endpoint: string;
  openai_extra_params_enabled: boolean;
  openai_extra_params: Record<string, unknown>;
  custom_headers_enabled: boolean;
  custom_headers: HeaderTargetMap;
  context_window_tokens: number | null;
  max_completion_tokens: number | null;
  supports_images: boolean;
}

export interface ModelBatchUpdateItem {
  current_hash: string;
  input: ModelTargetInput;
}

export interface ModelEditorDefaults {
  sort_order: number;
  group_name: string | null;
  base_url: string;
  use_full_url: boolean;
  tooltip_data: string;
  model_id: string;
  fast_model_id: string;
  default_context: string | null;
  default_effort: string | null;
  effort_options: string[];
  context_options: string[];
  openai_endpoint: string;
  openai_extra_params_enabled: boolean;
  openai_extra_params: Record<string, unknown>;
  custom_headers_enabled: boolean;
  custom_headers: Record<string, string>;
  context_window_tokens: number | null;
  max_completion_tokens: number | null;
  supports_images: boolean;
}

export interface ModelDiscoveryInput {
  base_url: string;
  api_key: SecretOperation;
  /** 编辑或复制已有模型时传入源模型哈希,preserve 凭据由服务端从源模型解析。 */
  model_hash: string | null;
  custom_headers_enabled: boolean;
  custom_headers: HeaderTargetMap;
}

export interface ModelConnectivityResult {
  duration_ms: number;
  first_valid_response_ms: number | null;
  output_tokens: number;
  tokens_per_second: number;
  tokens_estimated: boolean;
  output: string;
}

export type CaState = "missing" | "untrusted" | "ready" | "invalid" | "error";
export type IntegrationState = "disabled" | "enabled" | "degraded";
export interface CursorHarnessStatus {
  platform: string;
  ca: CaState;
  ca_error: string | null;
  backup_error: string | null;
  managed_residue: boolean;
  settings_error: string | null;
  integration: IntegrationState;
  settings_applied: boolean;
  proxy_url: string | null;
  ca_install_command: string | null;
}

export interface PortSettings {
  proxy_port: number;
  service_port: number;
  /** Present only when CURSOR_LISTEN_ADDR fixed the service port. */
  service_port_fixed?: boolean;
}

export type PortSettingsPatch = Partial<Pick<PortSettings, "proxy_port" | "service_port">>;

export interface AppApiSettings {
  enabled: boolean;
}

export interface StorageStatistics {
  bytes: number;
  cache_bytes: number;
  total_bytes: number;
}

export interface StorageCleanup {
  storage: StorageStatistics;
  freed_bytes: number;
}

export type StorageResetStatus = "succeeded" | "failed";

export interface StorageResetResult {
  status: StorageResetStatus;
  message: string | null;
  freed_bytes: number;
}

export type ProxyMode = "default" | "custom";

export interface ProxySettings {
  mode: ProxyMode;
  address: string;
  auth_enabled: boolean;
  username: string;
  has_password: boolean;
}

export interface ProxySettingsInput {
  mode: ProxyMode;
  address: string;
  auth_enabled: boolean;
  username: string;
  password?: string;
}

export type TabMode = "direct" | "custom";

export interface TabSettings {
  mode: TabMode;
  address: string;
}

/** Why a session is offered for deletion. */
export type CursorSessionKind = "empty" | "orphan" | "archived" | "history";

export interface CursorCleanupSession {
  id: string;
  kind: CursorSessionKind;
  title: string;
  preview: string;
  created_at_ms: number;
  updated_at_ms: number;
  message_count: number;
}

export interface CursorCleanupScan {
  /** True while Cursor still holds its databases; deletion stays blocked. */
  cursor_running: boolean;
  sessions: CursorCleanupSession[];
  cache_bytes: number;
  orphan_database_rows: number;
  orphan_database_bytes: number;
  orphan_layout_rows: number;
  orphan_layout_bytes: number;
  recent_workspace_entries: number;
  browser_bytes: number;
  history_bytes: number;
  ai_tracking_bytes: number;
  stale_workspace_files: number;
  stale_workspace_bytes: number;
}

export interface CursorCleanupRequest {
  ids: string[];
  include_cache: boolean;
  include_browser: boolean;
  include_history: boolean;
  include_ai_tracking: boolean;
}

export interface CursorCleanupPlan {
  selection: CursorCleanupRequest;
  conversation_ids: string[];
  sessions: number;
  conversations: number;
  files: number;
  bytes: number;
  database_rows: number;
  orphan_database_rows: number;
  orphan_database_bytes: number;
  orphan_layout_rows: number;
  orphan_layout_bytes: number;
  recent_workspace_entries: number;
  project_files: number;
  project_bytes: number;
  cache_files: number;
  cache_bytes: number;
  browser_files: number;
  browser_bytes: number;
  history_files: number;
  history_bytes: number;
  ai_tracking_files: number;
  ai_tracking_bytes: number;
  stale_workspace_files: number;
  stale_workspace_bytes: number;
}

export interface ImageGenerationSettings {
  base_url: string;
  model: string;
  api_key: string;
}

export type ImageGenerationSettingsInput = ImageGenerationSettings;

export interface DesktopSettings {
  silent_start: boolean;
  show_dock_icon: boolean;
  theme: ThemeId;
  locale: "system" | Locale;
}

export interface SelectionParameters {
  context?: string;
  reasoning?: string;
  fast?: boolean;
}

/** Commit 目的地:直连 Cursor 上游,或经所选已配置模型执行。 */
export type CommitMode = "direct" | "custom";

export interface CommitSettings {
  mode: CommitMode;
  /** 仅 custom 使用;服务端会清除直连模式下残留的选择。 */
  model_id: string;
  parameters: SelectionParameters;
  prompt: string;
  prompt_locale: Locale;
}

export interface CommitSettingsView extends CommitSettings {
  default_prompt: string;
}

export type PluginRuntimeState = "uninitialized" | "initializing" | "ready" | "failed" | "unsupported";
export type PluginRuntimePhase = "checking" | "downloading" | "verifying" | "installing" | "validating";

export type PluginInstallResult =
  | { status: "installed"; id: string; name: string; replaced: boolean; modelSyncError: string | null }
  | { status: "exists"; id: string; name: string };

export interface PluginRuntimeStatus {
  state: PluginRuntimeState;
  version: string;
  target: string | null;
  phase: PluginRuntimePhase | null;
  downloaded_bytes: number;
  total_bytes: number | null;
  error: string | null;
}

/** 插件提供的显示文本:纯字符串或 locale → 文本映射。 */
export type PluginLocalizedText = string | Record<string, string>;

export function pluginText(value: PluginLocalizedText | null | undefined, locale: string): string {
  if (!value) return "";
  if (typeof value === "string") return value;
  if (value[locale]) return value[locale];
  const language = locale.split("-")[0].toLowerCase();
  for (const [key, text] of Object.entries(value)) {
    const normalized = key.toLowerCase();
    if (normalized === language || normalized.startsWith(`${language}-`)) return text;
  }
  return value["en-US"] ?? value["en"] ?? Object.values(value)[0] ?? "";
}

export interface PluginResourceState {
  status: "ready" | "cooling" | "invalid";
  retryAtMs?: number | null;
  message?: string | null;
}

export interface PluginResourceMetric {
  id: string;
  label: PluginLocalizedText;
  unit: "percent" | "count";
  value: number;
  /** count 指标的总量;有总量时显示 剩余/总量。 */
  total?: number;
  resetAtMs?: number | null;
}

export interface PluginResourceView {
  id: string;
  state: PluginResourceState;
  displayName: string;
  /** 官方订阅档位名(大写);据此渲染档位徽章,缺省时不显示。 */
  tier?: string;
  metrics: PluginResourceMetric[];
  createdAtMs: number;
}

export interface PluginAddMethod {
  type: "oauth2.0" | "oauth2.authorization-code" | "oauth2.browser";
  id: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  callback?: { port: number | null; path: string | null };
  authorizationHosts?: string[];
}

export interface PluginImportDescriptor {
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  accept: string[];
  multiple: boolean;
}

export interface PluginResourceAction {
  id: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  target: "resource" | "card";
  destructive: boolean;
}

export interface PluginResourceActionField {
  id: string;
  label: PluginLocalizedText;
  value: string;
}

export interface PluginResourceActionCard {
  id: string;
  title: PluginLocalizedText;
  status: PluginLocalizedText | null;
  grantedAtMs: number | null;
  expiresAtMs: number | null;
  fields: PluginResourceActionField[];
}

export interface PluginResourceActionResult {
  title: PluginLocalizedText;
  description: PluginLocalizedText | null;
  cards: PluginResourceActionCard[];
}

export interface PluginResourceDescriptor {
  type: string;
  displayName: PluginLocalizedText;
  add: PluginAddMethod[];
  import: PluginImportDescriptor | null;
  canRefresh: boolean;
  canRemove: boolean;
  actions: PluginResourceAction[];
  resources: PluginResourceView[];
}

export interface PluginModelDescriptor {
  id: string;
  pluginId: string;
  pluginName: string;
  providerId: string;
  modelId: string;
  displayName: string;
  description: string | null;
  quotaSummary: string | null;
  modelNote: string | null;
  icon: string;
  providerType: string;
  maxOutputTokens: number | null;
  defaultEffort: string | null;
  defaultContext: string | null;
  effortOptions: string[];
  contextOptions: string[];
  images: boolean;
  enabled: boolean;
  fastModelId: string | null;
  customHeadersEnabled: boolean;
  customHeaders: Record<string, string>;
  defaultHeaders: Record<string, string>;
  extraParamsEnabled: boolean;
  extraParams: Record<string, unknown>;
}

export interface PluginModelOverrideInput {
  id: string;               // 不透明的插件模型 ID,由服务端分配
  displayName: string;      // "" ⇒ 重置为插件默认
  tooltip: string;          // "" ⇒ 重置
  effortOptions: string[];  // [] ⇒ 重置 effort 轴与默认
  contextOptions: string[]; // [] ⇒ 重置轴与默认
  maxOutputTokens: number | null; // null ⇒ 重置
  defaultEffort: string | null;   // null/"" ⇒ 重置
  defaultContext: string | null;  // "" ⇒ 重置
  fastModelId: string;            // "" ⇒ 无 Fast 变体,不发布 Fast 支持
  supportsImages: boolean;
  customHeadersEnabled: boolean;
  customHeaders: HeaderTargetMap; // 完整目标表: preserve、字面替换或省略清除
  extraParamsEnabled: boolean;
  extraParams: Record<string, unknown>;
}

export interface PluginProviderDescriptor {
  id: string;
  pluginId: string;
  displayName: PluginLocalizedText;
  description: PluginLocalizedText | null;
  providerType: string;
  resourceType: string | null;
  hasModels: boolean;
  configured: boolean;
  models: PluginModelDescriptor[];
}

export interface PluginDescriptor {
  id: string;
  name: string;
  version: string;
  author: string | null;
  icon: string;
  providers: PluginProviderDescriptor[];
  resources: PluginResourceDescriptor[];
}

export interface PluginOAuthBegin {
  sessionId: string;
  userCode: string | null;
  verificationUrl: string;
  verificationUrlComplete: string | null;
  expiresAtMs: number;
  pollIntervalMs: number;
}

export type PluginOAuthPoll =
  | { status: "pending"; pollIntervalMs: number }
  | { status: "completed"; added: number; updated: number; modelSyncError: string | null }
  | { status: "denied"; message: string | null }
  | { status: "failed"; message: string };

export interface PluginImportFile {
  name: string;
  content: string;
}

export interface PluginImportResult {
  added: number;
  updated: number;
  warnings: string[];
  modelSyncError: string | null;
}

export type ConfiguredModel =
  | { kind: "builtin"; id: string; name: string; builtin: Model }
  | { kind: "plugin"; id: string; name: string; plugin: PluginModelDescriptor };

let cachedDisabledPluginModelIds: Set<string> = new Set();
let cachedDisabledPluginAccountIds: Set<string> = new Set();
let modelsLoaded = false;
let accountsLoaded = false;
// A lazy read may resolve after a write or a server snapshot has replaced the
// cache; the epoch says which state the response was requested against.
let disabledModelsEpoch = 0;
let disabledAccountsEpoch = 0;
// Writes carry the complete disabled list and must reach the server in order.
// The tail serializes PUTs; the counter keeps a reload from replacing uncommitted intent.
let modelWriteTail: Promise<unknown> = Promise.resolve();
let pendingModelWrites = 0;
let accountWriteTail: Promise<unknown> = Promise.resolve();
let pendingAccountWrites = 0;

/** Read-only cache epochs. A directory reload captures them when it starts and
 *  drops its snapshot if any write advanced either one in the meantime. */
export function disabledStateEpochs(): { models: number; accounts: number } {
  return { models: disabledModelsEpoch, accounts: disabledAccountsEpoch };
}

export function getDisabledPluginModelIds(): Set<string> {
  if (!modelsLoaded) {
    modelsLoaded = true;
    const epoch = disabledModelsEpoch;
    void api.disabledPluginModels().then((ids) => {
      if (epoch !== disabledModelsEpoch) return;
      cachedDisabledPluginModelIds = new Set(ids);
      window.dispatchEvent(new CustomEvent("cursor_plugin_models_changed"));
    }).catch(() => {});
  }
  return new Set(cachedDisabledPluginModelIds);
}

export function setMultiplePluginModelsEnabled(modelIds: string[], enabled: boolean): Promise<string[]> {
  disabledModelsEpoch += 1;
  if (enabled) {
    for (const id of modelIds) {
      cachedDisabledPluginModelIds.delete(id);
    }
  } else {
    for (const id of modelIds) {
      cachedDisabledPluginModelIds.add(id);
    }
  }
  window.dispatchEvent(new CustomEvent("cursor_plugin_models_changed"));
  // Requests carry the full disabled list and must arrive in toggle order; a
  // caller observes its own write, and a rejection must not strand later writes.
  const disabledIds = [...cachedDisabledPluginModelIds];
  pendingModelWrites += 1;
  const write = modelWriteTail.then(() => api.setDisabledPluginModels(disabledIds));
  const settle = () => { pendingModelWrites -= 1; };
  modelWriteTail = write.then(settle, settle);
  return write;
}

export function getDisabledPluginAccountIds(): Set<string> {
  if (!accountsLoaded) {
    accountsLoaded = true;
    const epoch = disabledAccountsEpoch;
    void api.disabledPluginAccounts().then((ids) => {
      if (epoch !== disabledAccountsEpoch) return;
      cachedDisabledPluginAccountIds = new Set(ids);
      window.dispatchEvent(new CustomEvent("cursor_plugin_accounts_changed"));
    }).catch(() => {});
  }
  return new Set(cachedDisabledPluginAccountIds);
}

export function setPluginAccountEnabled(accountId: string, enabled: boolean): Promise<string[]> {
  if (enabled) {
    cachedDisabledPluginAccountIds.delete(accountId);
  } else {
    cachedDisabledPluginAccountIds.add(accountId);
  }
  disabledAccountsEpoch += 1;
  window.dispatchEvent(new CustomEvent("cursor_plugin_accounts_changed"));
  // Same ordering contract as model writes: the full list per request, last
  // intent wins, and a failed write must not strand the queue.
  const accountIds = [...cachedDisabledPluginAccountIds];
  pendingAccountWrites += 1;
  const write = accountWriteTail.then(() => api.setDisabledPluginAccounts(accountIds));
  const settle = () => { pendingAccountWrites -= 1; };
  accountWriteTail = write.then(settle, settle);
  return write;
}

export function updateCachedDisabledStates(models: string[], accounts: string[]): void {
  disabledModelsEpoch += 1;
  disabledAccountsEpoch += 1;
  // A reload can land between two queued writes with a list that predates the
  // user's intent, so keep that intent until the last write commits.
  if (pendingModelWrites === 0) {
    cachedDisabledPluginModelIds = new Set(models);
  }
  if (pendingAccountWrites === 0) {
    cachedDisabledPluginAccountIds = new Set(accounts);
  }
  modelsLoaded = true;
  accountsLoaded = true;
  window.dispatchEvent(new CustomEvent("cursor_plugin_models_changed"));
  window.dispatchEvent(new CustomEvent("cursor_plugin_accounts_changed"));
}

export function configuredPluginModels(plugins: PluginDescriptor[]): PluginModelDescriptor[] {
  const disabled = getDisabledPluginModelIds();
  return plugins.flatMap((plugin) =>
    plugin.providers.flatMap((provider) =>
      provider.configured ? provider.models.filter((m) => !disabled.has(m.id)) : []
    )
  );
}

export interface OverviewMetrics {
  llm_calls: number;
  successful_calls: number;
  failed_calls: number;
  token_usage: number;
  prompt_tokens: number;
  input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
}

export type TokenUsageGranularity = "minute" | "hour" | "day";

export interface OverviewTokenUsageBucket {
  bucket_start_ms: number;
  input_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  output_tokens: number;
}

export interface Overview {
  metrics: OverviewMetrics;
  token_usage_granularity: TokenUsageGranularity;
  token_usage_series: OverviewTokenUsageBucket[];
}

export interface LlmCall {
  call_id: string;
  invocation_id: string;
  conversation_id: string;
  provider_call_index: number;
  model_hash: string | null;
  provider_type: string;
  provider_url: string;
  request_type: string;
  request_url: string;
  model_id: string;
  display_name: string;
  status: string;
  finish_reason: string | null;
  created_at_ms: number;
  request_started_at_ms: number | null;
  response_headers_at_ms: number | null;
  first_event_at_ms: number | null;
  first_text_at_ms: number | null;
  first_valid_response_at_ms: number | null;
  finished_at_ms: number | null;
  ttfb_ms: number | null;
  ttft_ms: number | null;
  ttfr_ms: number | null;
  duration_ms: number | null;
  input_tokens: number | null;
  output_tokens: number | null;
  total_tokens: number | null;
  cache_read_tokens: number | null;
  cache_write_tokens: number | null;
  reasoning_tokens: number | null;
  usage: unknown | null;
  message_count: number;
  tool_count: number;
  request_bytes: number | null;
  response_bytes: number;
  stream_event_count: number;
  http_status: number | null;
  error_kind: string | null;
  error_message: string | null;
  detailed: boolean;
  reasoning_effort: string | null;
  context_window_tokens: number | null;
  fast: boolean;
}

export interface CallDetail {
  call: LlmCall;
  request: { headers: unknown; body: unknown; byte_count: number } | null;
  response_chunks: Array<{ seq: number; received_offset_ms: number; data: string; byte_count: number }>;
}

const packagedDesktop = "__TAURI_INTERNALS__" in window
  || window.location.protocol === "tauri:"
  || window.location.hostname === "tauri.localhost";
const API_ROOT = "/__byok-api__/api";

export interface AccessTokenInfo {
  token: string;
  source: "environment" | "generated";
}

// Remote access tokens live only in this page session. The authoritative token
// is stored in SQLite by the server; a client credential is not a setting.
let accessToken: string | null = null;

export function setAccessToken(token: string | null): void {
  accessToken = token;
}

/** Moves a one-shot `?token=` bootstrap into memory and removes it from the URL. */
export function consumeAccessTokenParam(): void {
  const url = new URL(window.location.href);
  const token = url.searchParams.get("token");
  if (!token) return;
  setAccessToken(token);
  url.searchParams.delete("token");
  window.history.replaceState(null, "", url);
}

export class ApiError extends Error {
  status: number;
  code: string | null;

  constructor(message: string, status: number, code: string | null) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`${API_ROOT}${path}`, {
      ...init,
      headers: {
        ...(init?.body ? { "content-type": "application/json" } : {}),
        ...(accessToken ? { authorization: `Bearer ${accessToken}` } : {}),
        ...init?.headers,
      },
    });
  } catch (cause) {
    throw new Error(t("无法连接本地管理服务"), { cause });
  }
  if (response.status === 401) appStore.setAccessTokenRequired(true);
  if (!response.ok) {
    const body = await response.text();
    let message = body;
    let code: string | null = null;
    try {
      const parsed = JSON.parse(body) as { code?: unknown; message?: unknown };
      if (response.status === 403 && parsed.code === "unauthenticated") appStore.setAccessTokenRequired(true);
      if (typeof parsed.code === "string") code = parsed.code;
      if (typeof parsed.message === "string") message = parsed.message;
    } catch {
      // Plain-text errors are already suitable for display.
    }
    throw new ApiError(message || `${response.status} ${response.statusText}`, response.status, code);
  }
  if (response.status === 204) return undefined as T;
  return response.json() as Promise<T>;
}

export const api = {
  models: () => request<Model[]>("/models"),
  modelDefaults: () => request<ModelEditorDefaults>("/models/defaults"),
  createModels: (models: ModelTargetInput[]) => request<Model[]>("/models", { method: "POST", body: JSON.stringify({ models }) }),
  updateModelsBatch: (models: ModelBatchUpdateItem[]) => request<Model[]>("/models/batch", { method: "PUT", body: JSON.stringify({ models }) }),
  reorderModels: (modelHashes: string[]) => request<Model[]>("/models/order", { method: "PUT", body: JSON.stringify({ model_hashes: modelHashes }) }),
  discoverModels: (input: ModelDiscoveryInput) => request<{ models: string[] }>("/models/discover", { method: "POST", body: JSON.stringify(input) }),
  duplicateModel: (sourceHash: string, input: ModelTargetInput) => request<Model>(`/models/${encodeURIComponent(sourceHash)}/duplicate`, { method: "POST", body: JSON.stringify(input) }),
  deleteModel: (hash: string) => request<void>(`/models/${hash}`, { method: "DELETE" }),
  testModel: (hash: string, testId: string, signal?: AbortSignal) => request<ModelConnectivityResult>(`/models/${encodeURIComponent(hash)}/test/${encodeURIComponent(testId)}`, { method: "POST", signal }),
  cancelModelTest: (hash: string, testId: string) => request<void>(`/models/${encodeURIComponent(hash)}/test/${encodeURIComponent(testId)}`, { method: "DELETE" }),
  overview: (filter?: { startMs?: number; endMs?: number; modelHashes?: string[]; bucketMs?: number; timezoneOffsetMinutes?: number }) => {
    const params = new URLSearchParams();
    if (filter) {
      if (filter.startMs !== undefined) params.set("start_ms", String(filter.startMs));
      if (filter.endMs !== undefined) params.set("end_ms", String(filter.endMs));
      if (filter.modelHashes?.length) params.set("model_hashes", JSON.stringify(filter.modelHashes));
      if (filter.bucketMs) params.set("bucket_ms", String(filter.bucketMs));
      if (filter.timezoneOffsetMinutes !== undefined) params.set("timezone_offset_minutes", String(filter.timezoneOffsetMinutes));
    }
    const query = params.toString();
    return request<Overview>(`/overview${query ? `?${query}` : ""}`);
  },
  cursorHarness: () => request<CursorHarnessStatus>("/harness/cursor/status"),
  initializeCursorCa: () => request<CursorHarnessStatus>("/harness/cursor/ca/initialize", { method: "POST" }),
  rebuildCursorCa: () => request<CursorHarnessStatus>("/harness/cursor/ca/rebuild", { method: "POST", body: JSON.stringify({ confirm: true }) }),
  reserveExternalUrl: () => reserveExternalUrl(packagedDesktop, (url) => request<void>("/desktop/open-external-url", { method: "POST", body: JSON.stringify({ url }) })),
  reserveOAuthUrl: (authorizationHosts: string[]) => reserveExternalUrl(packagedDesktop, (url) => request<void>("/desktop/plugin-oauth", { method: "POST", body: JSON.stringify({ url, authorizationHosts }) }), packagedDesktop ? () => request<void>("/desktop/plugin-oauth", { method: "POST", body: JSON.stringify({ action: "close", authorizationHosts }) }) : undefined),
  plugins: () => request<PluginDescriptor[]>("/plugins"),
  disabledPluginModels: () => request<string[]>("/plugins/disabled-models"),
  setDisabledPluginModels: (modelIds: string[]) => request<string[]>("/plugins/disabled-models", { method: "PUT", body: JSON.stringify({ modelIds }) }),
  disabledPluginAccounts: () => request<string[]>("/plugins/disabled-accounts"),
  setDisabledPluginAccounts: (accountIds: string[]) => request<string[]>("/plugins/disabled-accounts", { method: "PUT", body: JSON.stringify({ accountIds }) }),
  pickPluginDirectory: async (title: string) => {
    if (!packagedDesktop) throw new Error(t("请在桌面应用中选择插件目录"));
    return invoke<string | null>("pick_plugin_directory", { title });
  },
  installPlugin: (path: string, replace: boolean) => request<PluginInstallResult>("/plugins/install", { method: "POST", body: JSON.stringify({ path, replace }) }),
  pluginOAuthBegin: (pluginId: string, resourceType: string, methodId: string) => request<PluginOAuthBegin>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/add/${encodeURIComponent(methodId)}/begin`, { method: "POST" }),
  pluginOAuthPoll: (sessionId: string, signal?: AbortSignal) => request<PluginOAuthPoll>(`/plugins/oauth/${encodeURIComponent(sessionId)}/poll`, { method: "POST", signal }),
  importPluginResources: (pluginId: string, resourceType: string, files: PluginImportFile[]) => request<PluginImportResult>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/import`, { method: "POST", body: JSON.stringify(files) }),
  refreshPluginResource: (pluginId: string, resourceType: string, resourceId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}/refresh`, { method: "POST" }),
  pluginResourceAction: (pluginId: string, resourceType: string, resourceId: string, actionId: string, input: unknown = {}) => request<PluginResourceActionResult>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}/actions/${encodeURIComponent(actionId)}`, { method: "POST", body: JSON.stringify(input) }),
  deletePluginResource: (pluginId: string, resourceType: string, resourceId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/${encodeURIComponent(resourceId)}`, { method: "DELETE" }),
  syncPluginModels: (pluginId: string, providerId: string) => request<{ models: number }>(`/plugins/${encodeURIComponent(pluginId)}/providers/${encodeURIComponent(providerId)}/models/sync`, { method: "POST" }),
  setPluginModelOverride: (input: PluginModelOverrideInput) => request<PluginModelDescriptor>("/plugins/model-overrides", { method: "PUT", body: JSON.stringify(input) }),
  exportPluginResources: async (pluginId: string, resourceType: string) => {
    const path = `/plugins/${encodeURIComponent(pluginId)}/resources/${encodeURIComponent(resourceType)}/export`;
    if (packagedDesktop) {
      // The webview has no download host, so the packaged desktop hands the
      // same-origin attachment URL to the browser through the native route.
      await api.openExternalUrl(`${window.location.origin}${API_ROOT}${path}`);
      return;
    }
    const value = await request<unknown>(path);
    const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2)], { type: "application/json" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = `${pluginId}-${resourceType}.json`;
    document.body.append(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 0);
  },
  clearPluginData: (pluginId: string) => request<void>(`/plugins/${encodeURIComponent(pluginId)}/data`, { method: "DELETE" }),
  pluginRuntime: () => request<PluginRuntimeStatus>("/plugins/runtime"),
  initializePluginRuntime: () => request<PluginRuntimeStatus>("/plugins/runtime", { method: "POST" }),
  cancelPluginRuntimeInitialization: () => request<PluginRuntimeStatus>("/plugins/runtime", { method: "DELETE" }),
  openCursorCaInstallTerminal: async (command: string) => {
    if (!packagedDesktop) throw new Error(t("请在桌面应用中打开终端安装 CA"));
    await invoke("open_terminal_with_command", { command });
  },
  copyCursorText: async (text: string) => {
    if (!packagedDesktop) {
      await navigator.clipboard.writeText(text);
      return;
    }
    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
    await writeText(text);
  },
  setCursorEnabled: (enabled: boolean) => request<CursorHarnessStatus>("/harness/cursor/enabled", { method: "PUT", body: JSON.stringify({ enabled }) }),
  calls: () => request<LlmCall[]>("/llm-calls?limit=200"),
  call: (id: string) => request<CallDetail>(`/llm-calls/${encodeURIComponent(id)}`),
  openCallDetails: async (id: string) => {
    const url = new URL(window.location.href);
    url.hash = `/calls/${encodeURIComponent(id)}`;
    await api.openExternalUrl(url.toString());
  },
  openExternalUrl: (url: string) => openExternalUrl(url, packagedDesktop, (target) => request<void>("/desktop/open-external-url", { method: "POST", body: JSON.stringify({ url: target }) })),
  observability: () => request<{ detailed: boolean }>("/settings/observability"),
  setObservability: (detailed: boolean) => request<{ detailed: boolean }>("/settings/observability", { method: "PUT", body: JSON.stringify({ detailed }) }),
  ports: () => request<PortSettings>("/settings/ports"),
  patchPorts: (patch: PortSettingsPatch) => request<PortSettings>("/settings/ports", { method: "PATCH", body: JSON.stringify(patch) }),
  statisticsStorage: () => request<StorageStatistics>("/settings/storage/statistics"),
  cleanStorage: () => request<StorageCleanup>("/settings/storage/cleanup", { method: "POST" }),
  requestStorageReset: () => request<void>("/desktop/storage-reset", { method: "POST", body: JSON.stringify({ confirm: true }) }),
  takeStorageResetResult: () => request<StorageResetResult | null>("/desktop/storage-reset/result"),
  proxySettings: () => request<ProxySettings>("/settings/proxy"),
  setProxySettings: (settings: ProxySettingsInput) => request<ProxySettings>("/settings/proxy", { method: "PUT", body: JSON.stringify(settings) }),
  replaceProxySettings: (settings: ProxySettingsInput) => request<ProxySettings>("/settings/proxy/replace", { method: "POST", body: JSON.stringify(settings) }),
  imageGenerationSettings: () => request<ImageGenerationSettings>("/settings/image-generation"),
  setImageGenerationSettings: (settings: ImageGenerationSettingsInput) => request<ImageGenerationSettings>("/settings/image-generation", { method: "PUT", body: JSON.stringify(settings) }),
  tabSettings: () => request<TabSettings>("/settings/tab"),
  setTabSettings: (settings: TabSettings) => request<TabSettings>("/settings/tab", { method: "PUT", body: JSON.stringify(settings) }),
  cursorCleanupScan: () => request<CursorCleanupScan>("/cursor/cleanup/scan"),
  cursorCleanupPlan: (input: CursorCleanupRequest) => request<CursorCleanupPlan>("/cursor/cleanup/plan", { method: "POST", body: JSON.stringify(input) }),
  cursorCleanupApply: (input: CursorCleanupPlan) => request<CursorCleanupPlan>("/cursor/cleanup/apply", { method: "POST", body: JSON.stringify(input) }),
  desktopSettings: () => request<DesktopSettings>("/settings/desktop"),
  setDesktopSettings: (settings: DesktopSettings) => request<DesktopSettings>("/settings/desktop", { method: "PUT", body: JSON.stringify(settings) }),
  commitSettings: (locale: Locale) => request<CommitSettingsView>("/settings/commit", { headers: { "accept-language": locale } }),
  setCommitSettings: (settings: CommitSettings) => request<CommitSettingsView>("/settings/commit", { method: "PUT", body: JSON.stringify(settings) }),
  accessToken: () => request<AccessTokenInfo>("/settings/access-token"),
  regenerateAccessToken: () => request<AccessTokenInfo>("/settings/access-token/regenerate", { method: "POST" }),
  appApiSettings: () => request<AppApiSettings>("/settings/app-api"),
  setAppApiSettings: (settings: AppApiSettings) => request<AppApiSettings>("/settings/app-api", { method: "PUT", body: JSON.stringify(settings) }),
};
