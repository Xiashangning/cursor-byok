import { useSyncExternalStore } from "react";
import { api, updateCachedDisabledStates, type CursorHarnessStatus, type LlmCall, type Model, type ModelBatchUpdateItem, type ModelTargetInput, type Overview, type PluginDescriptor, type PluginModelDescriptor, type PluginRuntimeStatus, type PortSettings, type PortSettingsPatch } from "../api";
import * as pluginCache from "../api";
import { readDesktopSettings, updateDesktopSettings } from "../settings/desktopSettings";
import { appliedTheme, applyTheme, isThemeId, type ThemeId } from "../theme/theme";

export type AppSnapshot = {
  models: Model[];
  calls: LlmCall[];
  overview: Overview;
  detailed: boolean;
  ports: PortSettings;
  busy: boolean;
  error: string | null;
  theme: ThemeId;
  cursorHarness: CursorHarnessStatus | null;
  cursorBusy: boolean;
  pluginRuntime: PluginRuntimeStatus | null;
  plugins: PluginDescriptor[];
  accessTokenRequired: boolean;
};

let snapshot: AppSnapshot = {
  models: [],
  calls: [],
  overview: {
    metrics: {
      llm_calls: 0,
      successful_calls: 0,
      failed_calls: 0,
      token_usage: 0,
      prompt_tokens: 0,
      input_tokens: 0,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      output_tokens: 0,
    },
    token_usage_granularity: "day",
    token_usage_series: [],
  },
  detailed: false,
  ports: { proxy_port: 0, service_port: 0 },
  busy: false,
  error: null,
  theme: appliedTheme(),
  cursorHarness: null,
  cursorBusy: false,
  pluginRuntime: null,
  plugins: [],
  accessTokenRequired: false,
};

const listeners = new Set<() => void>();

function update(patch: Partial<AppSnapshot>) {
  const keys = Object.keys(patch) as (keyof AppSnapshot)[];
  if (keys.every((key) => Object.is(snapshot[key], patch[key]))) return;
  snapshot = { ...snapshot, ...patch };
  listeners.forEach((listener) => listener());
}

// Every caller publishes the complete plugin directory through one boundary.
// Keep write epochs: a user can toggle a model while this GET is in flight.
let pluginDirectoryGeneration = 0;
// Full-page refreshes also order their non-plugin fields and busy state.
let refreshGeneration = 0;
// A startup read must not overwrite a selection made while it was in flight.
let themeGeneration = 0;

function setError(cause: unknown) {
  update({ error: cause instanceof Error ? cause.message : String(cause) });
}

function clearError() {
  update({ error: null });
}

function errorStatus(cause: unknown): number | null {
  if (typeof cause !== "object" || cause === null) return null;
  const status = (cause as { status?: unknown }).status;
  return typeof status === "number" ? status : null;
}

/** Replace affected models with the server's canonical returned models in
 *  request order and drop replaced old hashes; never guess an identity hash. */
function adoptCanonicalModels(previousHashes: string[], canonical: Model[]) {
  const oldToNew = previousHashes.length === canonical.length
    ? new Map(previousHashes.map((hash, index) => [hash, canonical[index]]))
    : new Map<string, Model>();
  const affected = new Set(previousHashes);
  const next: Model[] = [];
  const used = new Set<string>();
  for (const model of snapshot.models) {
    const replacement = oldToNew.get(model.model_hash);
    if (replacement) {
      next.push(replacement);
      used.add(replacement.model_hash);
    } else if (!affected.has(model.model_hash)) {
      next.push(model);
      used.add(model.model_hash);
    }
  }
  for (const model of canonical) {
    if (!used.has(model.model_hash)) {
      next.push(model);
      used.add(model.model_hash);
    }
  }
  update({ models: next });
}

async function loadPluginDirectory() {
  const generation = ++pluginDirectoryGeneration;
  const epochs = pluginCache.disabledStateEpochs();
  clearError();
  try {
    const [plugins, disabledModels, disabledAccounts] = await Promise.all([
      api.plugins(),
      api.disabledPluginModels(),
      api.disabledPluginAccounts(),
    ]);
    const current = pluginCache.disabledStateEpochs();
    if (generation !== pluginDirectoryGeneration
      || epochs.models !== current.models || epochs.accounts !== current.accounts) return;
    updateCachedDisabledStates(disabledModels, disabledAccounts);
    update({ plugins });
  } catch (cause) {
    if (generation === pluginDirectoryGeneration) setError(cause);
  }
}

async function perform(task: () => Promise<void>) {
  clearError();
  try {
    await task();
  } catch (cause) {
    setError(cause);
  }
}

export const appStore = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  getSnapshot: () => snapshot,

  setAccessTokenRequired(required: boolean) {
    update({ accessTokenRequired: required });
  },

  async refresh() {
    const run = ++refreshGeneration;
    update({ busy: true });
    // Plugin failures do not discard the independently loaded page fields.
    const pluginDirectory = loadPluginDirectory();
    try {
      const [models, calls, overview, settings, ports, cursorHarness, pluginRuntime] = await Promise.all([
        api.models(),
        api.calls(),
        api.overview({ timezoneOffsetMinutes: new Date().getTimezoneOffset() }),
        api.observability(),
        api.ports(),
        api.cursorHarness(),
        api.pluginRuntime(),
      ]);
      // Only the newest full refresh publishes the shared snapshot; an older request
      // must not restore fields, hide the newer request, or clear its failure.
      if (run === refreshGeneration) {
        update({ models, calls, overview, detailed: settings.detailed, ports, cursorHarness, pluginRuntime });
      }
    } catch (cause) {
      if (run === refreshGeneration) setError(cause);
    } finally {
      await pluginDirectory;
      // The newest refresh stays busy until its catalog read settles, even when
      // an older refresh has already finished.
      if (run === refreshGeneration) update({ busy: false });
    }
  },

  async deleteModel(modelHash: string): Promise<boolean> {
    clearError();
    try {
      await api.deleteModel(modelHash);
    } catch (cause) {
      if (errorStatus(cause) === 404) {
        // The server already holds the authoritative post-deletion state.
        // Refresh models, Commit, and Calls, then keep the missing-model error.
        await appStore.refresh();
      }
      setError(cause);
      return false;
    }
    // The deletion has committed. Remove the stale target even if the separate
    // refresh fails, and let mounted Commit settings observe the model removal.
    update({ models: snapshot.models.filter((model) => model.model_hash !== modelHash) });
    void appStore.refresh();
    return true;
  },

  async initializeCursorCa() {
    update({ cursorBusy: true });
    clearError();
    try {
      const status = await api.initializeCursorCa();
      update({ cursorHarness: status });
      return status;
    } catch (cause) {
      setError(cause);
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async initializePluginRuntime() {
    clearError();
    try {
      const pluginRuntime = await api.initializePluginRuntime();
      update({ pluginRuntime });
      return pluginRuntime;
    } catch (cause) {
      setError(cause);
      return null;
    }
  },
  async refreshPluginRuntime() {
    try {
      const wasReady = snapshot.pluginRuntime?.state === "ready";
      const pluginRuntime = await api.pluginRuntime();
      update({ pluginRuntime });
      if (!wasReady && pluginRuntime.state === "ready") {
        // Runtime readiness uses the same complete directory publication.
        await loadPluginDirectory();
      }
      return pluginRuntime;
    } catch (cause) {
      setError(cause);
      return null;
    }
  },
  async cancelPluginRuntimeInitialization() {
    try {
      const pluginRuntime = await api.cancelPluginRuntimeInitialization();
      update({ pluginRuntime });
      return pluginRuntime;
    } catch (cause) {
      setError(cause);
      return null;
    }
  },
  async refreshPlugins() {
    await loadPluginDirectory();
  },
  /** Replace the matching model in the loaded plugin directory with the
   *  server's canonical save result before the follow-up directory sync. */
  adoptPluginModel(descriptor: PluginModelDescriptor) {
    let found = false;
    const plugins = snapshot.plugins.map((plugin) => {
      let pluginFound = false;
      const providers = plugin.providers.map((provider) => {
        const index = provider.models.findIndex((model) => model.id === descriptor.id);
        if (index < 0) return provider;
        pluginFound = true;
        const models = provider.models.slice();
        models[index] = descriptor;
        return { ...provider, models };
      });
      if (!pluginFound) return plugin;
      found = true;
      return { ...plugin, providers };
    });
    if (found) update({ plugins });
  },
  async setCursorEnabled(enabled: boolean) {
    update({ cursorBusy: true });
    clearError();
    try { update({ cursorHarness: await api.setCursorEnabled(enabled) }); }
    catch (cause) {
      setError(cause);
      try { update({ cursorHarness: await api.cursorHarness() }); }
      catch { /* Keep the last known status and the original operation error. */ }
    }
    finally { update({ cursorBusy: false }); }
  },
  async createModels(models: ModelTargetInput[]) {
    update({ cursorBusy: true });
    clearError();
    try {
      const created = await api.createModels(models);
      adoptCanonicalModels([], created);
      await appStore.refresh();
      return created;
    } catch (cause) {
      setError(cause);
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async updateCursorModel(hash: string, model: ModelTargetInput) {
    const updated = await appStore.updateCursorModels([{ current_hash: hash, input: model }]);
    return updated?.[0] ?? null;
  },
  async updateCursorModels(items: ModelBatchUpdateItem[]) {
    update({ cursorBusy: true });
    clearError();
    try {
      const updated = await api.updateModelsBatch(items);
      adoptCanonicalModels(items.map((item) => item.current_hash), updated);
      await appStore.refresh();
      return updated;
    } catch (cause) {
      setError(cause);
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async duplicateCursorModel(sourceHash: string, input: ModelTargetInput) {
    update({ cursorBusy: true });
    clearError();
    try {
      const created = await api.duplicateModel(sourceHash, input);
      adoptCanonicalModels([], [created]);
      await appStore.refresh();
      return created;
    } catch (cause) {
      setError(cause);
      return null;
    } finally { update({ cursorBusy: false }); }
  },
  async reorderCursorModels(modelHashes: string[]) {
    const staleOrderMessage = t("模型配置已发生变化，请刷新后重试");
    const previous = snapshot.models;
    const byHash = new Map(previous.map((model) => [model.model_hash, model]));
    if (modelHashes.length !== previous.length || new Set(modelHashes).size !== previous.length) {
      setError(staleOrderMessage);
      return false;
    }
    const reordered: Model[] = [];
    for (const [index, hash] of modelHashes.entries()) {
      const model = byHash.get(hash);
      if (!model) {
        setError(staleOrderMessage);
        return false;
      }
      reordered.push({ ...model, sort_order: index + 1 });
    }
    update({ models: reordered, cursorBusy: true });
    clearError();
    try {
      update({ models: await api.reorderModels(modelHashes) });
      return true;
    } catch (cause) {
      update({ models: previous });
      if (errorStatus(cause) === 409) {
        await appStore.refresh();
        setError(staleOrderMessage);
      } else {
        setError(cause);
      }
      return false;
    } finally {
      update({ cursorBusy: false });
    }
  },

  async refreshCalls() {
    try {
      update({ calls: await api.calls() });
    } catch (cause) {
      setError(cause);
    }
  },

  async openCallDetails(callId: string) {
    await perform(() => api.openCallDetails(callId));
  },
  async updateDetailed(detailed: boolean) {
    await perform(async () => update(await api.setObservability(detailed)));
  },
  async updatePorts(patch: PortSettingsPatch) {
    try {
      clearError();
      update({ ports: await api.patchPorts(patch) });
      return true;
    } catch (cause) {
      setError(cause);
      return false;
    }
  },
  async loadTheme() {
    const generation = ++themeGeneration;
    try {
      const settings = await readDesktopSettings();
      if (generation !== themeGeneration || !isThemeId(settings.theme)) return;
      applyTheme(settings.theme);
      update({ theme: settings.theme });
    } catch {
      // Keep the server-injected theme when the management API is unreachable.
    }
  },
  async selectTheme(theme: ThemeId) {
    themeGeneration++;
    applyTheme(theme);
    update({ theme });
    try {
      await updateDesktopSettings({ theme });
    } catch (cause) {
      setError(cause);
    }
  },
};

export function useAppStore() {
  return useSyncExternalStore(appStore.subscribe, appStore.getSnapshot);
}
