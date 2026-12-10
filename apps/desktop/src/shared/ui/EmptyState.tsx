import type { ComponentProps, ReactNode } from "react";
import styles from "./EmptyState.module.scss";

/** Centered placeholder. `alert` marks a failure, `plain` drops the dashed frame. */
export function EmptyState({ title, alert, plain, compact, role, className, children, ...props }: ComponentProps<"div"> & {
  title?: ReactNode;
  alert?: boolean;
  plain?: boolean;
  compact?: boolean;
}) {
  return <div
    {...props}
    className={[styles.root, plain && styles.plain, compact && styles.compact, className].filter(Boolean).join(" ")}
    role={role ?? (alert ? "alert" : undefined)}
  >
    {title && <strong>{title}</strong>}
    {children}
  </div>;
}
