import type { ComponentProps } from "react";
import styles from "./Badge.module.scss";

type Tone = "neutral" | "info" | "success" | "warning" | "danger";
type BadgeProps = ComponentProps<"span"> & { tone?: Tone; pill?: boolean; truncate?: boolean };

/** Boxed label. Use `pill` only where the surrounding rows are also pills. */
export function Badge({ tone = "neutral", pill, truncate, className, children, ...props }: BadgeProps) {
  return <span {...props} className={[styles.badge, pill && styles.pill, truncate && styles.truncating, styles[tone], className].filter(Boolean).join(" ")}>
    {truncate ? <span className={styles.truncate}>{children}</span> : children}
  </span>;
}

/** Status dot plus text, for dense rows where a box would add noise. */
export function StateBadge({ tone = "neutral", className, children, ...props }: ComponentProps<"span"> & { tone?: Tone }) {
  return <span {...props} className={[styles.state, styles[tone], className].filter(Boolean).join(" ")}>{children}</span>;
}
