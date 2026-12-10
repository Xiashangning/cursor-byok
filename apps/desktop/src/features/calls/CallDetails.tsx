import type { CallDetail } from "../../shared/api";
import { EmptyState } from "../../shared/ui/EmptyState";
import { JsonEditor } from "../../shared/ui/JsonEditor";
import { Tabs, type TabItem } from "../../shared/ui/Tabs";
import styles from "./CallDetails.module.scss";

const show = (value: string | number | null) => value ?? "-";
const timing = (value: number | null) => value == null ? "-" : `${value} ms`;

export function CallDetails({ detail }: { detail: CallDetail }) {
  const { call, request, response_chunks: chunks } = detail;
  const responseBody = chunks.map((chunk) => chunk.data).join("");
  const responseBytes = chunks.reduce((total, chunk) => total + chunk.byte_count, 0);
  const fields: Array<[string, string | number, boolean?]> = [
    ["Call ID", call.call_id],
    ["Invocation ID", call.invocation_id],
    ["Conversation ID", call.conversation_id],
    [t("上游调用序号"), call.provider_call_index],
    ["Model Hash", show(call.model_hash)],
    [t("上游类型"), call.provider_type],
    [t("上游地址"), call.provider_url, true],
    [t("最终请求类型"), call.request_type],
    [t("最终请求地址"), call.request_url, true],
    ["Model ID", call.model_id],
    [t("显示名称"), call.display_name],
    [t("思考强度"), show(call.reasoning_effort)],
    ["Fast", call.fast ? t("是") : t("否")],
    [t("状态"), call.status],
    ["Finish Reason", show(call.finish_reason)],
    ["HTTP 状态", show(call.http_status)],
    [t("创建时间"), `${call.created_at_ms} · ${new Date(call.created_at_ms).toLocaleString()}`],
    [t("耗时"), timing(call.duration_ms)],
    ["TTFB", timing(call.ttfb_ms)],
    ["TTFR", timing(call.ttfr_ms)],
    ["TTFT", timing(call.ttft_ms)],
    [t("输入 Token"), show(call.input_tokens)],
    [t("输出 Token"), show(call.output_tokens)],
    [t("总 Token"), show(call.total_tokens)],
    [t("缓存读取 Token"), show(call.cache_read_tokens)],
    [t("缓存写入 Token"), show(call.cache_write_tokens)],
    [t("推理 Token"), show(call.reasoning_tokens)],
    [t("消息数"), call.message_count],
    [t("工具数"), call.tool_count],
    [t("详细记录"), call.detailed ? t("是") : t("否")],
    [t("错误类型"), show(call.error_kind)],
    [t("错误信息"), show(call.error_message), true],
  ];

  const tabs: TabItem[] = [
    { value: "call", label: t("调用信息"), content: <section>
      <dl className={styles.details}>{fields.map(([label, value, wide]) => <div className={wide ? styles.wide : undefined} key={label}><dt>{label}</dt><dd><code>{value}</code></dd></div>)}</dl>
    </section> },
    { value: "request", label: t("请求"), content: <section>
      {request ? <>
        <div className={styles.meta}>{t("字节数")}：{request.byte_count}</div>
        <h4>{t("请求头")}</h4><JsonEditor ariaLabel={t("请求头")} value={JSON.stringify(request.headers)} readOnly preview />
        <h4>{t("请求体")}</h4><JsonEditor ariaLabel={t("请求体")} value={JSON.stringify(request.body)} readOnly preview detail />
      </> : <EmptyState compact>{t("未记录请求内容，请开启详细记录后重试。")}</EmptyState>}
    </section> },
    { value: "response", label: t("响应流"), content: <section>
      {chunks.length > 0 ? <>
        <div className={styles.meta}><span>{t("分块数")}：{chunks.length}</span><span>{t("字节数")}：{responseBytes}</span></div>
        <JsonEditor ariaLabel={t("响应流")} value={responseBody} readOnly preview detail />
      </> : <EmptyState compact>{t("未记录响应内容，请开启详细记录后重试。")}</EmptyState>}
    </section> },
  ];

  return <div className={styles.root}><Tabs items={tabs} /></div>;
}