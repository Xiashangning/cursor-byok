import type { JsonValue } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { number, object, text } from "cursor-byok:json";
import type { ModelDefinition, ModelSupport } from "cursor-byok:model";
import {
  accountData,
  accountExpiring,
  accountHeaders,
  accountPrivateData,
  CHAT_BASE_URL,
  EXPIRED_MESSAGE,
  latestAccountData,
  sharedRefreshAccessToken,
} from "./resources.ts";

const MODELS_PATH = "/api/ide/v1/get_detail_param";
const OFFICIAL_MODELS_PATH = "/api/ide/v1/batch_get_detail_param";
const REMOTE_MODELS_URL = "https://solo.trae.cn/api/remote/v1/models?functions=" +
  [
    "solo_agent",
    "solo_agent_remote",
    "solo_work_remote",
    "solo_work_lite",
    "chat_v3",
    "solo_coder",
    "builder_v3",
    "chat",
    "inline_chat",
    "solo_agent_lite",
    "solo_design_lite",
    "solo_design_remote",
  ].join(",");
const OFFICIAL_FUNCTIONS = [
  "ui_builder_v2",
  "solo_coder",
  "chat_v3",
  "solo_builder",
  "builder_v3",
  "builder",
  "chat",
  "inline_chat",
  "git_ai",
  "custom_agent_generation",
  "utils",
  "code_reviewer",
  "code_review_summary",
  "solo_agent",
  "solo_agent_remote",
  "solo_work_remote",
  "solo_agent_lite",
  "solo_work_lite",
  "solo_design_lite",
  "solo_design_remote",
  "multimodal",
  "system_diagnosis",
];

/** 请求名单的聊天 function,按优先级排列(先到先得)。 */
const DIRECTORY_FUNCTIONS = [
  "solo_work_remote",
  "solo_work_lite",
  "solo_agent_remote",
  "chat_v3",
  "solo_coder",
] as const;

/**
 * 解析单个 function 的 `get_detail_param` 响应为可聊天模型行。只保留预置聊天模型:
 * `usage === "chat_completion"` 且 `config_source === 1`,排除账号自定义模型和
 * Trae 内部辅助配置(摘要、标题生成等)。
 */
export function parseDirectoryModels(
  body: string,
  fn: string,
): ModelDefinition[] {
  let document: unknown;
  try {
    document = JSON.parse(body);
  } catch {
    throw new Error("invalid JSON");
  }
  const list = object(document)?.["config_info_list"];
  const rows = Array.isArray(list) ? list : [];
  const models: ModelDefinition[] = [];
  for (const raw of rows) {
    const config = object(raw);
    if (!config) continue;
    const id = text(config["config_name"]);
    if (!id) continue;
    if (text(config["usage"]) !== "chat_completion") continue;
    if (number(config["config_source"]) !== 1) continue;
    const displayName = text(
      object(config["display_config"])?.["display_name"],
    );
    if (
      !displayName || displayName === "-" || displayName === id ||
      (!displayName.includes(" ") && displayName.includes("_"))
    ) continue;
    const details = config["model_detail_list"];
    const detail = object(Array.isArray(details) ? details[0] : null);
    const maxOutput = number(detail?.["max_tokens"]);
    models.push({
      id,
      displayName,
      ...(maxOutput !== null && Number.isInteger(maxOutput) && maxOutput > 0
        ? { maxOutputTokens: maxOutput }
        : {}),
      privateData: {
        function: fn,
        contextTokens: number(detail?.["prompt_max_tokens"]),
      },
    });
  }
  return models;
}

type RemoteModel = {
  id: string;
  name: string;
  contextTokens: number | null;
  maxContextTokens: number | null;
  images: boolean;
  function: string | null;
  consumptionRate?: number;
};

function consumptionRate(value: unknown): number | undefined {
  let features: Record<string, unknown> | null;
  try {
    features = object(typeof value === "string" ? JSON.parse(value) : value);
  } catch {
    return undefined;
  }
  const consumption = object(features?.["consumption_rate"]);
  const rate = object(consumption?.["data"])?.["rate"];
  return consumption?.["enable"] === true && typeof rate === "number" &&
      Number.isFinite(rate) && rate >= 0
    ? rate
    : undefined;
}

export function parseRemoteModels(body: string): RemoteModel[] {
  const list = object(JSON.parse(body))?.["data"];
  const groups = object(list)?.["list"];
  const models: RemoteModel[] = [];
  const byId = new Map<string, number>();
  for (const raw of Array.isArray(groups) ? groups : []) {
    const group = object(raw);
    const fn = text(group?.["function"]) ?? null;
    const rows = group?.["models"];
    for (const rawModel of Array.isArray(rows) ? rows : []) {
      const model = object(rawModel);
      const id = text(model?.["name"]);
      if (!id) continue;
      const windows = object(model?.["context_window_tokens"]);
      const contextTokens = number(windows?.["dev"]);
      const maxContextTokens = model?.["max_mode"] === true ? number(windows?.["max"]) : null;
      const existing = byId.get(id.toLowerCase());
      if (existing !== undefined) {
        const current = models[existing];
        current.contextTokens = current.contextTokens === null
          ? contextTokens
          : contextTokens === null
          ? current.contextTokens
          : Math.max(current.contextTokens, contextTokens);
        current.maxContextTokens = current.maxContextTokens ?? maxContextTokens;
        current.images ||= model?.["multimodal"] === true;
        if (
          !DIRECTORY_FUNCTIONS.includes(
            current.function as typeof DIRECTORY_FUNCTIONS[number],
          )
        ) {
          current.function = fn;
          current.consumptionRate = consumptionRate(model?.["features"]);
        }
        continue;
      }
      byId.set(id.toLowerCase(), models.length);
      models.push({
        id,
        name: text(model?.["display_name"]) ?? id,
        contextTokens,
        maxContextTokens,
        images: model?.["multimodal"] === true,
        function: fn,
        ...(consumptionRate(model?.["features"]) !== undefined
          ? { consumptionRate: consumptionRate(model?.["features"]) }
          : {}),
      });
    }
  }
  return models;
}

/** 把用户可见目录与聊天实际使用的 wire id/function 合并。 */
export function mergeModelDirectory(
  remote: RemoteModel[],
  wire: ModelDefinition[],
): ModelDefinition[] {
  const byId = new Map(wire.map((model) => [model.id.toLowerCase(), model]));
  const byName = new Map(
    wire.map((model) => [model.displayName.toLowerCase(), model]),
  );
  const models: ModelDefinition[] = [];
  const usedWire = new Set<ModelDefinition>();
  const claimed = new Map<string, number>();
  const key = (value: string) => value.trim().toLowerCase();
  const claim = (model: ModelDefinition) => {
    claimed.set(
      key(model.displayName),
      Math.max(
        claimed.get(key(model.displayName)) ?? 0,
        number(object(model.privateData)?.["contextTokens"]) ?? 0,
      ),
    );
  };
  for (const model of remote) {
    const match = byId.get(key(model.id)) ?? byName.get(key(model.name));
    if (match) usedWire.add(match);
    const callable = match?.privateData && text(object(match.privateData)?.["function"]) &&
        DIRECTORY_FUNCTIONS.includes(
          text(
            object(match.privateData)?.["function"],
          ) as typeof DIRECTORY_FUNCTIONS[number],
        )
      ? object(match.privateData)
      : { function: model.function };
    const result: ModelDefinition = {
      id: model.id,
      displayName: model.name,
      ...(match?.maxOutputTokens !== undefined ? { maxOutputTokens: match.maxOutputTokens } : {}),
      ...(model.maxContextTokens !== null || model.contextTokens !== null
        ? {
          contextOptions: [
            ...new Set(
              [model.contextTokens, model.maxContextTokens].filter((value) =>
                value !== null && value > 0
              ),
            ),
          ].map(String),
        }
        : {}),
      capabilities: { images: model.images },
      privateData: {
        ...callable,
        ...(match?.id && match.id !== model.id ? { configName: match.id } : {}),
        contextTokens: model.contextTokens,
        ...(model.consumptionRate !== undefined ? { consumptionRate: model.consumptionRate } : {}),
      },
    };
    models.push(result);
    claim(result);
  }
  const remoteIds = new Set(remote.map((model) => key(model.id)));
  for (const model of wire) {
    if (remoteIds.has(key(model.id)) || usedWire.has(model)) continue;
    const name = key(model.displayName);
    const contextTokens = number(object(model.privateData)?.["contextTokens"]) ?? 0;
    if (claimed.has(name) && contextTokens <= (claimed.get(name) ?? 0)) {
      continue;
    }
    const displayName = claimed.has(name)
      ? `${model.displayName} (${model.id})`
      : model.displayName;
    const result = { ...model, displayName };
    models.push(result);
    claim(result);
  }
  return models;
}

type OfficialChannel = { function: string; usage: string; invisible: boolean };

/** 可见性按 config/function 判定,不是全局下线标记。 */
export function parseOfficialRoster(
  body: string,
): Map<string, OfficialChannel[]> {
  const groups = object(JSON.parse(body))?.["function_configs"];
  const roster = new Map<string, OfficialChannel[]>();
  for (const raw of Array.isArray(groups) ? groups : []) {
    const group = object(raw);
    const fn = text(group?.["function"]);
    if (!fn) continue;
    const rows = group?.["config_info_list"];
    for (const item of Array.isArray(rows) ? rows : []) {
      const config = object(item);
      const id = text(config?.["config_name"]);
      if (!id) continue;
      const channel = {
        function: fn,
        usage: text(config?.["usage"]) ?? "",
        invisible: config?.["is_invisible_to_user"] === true,
      };
      const key = id.toLowerCase();
      const channels = roster.get(key) ?? [];
      if (!channels.some((entry) => entry.function === fn)) {
        channels.push(channel);
      }
      roster.set(key, channels);
    }
  }
  return roster;
}

/** 只隐藏明确的内部行;IDE 在别的聊天通道展示的行要重新挂载。 */
export function applyOfficialRoster(
  models: ModelDefinition[],
  roster: Map<string, OfficialChannel[]>,
): ModelDefinition[] {
  const kept: ModelDefinition[] = [];
  for (const model of models) {
    const entries = roster.get(
      (text(object(model.privateData)?.["configName"]) ?? model.id)
        .toLowerCase(),
    ) ?? [];
    const callable = entries.filter((entry) =>
      (entry.usage === "" || entry.usage === "chat_completion") &&
      DIRECTORY_FUNCTIONS.includes(
        entry.function as typeof DIRECTORY_FUNCTIONS[number],
      )
    );
    const own = text(object(model.privateData)?.["function"]);
    const current = callable.find((entry) => entry.function === own);
    const shown = callable.filter((entry) => !entry.invisible);
    if (callable.length > 0 && shown.length === 0) continue;
    if (current && !current.invisible) {
      kept.push(model);
      continue;
    }
    const target = DIRECTORY_FUNCTIONS.find((fn) => shown.some((entry) => entry.function === fn));
    if (target) {
      kept.push({
        ...model,
        privateData: { ...object(model.privateData), function: target },
      });
    } else {
      kept.push(model);
    }
  }
  return kept;
}

export const traeModels: ModelSupport = {
  notes({ models }) {
    return Promise.resolve(models.flatMap((model) => {
      const rate = object(model.privateData)?.["consumptionRate"];
      if (typeof rate !== "number" || !Number.isFinite(rate) || rate < 0) return [];
      return [{
        modelId: model.id,
        text: { "en-US": `${rate}x credit cost`, "zh-CN": `${rate}x 积分消耗` },
      }];
    }));
  },

  async list({ resource }, context): Promise<ModelDefinition[]> {
    if (!resource) {
      throw new Error("add a Trae account before listing Trae models");
    }
    const stored = accountData(resource);
    let account = latestAccountData(resource.id, stored);
    if (accountExpiring(account)) {
      const refreshed = await sharedRefreshAccessToken(
        resource.id,
        account,
        context,
      );
      if (!refreshed) throw new Error(EXPIRED_MESSAGE);
      account = refreshed;
    }
    const rotated = account !== stored;
    const byId = new Map<string, ModelDefinition>();
    const failures: string[] = [];
    const remote = await context.network.fetch(REMOTE_MODELS_URL, {
      headers: {
        "authorization": `Cloud-IDE-JWT ${account.accessToken}`,
        "content-type": "application/json",
        "x-trae-client-type": "web",
        "x-trae-user-timezone": "Asia/Shanghai",
        "x-preferred-language": "zh-cn",
        "referer": "https://solo.trae.cn/",
        "user-agent": "Mozilla/5.0",
      },
    });
    if (!isSuccess(remote.status)) {
      throw new Error(`Trae model directory failed (HTTP ${remote.status})`);
    }
    const remoteModels = parseRemoteModels(remote.body);
    for (const fn of DIRECTORY_FUNCTIONS) {
      try {
        const response = await context.network.fetch(
          `${CHAT_BASE_URL}${MODELS_PATH}`,
          {
            method: "POST",
            headers: accountHeaders(account),
            body: JSON.stringify({
              function: fn,
              config_names: null,
              need_prompt: false,
              current_config_info: null,
              poly_prompt: true,
              mode_type: null,
              agent_type: null,
            }),
          },
        );
        if (!isSuccess(response.status)) {
          throw new Error(
            `HTTP ${response.status}: ${response.body.slice(0, 500)}`,
          );
        }
        // 第一个列出某 config_name 的 function 拥有它:聊天调用必须回放该
        // function,模型才会被服务。
        for (const model of parseDirectoryModels(response.body, fn)) {
          if (!byId.has(model.id)) byId.set(model.id, model);
        }
      } catch (error) {
        // 单个 function 失败不能连累其他名单。
        failures.push(
          `${fn}: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
    }
    let models = mergeModelDirectory(remoteModels, [...byId.values()]);
    if (models.length === 0) {
      throw new Error(
        failures.length > 0
          ? `Trae model directory failed (${failures.join("; ")})`
          : "Trae model directory returned no models",
      );
    }
    try {
      const response = await context.network.fetch(
        `${CHAT_BASE_URL}${OFFICIAL_MODELS_PATH}`,
        {
          method: "POST",
          headers: accountHeaders(account),
          body: JSON.stringify({
            functions: OFFICIAL_FUNCTIONS,
            agent_type: "",
            current_config_info: { config_name: "", is_custom_model: false },
            mode_type: 0,
            access_type: 0,
            ab_force_vids: "",
            ab_autotest_advanced_mode: 0,
            show_custom_model: true,
          }),
        },
      );
      if (isSuccess(response.status)) {
        models = applyOfficialRoster(
          models,
          parseOfficialRoster(response.body),
        );
      }
    } catch {
      // 可选的 IDE 可见性索引失败不能丢弃已可用的 wire 名单。
    }
    if (models.length === 0) {
      throw new Error("Trae model directory returned no visible models");
    }
    return models.map((model) => ({
      ...model,
      privateData: {
        ...(rotated ? accountPrivateData(account) : {}),
        ...object(model.privateData) as Record<string, JsonValue>,
      },
    }));
  },
};
