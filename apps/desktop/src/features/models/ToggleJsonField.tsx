import { JsonEditor } from "../../shared/ui/JsonEditor";
import { Switch } from "../../shared/ui/Switch";
import styles from "./CursorSettings.module.scss";

export function ToggleJsonField({ label, enabled, text, disabled = false, onEnabledChange, onTextChange }: {
  label: string;
  enabled: boolean;
  text: string;
  disabled?: boolean;
  onEnabledChange: (enabled: boolean) => void;
  onTextChange: (text: string) => void;
}) {
  return <div className={`${styles.fullWidth} ${styles.jsonOption}`}>
    <label><span>{label}</span><Switch label={label} checked={enabled} disabled={disabled} onChange={onEnabledChange} /></label>
    {enabled && <JsonEditor ariaLabel={label} value={text} readOnly={disabled} onChange={onTextChange} />}
  </div>;
}
