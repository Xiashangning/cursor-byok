import { autoUpdate, computePosition, flip, offset, shift } from "@floating-ui/dom";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { CursorCleanupScan } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { Icon } from "../../shared/ui/Icon";
import { chevronDownIcon } from "../../shared/ui/icons";
import { formatBytes } from "../settings/formatBytes";
import styles from "./CursorCleanupAdvanced.module.scss";

export type CleanupOptions = {
  cache: boolean;
  browser: boolean;
  history: boolean;
  aiTracking: boolean;
};

/** Secondary cleanup scopes, opened from the card title. */
export function CursorCleanupAdvanced({ options, scan, busy, onChange }: {
  options: CleanupOptions;
  scan: CursorCleanupScan | null;
  busy: boolean;
  onChange: (options: CleanupOptions) => void;
}) {
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const menuId = useId();
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({ left: 0, top: 0 });

  useLayoutEffect(() => {
    if (!open || !trigger.current || !menu.current) return;
    return autoUpdate(trigger.current, menu.current, () =>
      void computePosition(trigger.current!, menu.current!, {
        placement: "bottom-end",
        middleware: [offset(5), flip({ padding: 10 }), shift({ padding: 10 })],
      }).then(({ x, y }) => setPosition({ left: x, top: y })));
  }, [open]);

  const close = () => {
    setOpen(false);
    trigger.current?.focus();
  };

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!trigger.current?.contains(event.target as Node) && !menu.current?.contains(event.target as Node)) {
        close();
      }
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open]);

  const set = (key: keyof CleanupOptions) => (checked: boolean) =>
    onChange({ ...options, [key]: checked });

  return <>
    <Button
      ref={trigger}
      size="small"
      disabled={busy}
      aria-haspopup="dialog"
      aria-controls={open ? menuId : undefined}
      aria-expanded={open}
      onClick={() => setOpen((current) => !current)}
      onKeyDown={(event) => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault();
          setOpen(true);
        }
        if (event.key === "Escape") close();
      }}
    >
      {t("高级")}
      <Icon icon={chevronDownIcon} size="1em" className={open ? styles.openIcon : undefined} />
    </Button>
    {open && createPortal(
      <div
        id={menuId}
        ref={menu}
        className={styles.menu}
        role="dialog"
        aria-label={t("高级清理选项")}
        tabIndex={-1}
        style={{ left: position.left, top: position.top }}
        onPointerDown={(event) => event.stopPropagation()}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            close();
          }
        }}
      >
        <div className={styles.title}>{t("高级清理")}</div>
        <div className={styles.options}>
          <Checkbox
            checked={options.cache}
            disabled={busy}
            label={t("可重建缓存与日志（{size}）", { size: formatBytes(scan?.cache_bytes ?? 0) })}
            onChange={set("cache")}
          />
          <Checkbox
            checked={options.browser}
            disabled={busy}
            label={t("内嵌浏览器数据（{size}，将退出网页登录）", { size: formatBytes(scan?.browser_bytes ?? 0) })}
            onChange={set("browser")}
          />
          <Checkbox
            checked={options.history}
            disabled={busy}
            label={t("本地文件历史（{size}）", { size: formatBytes(scan?.history_bytes ?? 0) })}
            onChange={set("history")}
          />
          <Checkbox
            checked={options.aiTracking}
            disabled={busy}
            label={t("AI 代码归属数据（{size}，将丢失提交归属）", { size: formatBytes(scan?.ai_tracking_bytes ?? 0) })}
            onChange={set("aiTracking")}
          />
        </div>
      </div>,
      document.body,
    )}
  </>;
}