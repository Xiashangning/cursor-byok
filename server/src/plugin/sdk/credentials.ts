import { decodeJwtPayload, firstText, jwtClaim, jwtDisplayName, object, tokenFingerprint } from "./json.ts";
import type { ResourceDraft, ResourceImportFile, ResourceImportSupport } from "./resource.ts";

/**
 * 凭证 JSON 导入的通用解析:许多 CLI 工具把账号凭证存成
 * { accounts: [...] } 形状,字段拼写各不相同(snake_case/camelCase)。
 * 这里统一递归收集 access/refresh token,插件再按自己的形状落库。
 */
export type CredentialCandidate = {
  accessToken: string;
  refreshToken: string | null;
  /** 额外发现的账号标识(如 ChatGPT account_id);收集器总是写入,手工构造可省略。 */
  accountId?: string | null;
  /** 条目中的 id_token;插件可据此补充展示名等声明。 */
  idToken?: string | null;
  displayName: string | null;
};

const ACCESS_TOKEN_KEYS = ["access_token", "accessToken", "token", "key"];
const REFRESH_TOKEN_KEYS = ["refresh_token", "refreshToken"];
const ACCOUNT_ID_KEYS = ["account_id", "accountId", "chatgpt_account_id"];
const ID_TOKEN_KEYS = ["id_token", "idToken"];
const NAME_KEYS = ["email", "display_name", "displayName", "name"];

/**
 * 递归收集凭证条目:数组逐层展开;accounts/credentials/items 嵌套下钻;
 * disabled 条目跳过;token 字段优先读 tokens 子对象,再读条目本身。
 * envKey 允许凭证文件用环境变量名(如 OPENAI_API_KEY)存放 token。
 */
export function collectCredentials(
  value: unknown,
  output: CredentialCandidate[],
  envKey?: string,
): void {
  if (Array.isArray(value)) {
    for (const item of value) collectCredentials(item, output, envKey);
    return;
  }
  const item = object(value);
  if (!item || item.disabled === true) return;
  for (const key of ["accounts", "credentials", "items"]) {
    if (Array.isArray(item[key])) {
      collectCredentials(item[key], output, envKey);
      return;
    }
  }
  const tokens = object(item.tokens) ?? item;
  const accessToken = firstText(tokens, ACCESS_TOKEN_KEYS) ??
    firstText(item, envKey ? [...ACCESS_TOKEN_KEYS, envKey] : ACCESS_TOKEN_KEYS);
  if (!accessToken) return;
  output.push({
    accessToken,
    refreshToken: firstText(tokens, REFRESH_TOKEN_KEYS) ?? firstText(item, REFRESH_TOKEN_KEYS),
    accountId: firstText(tokens, ACCOUNT_ID_KEYS) ?? firstText(item, ACCOUNT_ID_KEYS),
    idToken: firstText(tokens, ID_TOKEN_KEYS) ?? firstText(item, ID_TOKEN_KEYS),
    displayName: firstText(item, NAME_KEYS) ?? firstText(tokens, NAME_KEYS),
  });
}

/** 逐文件解析凭证 JSON;单文件问题记入 warnings,不中断整次导入。 */
export function parseCredentialFiles(
  files: ResourceImportFile[],
  providerName: string,
  envKey?: string,
): { credentials: CredentialCandidate[]; warnings: string[] } {
  const credentials: CredentialCandidate[] = [];
  const warnings: string[] = [];
  for (const file of files) {
    let content: unknown;
    try {
      content = JSON.parse(file.content);
    } catch {
      warnings.push(`${file.name}: not valid JSON`);
      continue;
    }
    const found: CredentialCandidate[] = [];
    collectCredentials(content, found, envKey);
    if (found.length === 0) {
      warnings.push(`${file.name}: no ${providerName} access token found`);
      continue;
    }
    credentials.push(...found);
  }
  return { credentials, warnings };
}

/**
 * JWT 访问令牌的账号标识:去重键取 sub → email → 令牌指纹,
 * 展示名取 email → preferred_username → name;都没有时回退到
 * fallbackDisplayName,缺省用去重键本身。
 */
export async function jwtAccountIdentity(
  accessToken: string,
  keyPrefix: string,
  fallbackDisplayName?: string,
): Promise<{ key: string; displayName: string }> {
  const payload = decodeJwtPayload(accessToken);
  const identity = jwtClaim(payload, "sub") ??
    jwtClaim(payload, "email") ??
    await tokenFingerprint(accessToken);
  return {
    key: `${keyPrefix}:${identity}`,
    displayName: jwtDisplayName(accessToken) ?? fallbackDisplayName ?? identity,
  };
}

type AccountImportBase = {
  /** 资源名,用于导入入口的双语文案,如 "Codex"。 */
  providerName: string;
  /** 凭证文件里允许存放 token 的环境变量名,如 "OPENAI_API_KEY"。 */
  envKey?: string;
  /** 生成草稿前修正原始凭证条目,如从 id_token 补展示名。 */
  prepare?: (credentials: CredentialCandidate[]) => void;
};

export type AccountImportOptions =
  | (AccountImportBase & {
    /** 原始凭证文件条目 → 草稿,如 Codex auth.json。 */
    draft: (credential: CredentialCandidate) => Promise<ResourceDraft>;
  })
  | (AccountImportBase & {
    /** 批量导出 { accounts: [...] } 条目 → 草稿。 */
    restore: (account: Record<string, unknown>) => Promise<ResourceDraft>;
  });

/**
 * 插件账号导入的标准实现,统一支持两种 JSON:
 * - 原始凭证文件:递归收集 access/refresh token,逐条交给 draft;
 * - 批量导出文件 { accounts: [...] }:条目原样交给 restore。
 * 单文件或单条目问题只进 warnings。
 */
export function accountImportSupport(options: AccountImportOptions): ResourceImportSupport {
  const { providerName, envKey, prepare } = options;
  return {
    displayName: {
      "en-US": `Import ${providerName} accounts`,
      "zh-CN": `导入 ${providerName} 账号`,
    },
    description: {
      "en-US": `Import ${providerName} JSON account files.`,
      "zh-CN": `导入 ${providerName} JSON 账号文件。`,
    },
    accept: [".json"],
    multiple: true,
    parse: async (files: ResourceImportFile[]) => {
      if ("restore" in options) {
        const { restore } = options;
        const resources: ResourceDraft[] = [];
        const warnings: string[] = [];
        for (const file of files) {
          let content: unknown;
          try {
            content = JSON.parse(file.content);
          } catch {
            warnings.push(`${file.name}: not valid JSON`);
            continue;
          }
          const accounts = object(content)?.accounts;
          if (!Array.isArray(accounts)) {
            warnings.push(`${file.name}: missing accounts array`);
            continue;
          }
          for (const [index, value] of accounts.entries()) {
            const account = object(value);
            if (!account) {
              warnings.push(`${file.name}: account ${index + 1} is not an object`);
              continue;
            }
            try {
              resources.push(await restore(account));
            } catch (error) {
              warnings.push(
                `${file.name}: account ${index + 1} is invalid: ${error instanceof Error ? error.message : String(error)}`,
              );
            }
          }
        }
        if (resources.length === 0) {
          throw new Error(warnings.join("; ") || "file does not contain accounts");
        }
        return { resources, ...(warnings.length > 0 ? { warnings } : {}) };
      }

      const { credentials, warnings } = parseCredentialFiles(files, providerName, envKey);
      if (credentials.length === 0) {
        throw new Error(warnings.join("; ") || "credential JSON does not contain an access token");
      }
      prepare?.(credentials);
      return {
        resources: await Promise.all(credentials.map(options.draft)),
        ...(warnings.length > 0 ? { warnings } : {}),
      };
    },
  };
}
