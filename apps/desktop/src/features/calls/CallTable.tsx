import type { LlmCall } from "../../shared/api";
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
  "http", "duration", "ttfb", "ttfr", "ttft", "context_window", "input_tokens",
  "output_tokens", "total_tokens", "cache_read", "cache_write", "reasoning_tokens",
  "message_count", "tool_count", "call_index",
]);
const optionalColumns = new Set(["reasoning_effort", "context_window", "fast", "finish_reason", "detailed"]);
const diagnosticColumns = new Set(["ttfb", "ttfr", "ttft", "error_kind", "error_message"]);
const detailColumns = new Set(["input_tokens", "output_tokens", "cache_read", "cache_write", "reasoning_tokens", "message_count", "tool_count"]);
const identityColumns = new Set(["call_id", "invocation_id", "conversation_id", "call_index"]);
const primaryColumns = new Set(["display_name", "model_id"]);

/** Status hover: the HTTP response code and any provider error recorded for the call. */
function statusDetails(call: LlmCall): string[] {
  const details: string[] = [];
  if (call.http_status != null) details.push(`HTTP ${call.http_status}`);
  if (call.error_kind) details.push(`Error Kind: ${call.error_kind}`);
  if (call.error_message) details.push(`Error Message: ${call.error_message}`);
  return details;
}

function statusCell(call: LlmCall) {
  const cell = (
    <span className={[styles.status, styles[call.status]].filter(Boolean).join(" ")}>
      {call.status}
    </span>
  );
  const details = statusDetails(call);
  if (details.length === 0) return cell;
  return (
    <TooltipTrigger
      label={
        <span className={styles.statusTooltip}>
          {details.map((detail, index) => <span key={index}>{detail}</span>)}
        </span>
      }
    >
      {cell}
    </TooltipTrigger>
  );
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
      title: (call) => call.display_name,
    },
    {
      key: "model_id",
      header: t("模型名称"),
      render: (call) => call.model_id,
      title: (call) => call.model_id,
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
      title: (call) => call.context_window_tokens == null ? undefined : String(call.context_window_tokens),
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
    { key: "http", header: "HTTP", render: (call) => value(call.http_status) },
    {
      key: "duration",
      header: t("耗时"),
      render: (call) => milliseconds(call.duration_ms),
    },
    {
      key: "ttfb",
      header: "TTFB",
      render: (call) => milliseconds(call.ttfb_ms),
    },
    {
      key: "ttfr",
      header: "TTFR",
      render: (call) => milliseconds(call.ttfr_ms),
    },
    {
      key: "ttft",
      header: "TTFT",
      render: (call) => milliseconds(call.ttft_ms),
    },
    {
      key: "input_tokens",
      header: t("输入 Token"),
      render: (call) => value(call.input_tokens),
    },
    {
      key: "output_tokens",
      header: t("输出 Token"),
      render: (call) => value(call.output_tokens),
    },
    {
      key: "total_tokens",
      header: t("总 Token"),
      render: (call) => value(call.total_tokens),
    },
    {
      key: "cache_read",
      header: t("缓存读取"),
      render: (call) => value(call.cache_read_tokens),
    },
    {
      key: "cache_write",
      header: t("缓存写入"),
      render: (call) => value(call.cache_write_tokens),
    },
    {
      key: "reasoning_tokens",
      header: t("推理 Token"),
      render: (call) => value(call.reasoning_tokens),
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
      key: "error_kind",
      header: t("错误类型"),
      render: (call) => value(call.error_kind),
      title: (call) => call.error_kind ?? undefined,
    },
    {
      key: "error_message",
      header: t("错误信息"),
      render: (call) => value(call.error_message),
      title: (call) => call.error_message ?? undefined,
    },
    {
      key: "call_id",
      header: "Call ID",
      render: (call) => call.call_id,
      title: (call) => call.call_id,
    },
    {
      key: "invocation_id",
      header: "Invocation ID",
      render: (call) => call.invocation_id,
      title: (call) => call.invocation_id,
    },
    {
      key: "conversation_id",
      header: "Conversation ID",
      render: (call) => call.conversation_id,
      title: (call) => call.conversation_id,
    },
    {
      key: "call_index",
      header: t("调用序号"),
      render: (call) => call.provider_call_index,
    },
    {
      key: "actions",
      header: t("操作"),
      sticky: "right",
      render: (call) => (
        <TooltipTrigger label={t("查看详情")}>
          <button
            type="button"
            className={controls.iconButton}
            aria-label={t("查看详情")}
            onClick={() => onDetails(call)}
          >
            <Icon icon={eyeIcon} size="1.1em" />
          </button>
        </TooltipTrigger>
      ),
    },
  ];
  for (const column of columns) {
    column.className = [
      numericColumns.has(column.key) ? styles.numeric : "",
      primaryColumns.has(column.key) ? styles.primary : "",
      optionalColumns.has(column.key) ? styles.optional : "",
      diagnosticColumns.has(column.key) ? styles.diagnostic : "",
      detailColumns.has(column.key) ? styles.detail : "",
      identityColumns.has(column.key) ? styles.identity : "",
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
