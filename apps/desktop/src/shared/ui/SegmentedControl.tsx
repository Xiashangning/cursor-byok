import type { ReactNode } from "react";
import styles from "./SegmentedControl.module.scss";

export type SegmentedOption<T extends string> = { value: T; label: string; disabled?: boolean };

/** One-of-N selector. A null value represents a state outside the presets. */
export function SegmentedControl<T extends string>({ label, value, options, scroll, children, onChange }: {
  label: string;
  value: T | null;
  options: SegmentedOption<T>[];
  scroll?: boolean;
  children?: ReactNode;
  onChange: (value: T) => void;
}) {
  return <div className={[styles.root, scroll && styles.scroll].filter(Boolean).join(" ")} role="group" aria-label={label}>
    {options.map((option) => <button
      key={option.value}
      type="button"
      disabled={option.disabled}
      aria-pressed={value === option.value}
      onClick={() => onChange(option.value)}
    >{option.label}</button>)}
    {children}
  </div>;
}
