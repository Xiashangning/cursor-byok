import type { KeyboardEvent } from "react";
import type { CursorCleanupSession, CursorSessionKind } from "../../shared/api";
import { Checkbox } from "../../shared/ui/Checkbox";
import styles from "./CursorCleanupCard.module.scss";

/** Kinds a fresh scan pre-selects: nothing stored, or nothing owning it. */
export const DEFAULT_KINDS: CursorSessionKind[] = ["empty", "orphan"];

/** Static literals only: the i18n plugin rewrites `t()` calls at build time. */
export function kindLabel(kind: CursorSessionKind) {
  switch (kind) {
    case "empty":
      return t("空会话");
    case "orphan":
      return t("孤立数据");
    case "archived":
      return t("已归档");
    default:
      return t("历史会话");
  }
}

export function formatTime(milliseconds: number) {
  if (!milliseconds) return t("未知");
  return new Date(milliseconds).toLocaleString();
}

export function defaultSelection(sessions: CursorCleanupSession[]) {
  return new Set(
    sessions
      .filter((session) => DEFAULT_KINDS.includes(session.kind))
      .map((session) => session.id),
  );
}

/** Left column: every offered session with its checkbox and kind badge. */
export function SessionList({ sessions, selected, focusedId, busy, onToggle, onFocus }: {
  sessions: CursorCleanupSession[];
  selected: Set<string>;
  focusedId?: string;
  busy: boolean;
  onToggle: (id: string, checked: boolean) => void;
  onFocus: (id: string) => void;
}) {
  const activeIndex = Math.max(0, sessions.findIndex((session) => session.id === focusedId));

  /** Arrow keys move the highlighted session; Space toggles it. */
  const onKeyDown = (event: KeyboardEvent<HTMLUListElement>) => {
    if (event.target !== event.currentTarget) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const next = Math.min(sessions.length - 1, Math.max(0, activeIndex + (event.key === "ArrowDown" ? 1 : -1)));
      if (next === activeIndex) return;
      onFocus(sessions[next].id);
      event.currentTarget.children[next]?.scrollIntoView({ block: "nearest" });
      return;
    }
    if (event.key === " ") {
      event.preventDefault();
      const session = sessions[activeIndex];
      if (!busy && session) onToggle(session.id, !selected.has(session.id));
    }
  };

  return <ul className={styles.list} tabIndex={0} onKeyDown={onKeyDown}>
    {sessions.map((session) => <li
      key={session.id}
      className={session.id === focusedId ? styles.active : undefined}
      onClick={() => onFocus(session.id)}
    >
      <span onClick={(event) => event.stopPropagation()}>
        <Checkbox
          label={session.title}
          labelClickable={false}
          checked={selected.has(session.id)}
          disabled={busy}
          onChange={(checked) => onToggle(session.id, checked)}
        />
      </span>
      <span className={styles.title}>{session.title}</span>
      <span className={styles.meta}>
        <span className={styles.kind}>{kindLabel(session.kind)}</span>
        <span className={styles.when}>{formatTime(session.updated_at_ms || session.created_at_ms)}</span>
      </span>
    </li>)}
  </ul>;
}

/** Right column: the focused session's metadata and first stored message. */
export function SessionPreview({ session }: { session?: CursorCleanupSession }) {
  if (!session) return <div className={styles.preview} />;
  return <div className={styles.preview}>
    <h3>{session.title}</h3>
    <dl>
      <div><dt>{t("类型")}</dt><dd>{kindLabel(session.kind)}</dd></div>
      <div><dt>{t("消息数")}</dt><dd>{session.message_count}</dd></div>
      <div><dt>{t("创建时间")}</dt><dd>{formatTime(session.created_at_ms)}</dd></div>
      <div><dt>ID</dt><dd className={styles.id}>{session.id}</dd></div>
    </dl>
    <h4>{t("首条消息")}</h4>
    <p className={styles.firstMessage}>{session.preview || t("（没有可显示的首条消息）")}</p>
  </div>;
}
