/**
 * Qoder 模型目录与官方文案。
 *
 * 每个 Qoder 客户端背后的目录都是签名的网关端点;IDE 端点(api2-v2)没有列表路由。
 * 每次列模型发一次签名 GET 即可,因此插件不内置静态模型表。官方文案来自 IDE
 * 文本服务:扁平的 `modelSelector.item.<model key>` 命名空间,按发布版本缓存 OSS JSON。
 */
import type { JsonValue, LocalizedText, PluginContext } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { object, text } from "cursor-byok:json";
import type { ModelDefinition, ModelSupport } from "cursor-byok:model";
import { type CosyIdentity, cosySession } from "./sign.ts";
import { accountData, cosyIdentity } from "./resources.ts";

const HOSTS = [
  "https://api1.qoder.sh",
  "https://api2.qoder.sh",
  "https://api3.qoder.sh",
];
const CATALOG_PATH = "/algo/api/v2/model/list?Encode=1";

const VERSION_URL = "https://center.qoder.sh/ide-text/latest?namespace=qoder-ide";
const ITEM_PREFIX = "modelSelector.item.";
const MARKDOWN_SUFFIX = ".markdownDescription";
const DESCRIPTION_SUFFIX = ".description";

export type CatalogModel = {
  key: string;
  displayName: string;
  /** 支持图片输入(`is_vl`)。 */
  images: boolean;
  /** 推理模型(`is_reasoning`)。 */
  reasoning: boolean;
  /** 完整上游条目,存进模型快照的 privateData。 */
  entry: JsonValue;
};

export function parseCatalog(body: string): CatalogModel[] {
  const payload = object(JSON.parse(body));
  const entries = payload?.chat;
  if (!Array.isArray(entries)) {
    throw new Error("Qoder model catalog has no chat scene");
  }
  const models: CatalogModel[] = [];
  for (const raw of entries) {
    const entry = object(raw);
    const key = text(entry?.key);
    // 网关会列出 enable: false 的条目,但它们不可选。
    if (!key || entry?.enable === false) continue;
    models.push({
      key,
      displayName: text(entry?.display_name) ?? key,
      images: entry?.is_vl === true,
      reasoning: entry?.is_reasoning === true,
      entry: raw as JsonValue,
    });
  }
  return models;
}

/** 拉签名目录;网关主机之间依次回退。 */
async function fetchCatalog(
  identity: CosyIdentity,
  context: PluginContext,
): Promise<CatalogModel[]> {
  const session = await cosySession(identity);
  // 只要签名覆盖同一个(空)body,裸 GET 即可;CLI 发 "{}" 只是因为它总是编码。
  const body = "";
  let failure: Error | null = null;
  for (const host of HOSTS) {
    const url = host + CATALOG_PATH;
    const signed = session.sign(body, url);
    try {
      const response = await context.network.fetch(url, {
        method: "GET",
        headers: { ...signed.headers, accept: "application/json" },
      });
      if (!isSuccess(response.status)) {
        failure = new Error(
          `Qoder model catalog failed (HTTP ${response.status}): ${response.body.slice(0, 200)}`,
        );
        continue;
      }
      return parseCatalog(response.body);
    } catch (error) {
      failure = error instanceof Error ? error : new Error(String(error));
    }
  }
  throw failure ?? new Error("Qoder model catalog is unavailable");
}

/** 单个目录 key 的官方文案。 */
export type ModelText = {
  /** 官方名称;缺失时用目录展示名。 */
  displayName?: string;
  /** 官方介绍(markdown),与 `.description` 内容相同。 */
  description?: string;
};

type CachedTexts = { version: string; texts: Map<string, ModelText> };

let textsCache: CachedTexts | null = null;

/** 单个模型 key 的介绍:优先 markdown,再退回短文本。 */
function blurb(locale: Record<string, unknown>, key: string): string | null {
  return text(locale[ITEM_PREFIX + key + MARKDOWN_SUFFIX]) ??
    text(locale[ITEM_PREFIX + key + DESCRIPTION_SUFFIX]);
}

/** 从 OSS locale JSON 提取每个模型的文案,中文优先。 */
export function parseModelTexts(body: string): Map<string, ModelText> {
  const payload = object(JSON.parse(body)) ?? {};
  const zh = object(payload.zh) ?? {};
  const en = object(payload.en) ?? {};
  const keys = new Set<string>();
  for (const locale of [zh, en]) {
    for (const key of Object.keys(locale)) {
      if (!key.startsWith(ITEM_PREFIX)) continue;
      const rest = key.slice(ITEM_PREFIX.length);
      const dot = rest.indexOf(".");
      // `.functionSwitch.highspeed.description` 这类槽位键不是模型文案。
      if (dot < 0) keys.add(rest);
      else if (
        rest.slice(dot) === MARKDOWN_SUFFIX ||
        rest.slice(dot) === DESCRIPTION_SUFFIX
      ) {
        keys.add(rest.slice(0, dot));
      }
    }
  }
  const texts = new Map<string, ModelText>();
  for (const key of keys) {
    const displayName = text(zh[ITEM_PREFIX + key]) ??
      text(en[ITEM_PREFIX + key]);
    const description = blurb(zh, key) ?? blurb(en, key);
    if (!displayName && !description) continue;
    texts.set(key, {
      ...(displayName ? { displayName } : {}),
      ...(description ? { description } : {}),
    });
  }
  return texts;
}

/**
 * 目录 key 对应的文案。文本服务不可达或 OSS 对象缺失时返回空:
 * 文案只装饰列表,永远不因此让列表失败。
 */
async function fetchModelTexts(
  context: PluginContext,
): Promise<Map<string, ModelText>> {
  const empty = new Map<string, ModelText>();
  try {
    const response = await context.network.fetch(VERSION_URL, {
      headers: { accept: "application/json" },
    });
    if (!isSuccess(response.status)) return empty;
    const pointer = object(object(JSON.parse(response.body))?.data) ?? {};
    const version = text(pointer.version);
    const ossUrl = text(pointer.ossUrl);
    if (!version || !ossUrl) return empty;
    if (textsCache?.version === version) return textsCache.texts;
    const oss = await context.network.fetch(ossUrl, {
      headers: { accept: "application/json" },
    });
    if (!isSuccess(oss.status)) return empty;
    const texts = parseModelTexts(oss.body);
    textsCache = { version, texts };
    return texts;
  } catch {
    return empty;
  }
}

/** 目录价格必须是真正的 JSON 数字,数值字符串不算。 */
function jsonNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

/**
 * 限免 / 额度倍率 / 促销摘要,作为本地化备注。宿主每 60 秒随额度一起刷新,
 * 以独立的下划线提示行展示,不写进可编辑备注。
 */
function noteParts(entry: JsonValue | undefined): LocalizedText | null {
  const model = object(entry) ?? {};
  const free = model.is_free === true;
  const price = jsonNumber(model.price_factor);
  const promotion = object(model.promotion);
  const promotionText = (locale: "en-US" | "zh-CN") => {
    const key = locale === "zh-CN" ? "zh" : "en";
    return text(object(promotion?.description)?.[key]) ??
      text(object(promotion?.badge)?.[key]);
  };
  const parts = (locale: "en-US" | "zh-CN"): string[] => {
    const parts: string[] = [];
    if (free) parts.push(locale === "zh-CN" ? "限免" : "Free");
    if (price !== null && !free) {
      parts.push(
        locale === "zh-CN" ? `${price}x 积分消耗` : `${price}x credit cost`,
      );
    }
    const promo = promotionText(locale) ??
      promotionText(locale === "zh-CN" ? "en-US" : "zh-CN");
    if (promo) parts.push(promo);
    return parts;
  };
  const zh = parts("zh-CN");
  if (zh.length === 0) return null;
  return { "en-US": parts("en-US").join(" · "), "zh-CN": zh.join(" · ") };
}

const EFFORT_ORDER = ["minimal", "low", "medium", "high", "xhigh", "max"];

/** 账号可为该模型选择的思考档位与上下文窗口,直接取自目录条目;桌面端覆盖仍优先。 */
export function catalogOptions(entry: JsonValue): {
  effortOptions: string[];
  contextOptions: string[];
} {
  const model = object(entry) ?? {};
  const windows = new Map<string, number>();
  for (
    const [label, value] of Object.entries(object(model.context_config) ?? {})
  ) {
    const name = label.trim().toLowerCase();
    if (!name) continue;
    const tokens = jsonNumber(object(value)?.token_count);
    windows.set(name, tokens ?? windows.get(name) ?? Number.MAX_SAFE_INTEGER);
  }
  const contextOptions = [...windows.entries()]
    .sort((left, right) => left[1] - right[1])
    .map(([name]) => name);

  const efforts = Object.keys(
    object(object(model.thinking_config)?.enabled)?.efforts ?? {},
  )
    .map((effort) => effort.trim().toLowerCase())
    .filter(Boolean);
  const effortOptions = [
    ...EFFORT_ORDER.filter((effort) => efforts.includes(effort)),
    ...efforts.filter((effort) => !EFFORT_ORDER.includes(effort)).sort(),
  ];
  return { effortOptions, contextOptions };
}

/**
 * 目录每次列模型都从 Qoder 现拉,模型增减与官方客户端一致。官方文案负责命名并
 * 领衔提示;限免/倍率摘要走动态 notes,随额度刷新而不是冻进可编辑备注。
 * 上游条目存进 privateData,聊天请求复用其中的能力字段。
 */
export const qoderModels: ModelSupport = {
  async list({ resource }, context): Promise<ModelDefinition[]> {
    if (!resource) {
      throw new Error("add a Qoder account before listing Qoder models");
    }
    const data = accountData(resource);
    const [catalog, texts] = await Promise.all([
      fetchCatalog(cosyIdentity(data), context),
      fetchModelTexts(context),
    ]);
    return catalog.map((model) => {
      const official = texts.get(model.key);
      const { effortOptions, contextOptions } = catalogOptions(model.entry);
      return {
        id: model.key,
        displayName: official?.displayName ?? model.displayName,
        ...(official?.description ? { description: official.description } : {}),
        ...(effortOptions.length > 0 ? { effortOptions } : {}),
        ...(contextOptions.length > 0 ? { contextOptions } : {}),
        capabilities: { images: model.images },
        privateData: model.entry,
      };
    });
  },

  /** 限免 / 额度倍率 / 促销文案:从已同步的模型快照 privateData 派生,不再拉上游。 */
  notes({ models }) {
    return Promise.resolve(
      models.flatMap((model) => {
        const note = noteParts(model.privateData);
        return note ? [{ modelId: model.id, text: note }] : [];
      }),
    );
  },
};
