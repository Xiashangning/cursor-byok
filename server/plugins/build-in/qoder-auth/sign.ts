/**
 * Qoder `/algo` 端点的 COSY 签名。
 *
 * Qoder 的 CLI 网关(api1/api2/api3.qoder.sh)对未签名请求返回
 * "Signature invalid"。方案移植自官方客户端的社区参考实现:
 *
 *   tempKey = 16 个随机 ASCII 字符
 *   cosyKey = base64(RSA-PKCS1v1.5(tempKey))        // 服务端 RSA 公钥
 *   info    = base64(AES-128-CBC(key = iv = tempKey, sorted-compact(identity)))
 *   payload = base64(sorted-compact({cosyVersion, ideVersion, info, requestId, version}))
 *   sig     = md5(payload + "\n" + cosyKey + "\n" + date + "\n" + body + "\n" + path)
 *   Authorization = "Bearer COSY." + payload + "." + sig
 *
 * `path` 是去掉 "/algo" 前缀的请求路径,`body` 是实际发送的 custom-base64 请求体;
 * GET 也必须携带与签名时相同的 body。
 */
import type { JsonValue } from "cursor-byok:plugin";

const COSY_VERSION = "1.1.64";
const CUSTOM_ALPHABET = "_doRTgHZBKcGVjlvpC,@aFSx#DPuNJme&i*MzLOEn)sUrthbf%Y^w.(kIQyXqWA!";
const STANDARD_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const CUSTOM_PAD = "$";

const TO_CUSTOM = new Map<string, string>();
const TO_STANDARD = new Map<string, string>();
for (let index = 0; index < 64; index++) {
  TO_CUSTOM.set(STANDARD_ALPHABET[index], CUSTOM_ALPHABET[index]);
  TO_STANDARD.set(CUSTOM_ALPHABET[index], STANDARD_ALPHABET[index]);
}
TO_CUSTOM.set("=", CUSTOM_PAD);
TO_STANDARD.set(CUSTOM_PAD, "=");

// Qoder 服务端公钥(SPKI PEM,1024 位)与 RSA 指数。
const RSA_N = BigInt(
  "0xc0f22307e5cd362e296bb04470f6de8fbf935ce24e8fcf511a0e2701329769c4a76e499bb938036a52af1eaf818cf79a2600620e3ce87e371d2ca6d8580360" +
    "6a1b3fa5e874643c9ed2db7e85673ef7227fca56e2e7c08f0927609bb896a9f24be1782099a66016a5bfdc3f1ff756bfc9e88d7b5dc5be30bf45a0223a00ebcecf",
);
const RSA_E = 65537n;

const encoder = new TextEncoder();

function base64(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function fromBase64(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index++) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

function concat(parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((sum, part) => sum + part.length, 0);
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    merged.set(part, offset);
    offset += part.length;
  }
  return merged;
}

function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

/** Qoder 请求体使用的 custom base64 变体。 */
export function qoderEncode(plain: Uint8Array | string): string {
  const bytes = typeof plain === "string" ? encoder.encode(plain) : plain;
  const standard = base64(bytes);
  const rotate = Math.floor(standard.length / 3);
  const rearranged = standard.slice(standard.length - rotate) +
    standard.slice(rotate, standard.length - rotate) +
    standard.slice(0, rotate);
  let encoded = "";
  for (const character of rearranged) {
    const mapped = TO_CUSTOM.get(character);
    if (mapped === undefined) {
      throw new Error(`custom base64 alphabet is missing '${character}'`);
    }
    encoded += mapped;
  }
  return encoded;
}

/** `qoderEncode` 的逆运算;测试与诊断使用。 */
export function qoderDecode(encoded: string): Uint8Array {
  let standard = "";
  for (const character of encoded) {
    const mapped = TO_STANDARD.get(character);
    if (mapped === undefined) {
      throw new Error(`custom base64 alphabet is missing '${character}'`);
    }
    standard += mapped;
  }
  const rotate = Math.floor(standard.length / 3);
  const head = standard.slice(0, rotate);
  const middle = standard.slice(rotate, standard.length - rotate);
  const tail = standard.slice(standard.length - rotate);
  return fromBase64(tail + middle + head);
}

/** 对字节或 UTF-8 文本求 MD5,小写十六进制;WebCrypto 没有 MD5。 */
export function md5Hex(input: Uint8Array | string): string {
  const message = typeof input === "string" ? encoder.encode(input) : input;
  const padded = new Uint8Array((((message.length + 8) >> 6) + 1) << 6);
  padded.set(message);
  padded[message.length] = 0x80;
  const view = new DataView(padded.buffer);
  const bits = message.length * 8;
  view.setUint32(padded.length - 8, bits >>> 0, true);
  view.setUint32(padded.length - 4, Math.floor(bits / 0x1_0000_0000), true);

  const shifts = [
    7,
    12,
    17,
    22,
    7,
    12,
    17,
    22,
    7,
    12,
    17,
    22,
    7,
    12,
    17,
    22,
    5,
    9,
    14,
    20,
    5,
    9,
    14,
    20,
    5,
    9,
    14,
    20,
    5,
    9,
    14,
    20,
    4,
    11,
    16,
    23,
    4,
    11,
    16,
    23,
    4,
    11,
    16,
    23,
    4,
    11,
    16,
    23,
    6,
    10,
    15,
    21,
    6,
    10,
    15,
    21,
    6,
    10,
    15,
    21,
    6,
    10,
    15,
    21,
  ];
  const constants = new Uint32Array(64);
  for (let index = 0; index < 64; index++) {
    constants[index] = Math.floor(
      Math.abs(Math.sin(index + 1)) * 0x1_0000_0000,
    );
  }

  let a0 = 0x67452301;
  let b0 = 0xefcdab89;
  let c0 = 0x98badcfe;
  let d0 = 0x10325476;

  for (let offset = 0; offset < padded.length; offset += 64) {
    const words = new Uint32Array(16);
    for (let index = 0; index < 16; index++) {
      words[index] = view.getUint32(offset + index * 4, true);
    }
    let a = a0;
    let b = b0;
    let c = c0;
    let d = d0;
    for (let index = 0; index < 64; index++) {
      let mixed: number;
      let word: number;
      if (index < 16) {
        mixed = (b & c) | (~b & d);
        word = index;
      } else if (index < 32) {
        mixed = (d & b) | (~d & c);
        word = (5 * index + 1) % 16;
      } else if (index < 48) {
        mixed = b ^ c ^ d;
        word = (3 * index + 5) % 16;
      } else {
        mixed = c ^ (b | ~d);
        word = (7 * index) % 16;
      }
      const sum = (a + mixed + constants[index] + words[word]) >>> 0;
      const shift = shifts[index];
      const rotated = ((sum << shift) | (sum >>> (32 - shift))) >>> 0;
      a = d;
      d = c;
      c = b;
      b = (b + rotated) >>> 0;
    }
    a0 = (a0 + a) >>> 0;
    b0 = (b0 + b) >>> 0;
    c0 = (c0 + c) >>> 0;
    d0 = (d0 + d) >>> 0;
  }

  const digest = new Uint8Array(16);
  const digestView = new DataView(digest.buffer);
  digestView.setUint32(0, a0, true);
  digestView.setUint32(4, b0, true);
  digestView.setUint32(8, c0, true);
  digestView.setUint32(12, d0, true);
  return toHex(digest);
}

function modPow(base: bigint, exponent: bigint, modulus: bigint): bigint {
  let result = 1n;
  let value = base % modulus;
  let power = exponent;
  while (power > 0n) {
    if (power & 1n) result = (result * value) % modulus;
    value = (value * value) % modulus;
    power >>= 1n;
  }
  return result;
}

/** RSA PKCS#1 v1.5(type 2)公钥加密;`padding` 仅供测试。 */
export function rsaPkcs1v15Encrypt(
  plain: Uint8Array,
  padding?: Uint8Array,
): Uint8Array {
  const size = 128;
  if (plain.length > size - 11) {
    throw new Error("RSA block is too short for the message");
  }
  const paddingLength = size - 3 - plain.length;
  let ps = padding;
  if (ps === undefined) {
    ps = new Uint8Array(paddingLength);
    let filled = 0;
    while (filled < paddingLength) {
      for (
        const byte of crypto.getRandomValues(
          new Uint8Array(paddingLength - filled),
        )
      ) {
        if (byte === 0) continue;
        ps[filled++] = byte;
        if (filled === paddingLength) break;
      }
    }
  }
  if (ps.length !== paddingLength) {
    throw new Error("RSA padding length mismatch");
  }
  const block = concat([
    new Uint8Array([0x00, 0x02]),
    ps,
    new Uint8Array([0x00]),
    plain,
  ]);
  const cipher = modPow(BigInt(`0x${toHex(block)}`), RSA_E, RSA_N);
  const hex = cipher.toString(16).padStart(size * 2, "0");
  const out = new Uint8Array(size);
  for (let index = 0; index < size; index++) {
    out[index] = Number.parseInt(hex.slice(index * 2, index * 2 + 2), 16);
  }
  return out;
}

/** AES-128-CBC + PKCS#7;Qoder 用同样的字节做 key 与 IV。 */
export async function aesCbcEncrypt(
  plain: Uint8Array<ArrayBuffer>,
  key: Uint8Array<ArrayBuffer>,
): Promise<Uint8Array> {
  const cryptoKey = await crypto.subtle.importKey(
    "raw",
    key,
    { name: "AES-CBC" },
    false,
    [
      "encrypt",
    ],
  );
  // WebCrypto 的 AES-CBC 自己补 PKCS#7,与参考实现一致。
  const sealed = await crypto.subtle.encrypt(
    { name: "AES-CBC", iv: key },
    cryptoKey,
    plain,
  );
  return new Uint8Array(sealed);
}

/** 签名要求的按键排序、紧凑 JSON(值为字符串的扁平表)。 */
export function jsonSortedCompact(record: Record<string, JsonValue>): string {
  return `{${
    Object.keys(record).sort().map((key) =>
      `${JSON.stringify(key)}:${JSON.stringify(record[key] ?? "")}`
    ).join(",")
  }}`;
}

function deriveId(uid: string, salt: string): string {
  return md5Hex(`${salt}:${uid || "anonymous"}`).slice(0, 36);
}

/** 从账号 uid 派生的稳定伪设备指纹。 */
export async function machineIdentity(
  uid: string,
): Promise<{ machineId: string; machineToken: string; machineType: string }> {
  const digest = await crypto.subtle.digest(
    "SHA-512",
    encoder.encode(`machinetoken:${uid}`),
  );
  const token = btoa(String.fromCharCode(...new Uint8Array(digest)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "").slice(0, 43);
  return {
    machineId: deriveId(uid, "machine"),
    machineToken: token,
    machineType: deriveId(uid, "machinetype").replace(/-/g, "").slice(0, 18),
  };
}

export type CosyIdentity = {
  uid: string;
  name: string;
  organizationId: string;
  organizationName: string;
  userType: string;
  accessToken: string;
  refreshToken: string;
};

type SignedRequest = {
  headers: Record<string, string>;
  body: string;
};

type CosySession = {
  sign(body: string, rawUrl: string): SignedRequest;
};

const IDENTITY_KEYS = [
  "name",
  "aid",
  "uid",
  "yx_uid",
  "organization_id",
  "organization_name",
  "user_type",
  "security_oauth_token",
  "refresh_token",
];

export const DEFAULT_USER_TYPE = "personal_professional_trial";

/** 单账号签名会话;访问令牌轮换后重建。 */
async function createCosySession(identity: CosyIdentity): Promise<CosySession> {
  const tempKey = encoder.encode(
    crypto.randomUUID().replace(/-/g, "").slice(0, 16),
  );
  const cosyKey = base64(rsaPkcs1v15Encrypt(tempKey));
  const values = [
    identity.name,
    identity.uid,
    identity.uid,
    "",
    identity.organizationId,
    identity.organizationName,
    identity.userType || DEFAULT_USER_TYPE,
    identity.accessToken,
    identity.refreshToken,
  ];
  const info = base64(
    await aesCbcEncrypt(
      encoder.encode(
        jsonSortedCompact(
          Object.fromEntries(
            IDENTITY_KEYS.map((key, index) => [key, values[index]]),
          ),
        ),
      ),
      tempKey,
    ),
  );
  const machines = await machineIdentity(identity.uid);

  return {
    sign(body: string, rawUrl: string): SignedRequest {
      const url = new URL(rawUrl);
      const path = url.pathname.startsWith("/algo")
        ? url.pathname.slice("/algo".length)
        : url.pathname;
      const date = String(Math.floor(Date.now() / 1000));
      const payload = base64(encoder.encode(jsonSortedCompact({
        cosyVersion: COSY_VERSION,
        ideVersion: "",
        info,
        requestId: crypto.randomUUID(),
        version: "v1",
      })));
      const signature = md5Hex(
        `${payload}\n${cosyKey}\n${date}\n${body}\n${path}`,
      );
      return {
        body,
        headers: {
          "cosy-data-policy": "AGREE",
          "content-type": "application/json",
          "cosy-machinetype": machines.machineType,
          "cosy-clienttype": "5",
          "cosy-date": date,
          "cosy-user": identity.uid,
          "cosy-key": cosyKey,
          "cosy-clientip": "169.254.198.161",
          "authorization": `Bearer COSY.${payload}.${signature}`,
          "accept-encoding": "identity",
          "cosy-version": COSY_VERSION,
          "cosy-machineid": machines.machineId,
          "cosy-machinetoken": machines.machineToken,
          "login-version": "v2",
          "X-IDE-Platform": "qoder_cli",
          "X-Version": "1.1.97",
          "X-Machine-OS": Deno.build.os,
          "X-Machine-Id": machines.machineToken,
          "X-Machine-Type": machines.machineType,
        },
      };
    },
  };
}

const sessions = new Map<string, Promise<CosySession>>();
const SESSION_CACHE_SIZE = 64;

/** 按账号合并会话创建,令牌轮换后丢弃旧会话。 */
export function cosySession(identity: CosyIdentity): Promise<CosySession> {
  const key = `${identity.uid}\u0000${identity.accessToken}`;
  const existing = sessions.get(key);
  if (existing) return existing;
  const created = createCosySession(identity);
  sessions.set(key, created);
  if (sessions.size > SESSION_CACHE_SIZE) {
    const oldest = sessions.keys().next().value;
    if (oldest !== undefined) sessions.delete(oldest);
  }
  return created;
}
