import { SegmentedControl } from "../../shared/ui/SegmentedControl";
import type { ActivityUnit } from "./charts/ContributionCalendarChart";

export function ActivityUnitToggle({ value, onChange }: { value: ActivityUnit; onChange: (unit: ActivityUnit) => void }) {
  return <SegmentedControl
    label={t("活动热力图单位")}
    value={value}
    options={[
      { value: "hour", label: t("小时") },
      { value: "day", label: t("天") },
    ]}
    onChange={onChange}
  />;
}