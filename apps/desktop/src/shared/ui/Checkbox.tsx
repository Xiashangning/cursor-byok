import { Icon } from "./Icon";
import { checkIcon } from "./icons";
import styles from "./Checkbox.module.scss";

export function Checkbox({ checked, disabled, label, onChange, labelClickable = true }: {
  checked: boolean;
  disabled?: boolean;
  label: string;
  onChange: (checked: boolean) => void;
  /** When false the label is only the accessible name and the caller renders the visible text. */
  labelClickable?: boolean;
}) {
  return <label className={styles.root}>
    <input
      type="checkbox"
      aria-label={labelClickable ? undefined : label}
      checked={checked}
      disabled={disabled}
      onChange={(event) => onChange(event.target.checked)}
    />
    <span className={styles.control} aria-hidden="true">{checked && <Icon icon={checkIcon} size="0.875em" />}</span>
    {labelClickable && <span>{label}</span>}
  </label>;
}
