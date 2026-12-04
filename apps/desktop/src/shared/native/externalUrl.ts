/** Parse an HTTP(S) URL or reject it before any native navigation. */
function httpUrl(url: string): URL {
  const target = new URL(url);
  if (target.protocol !== "http:" && target.protocol !== "https:") throw new Error(t("外部链接仅支持 HTTP 或 HTTPS"));
  return target;
}

/** Open an HTTP(S) page through the current environment's supported boundary. */
export async function openExternalUrl(url: string, desktop: boolean, nativeOpen: (url: string) => Promise<void>): Promise<void> {
  const target = httpUrl(url);
  if (desktop) await nativeOpen(target.href);
  else window.open(target.href, "_blank", "noopener,noreferrer");
}

/** Reserve synchronously in the click handler; only navigation waits for OAuth. */
export function reserveExternalUrl(desktop: boolean, nativeOpen: (url: string) => Promise<void>, nativeClose?: () => Promise<void>) {
  const popup = desktop ? null : window.open("about:blank", "_blank");
  if (!desktop && !popup) throw new Error(t("浏览器阻止了授权窗口，请允许弹出窗口后重试"));
  if (popup) popup.opener = null;
  return {
    async navigate(url: string) {
      const target = httpUrl(url);
      if (desktop) await nativeOpen(target.href);
      else {
        if (!popup || popup.closed) throw new Error(t("授权窗口已关闭，请重新开始登录"));
        popup.location.href = target.href;
      }
    },
    close() { if (nativeClose) void nativeClose().catch(() => undefined); popup?.close(); },
  };
}
