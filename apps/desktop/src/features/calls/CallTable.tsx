import type { LlmCall } from "../../shared/api";
import { Badge } from "../../shared/ui/Badge";
import controls from "../../shared/ui/Controls.module.scss";
import { DataTable, type DataTableColumn } from "../../shared/ui/DataTable";
import { Icon } from "../../shared/ui/Icon";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { eyeIcon } from "../../shared/ui/icons";
import { formatTokenCount } from "../../shared/utils/modelDefaults";
import styles from "./CallTable.module.scss";

const value = (input: string | number | null) => input ?? "-";
const milliseconds = (input: number | null) => input == null ? "-" : `${input} ms`;

const numericColumns = new Set([
  "duration", "context_window", "total_tokens", "message_count", "tool_count",
]);
const primaryColumns = new Set(["display_name", "model_id"]);

function statusTone(status: string) {
  if (status === "completed") return "success";
  if (status === "error" || status === "cancelled") return "danger";
  if (status === "interrupted") return "warning";
  return "info";
}

/** Failed calls only: the HTTP response code and the provider error recorded for the call. */
function statusDetails(call: LlmCall): string[] {
  if (call.status === "completed" || call.status === "running") return [];
  const details: string[] = [];
  if (call.http_status != null) details.push(`HTTP ${call.http_status}`);
  if (call.error_kind) details.push(`Error Kind: ${call.error_kind}`);
  if (call.error_message) details.push(`Error Message: ${call.error_message}`);
  return details;
}

function statusCell(call: LlmCall) {
  const badge = <Badge pill tone={statusTone(call.status)}>{call.status}</Badge>;
  const details = statusDetails(call);
  if (details.length === 0) return badge;
  return <TooltipTrigger label={<span className={styles.cellTooltip}>
    {details.map((detail, index) => <span key={index}>{detail}</span>)}
  </span>}>
    {badge}
  </TooltipTrigger>;
}

function detailCell(content: string | number, details: Array<[string, string]>) {
  return <TooltipTrigger placement="right" label={<span className={styles.cellTooltip}>
    {details.map(([label, detail]) => <span key={label}>{label}: {detail}</span>)}
  </span>}>
    <span tabIndex={0}>{content}</span>
  </TooltipTrigger>;
}

export function CallTable({ calls, onDetails, loading = false }: { calls: LlmCall[]; onDetails: (call: LlmCall) => void; loading?: boolean }) {
  const columns: DataTableColumn<LlmCall>[] = [
    {
      key: "status",
      header: t("状态"),
      render: statusCell,
    },
    {
      key: "created_at",
      header: t("时间"),
      render: (call) => new Date(call.created_at_ms).toLocaleString(),
    },
    {
      key: "display_name",
      header: t("显示名称"),
      render: (call) => call.display_name,
    },
    {
      key: "model_id",
      header: t("模型名称"),
      render: (call) => call.model_id,
    },
    {
      key: "reasoning_effort",
      header: t("思考强度"),
      render: (call) => value(call.reasoning_effort),
    },
    {
      key: "context_window",
      header: t("上下文窗口"),
      render: (call) => call.context_window_tokens == null ? "-" : formatTokenCount(call.context_window_tokens),
    },
    {
      key: "fast",
      header: "Fast",
      render: (call) => call.fast ? t("是") : t("否"),
    },
    {
      key: "finish_reason",
      header: "Finish Reason",
      render: (call) => value(call.finish_reason),
    },
    {
      key: "duration",
      header: t("耗时"),
      render: (call) => detailCell(milliseconds(call.duration_ms), [
        ["TTFB", milliseconds(call.ttfb_ms)],
        ["TTFR", milliseconds(call.ttfr_ms)],
        ["TTFT", milliseconds(call.ttft_ms)],
      ]),
    },
    {
      key: "total_tokens",
      header: t("总 Token"),
      render: (call) => detailCell(value(call.total_tokens), [
        [t("输入"), String(value(call.input_tokens))],
        [t("输出"), String(value(call.output_tokens))],
        [t("缓存读取"), String(value(call.cache_read_tokens))],
        [t("缓存写入"), String(value(call.cache_write_tokens))],
        [t("推理"), String(value(call.reasoning_tokens))],
      ]),
    },
    {
      key: "message_count",
      header: t("消息数"),
      render: (call) => call.message_count,
    },
    {
      key: "tool_count",
      header: t("工具数"),
      render: (call) => call.tool_count,
    },
    {
      key: "detailed",
      header: t("详细记录"),
      render: (call) => (call.detailed ? t("是") : t("否")),
    },
    {
      key: "actions",
      header: t("操作"),
      sticky: "right",
      render: (call) => (
        <button
          type="button"
          className={controls.iconButton}
          aria-label={t("查看详情")}
          onClick={() => onDetails(call)}
        >
          <Icon icon={eyeIcon} size="1.1em" />
        </button>
      ),
    },
  ];
  for (const column of columns) {
    column.className = [
      numericColumns.has(column.key) ? styles.numeric : "",
      primaryColumns.has(column.key) ? styles.primary : "",
    ].filter(Boolean).join(" ") || undefined;
  }
  return <DataTable
    rows={calls}
    columns={columns}
    rowKey={(call) => call.call_id}
    minWidth="max-content"
    emptyText={<span role="status">{loading ? t("正在加载…") : t("暂无数据")}</span>}
  />;
}
