-- 最终 schema。外键由连接配置启用;迁移事务内的 PRAGMA foreign_keys 不会生效,
-- 因此不在此声明。业务表只有七张:模型配置、服务设置、当前路由投影、独立
-- worktree ownership、provider 调用汇总及其请求/响应明细。旧数据库的表集合、
-- migration version 或 checksum 与本文件不符时启动明确失败,由用户完全退出后
-- 删除重建;不存在升级、兼容视图、旧 trigger 或后续 migration。

-- 用户自建 BYOK 模型配置(协议、地址、密钥、推理/上下文参数轴、展示元数据),
-- model_hash 主键,按 sort_order, display_name 排序供桌面端分组。本次重构
-- 不改变模型设置,定义保持原样。
CREATE TABLE model_configs (
    model_hash TEXT PRIMARY KEY,
    sort_order INTEGER NOT NULL DEFAULT 0,
    display_name TEXT NOT NULL,
    group_name TEXT,
    model_type TEXT NOT NULL CHECK(model_type IN ('openai', 'anthropic')),
    base_url TEXT NOT NULL,
    use_full_url INTEGER NOT NULL DEFAULT 0 CHECK(use_full_url IN (0, 1)),
    api_key TEXT NOT NULL,
    tooltip_data TEXT NOT NULL,
    model_id TEXT NOT NULL,
    -- 选择 Fast 时使用的上游 model id;空串表示该模型没有 Fast 变体,请求被拒绝。
    fast_model_id TEXT NOT NULL DEFAULT '',
    -- NULL 表示真的没有默认值;保存时归一化负责补默认。
    default_effort TEXT,
    default_context TEXT,
    effort_options_json TEXT NOT NULL DEFAULT '["low","medium","high","xhigh","max"]',
    context_options_json TEXT NOT NULL DEFAULT '["200k","356k","800k","1m"]',
    openai_endpoint TEXT NOT NULL DEFAULT '',
    openai_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(openai_extra_params_enabled IN (0, 1)),
    openai_extra_params_json TEXT NOT NULL DEFAULT '{}',
    custom_headers_enabled INTEGER NOT NULL DEFAULT 0 CHECK(custom_headers_enabled IN (0, 1)),
    custom_headers_json TEXT NOT NULL DEFAULT '{}',
    anthropic_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(anthropic_extra_params_enabled IN (0, 1)),
    anthropic_extra_params_json TEXT NOT NULL DEFAULT '{}',
    context_window_tokens INTEGER,
    max_completion_tokens INTEGER,
    anthropic_max_tokens INTEGER,
    thinking_budget_tokens INTEGER,
    -- 用户声明的输入能力;目录不从模型名猜测。
    supports_images INTEGER NOT NULL DEFAULT 0 CHECK(supports_images IN (0, 1)),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX model_configs_sort ON model_configs(sort_order, display_name);

-- 服务级键值设置,每行一个 JSON 编码设置(详细日志、端口、出站代理、Commit、
-- 访问令牌、插件启停等);离线 reset 保留本表。
CREATE TABLE service_settings (
    setting_key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL
);

INSERT INTO service_settings(setting_key, value_json)
VALUES ('llm_detailed_logging', 'false');

-- 会话的当前路由投影,严格四字段。没有时间、revision、TTL、workspace、parent
-- 或历史 root;route/model 只在目标 dispatch 原子发布时更新。
-- model_selection 是 serde ModelSelection JSON:kind 必须与 route 一致,且必须
-- 是 object。json_type/json_extract 让 JSON null、数组、标量、空对象、缺 kind
-- 与 kind=null 都以 CHECK false 拒绝,不利用 SQLite 的 NULL 放行规则。
CREATE TABLE conversation_routes (
    conversation_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(conversation_id) > 0),
    route TEXT NOT NULL
        CHECK (route IN ('local', 'official')),
    model_selection TEXT NOT NULL
        CHECK (json_valid(model_selection)),
    -- root 为 NULL;child 创建时写入非空 canonical kind,之后不可变。
    subagent_kind TEXT
        CHECK (subagent_kind IS NULL OR length(subagent_kind) > 0),
    CHECK (json_type(model_selection) = 'object'
           AND json_extract(model_selection, '$.kind') IS route)
);

-- Best-of-N 子会话的隔离 worktree 物理 ownership:一行一个 child。状态完全由
-- 现有列表达,不增加影子 status:completed_at_ms 非空=completed;否则
-- pause_reason 非空=model-switch paused;否则 active_request_id 非空=active;
-- 其余是 prepared 或启动时待对账的 incomplete。无旧 runtime FK。
CREATE TABLE best_of_n_worktrees (
    conversation_id TEXT PRIMARY KEY NOT NULL
        CHECK (length(conversation_id) > 0),
    parent_conversation_id TEXT NOT NULL
        CHECK (length(parent_conversation_id) > 0),
    parent_tool_call_id TEXT NOT NULL
        CHECK (length(parent_tool_call_id) > 0),
    current_parent_tool_call_id TEXT NOT NULL
        CHECK (length(current_parent_tool_call_id) > 0),
    repo_root TEXT NOT NULL CHECK (length(repo_root) > 0),
    worktree_path TEXT NOT NULL CHECK (length(worktree_path) > 0),
    branch TEXT NOT NULL CHECK (length(branch) > 0),
    base_commit TEXT NOT NULL CHECK (length(base_commit) > 0),
    -- 0=server 本地 Git;1=该 child Bidi 隐藏 Shell 的 Remote SSH Git。
    remote INTEGER NOT NULL CHECK (remote IN (0, 1)),
    active_request_id TEXT
        CHECK (active_request_id IS NULL OR length(active_request_id) > 0),
    pause_reason TEXT
        CHECK (pause_reason IS NULL OR pause_reason = 'model-switch'),
    completed_at_ms INTEGER
        CHECK (completed_at_ms IS NULL OR completed_at_ms >= 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    CHECK (completed_at_ms IS NULL OR
           (active_request_id IS NULL AND pause_reason IS NULL)),
    CHECK (pause_reason IS NULL OR
           (active_request_id IS NULL AND completed_at_ms IS NULL)),
    UNIQUE (parent_conversation_id, parent_tool_call_id),
    UNIQUE (parent_conversation_id, current_parent_tool_call_id),
    UNIQUE (worktree_path),
    UNIQUE (repo_root, branch),
    UNIQUE (active_request_id)
);

-- 每次真实 ProviderRouter 调用的观测汇总。聚合键是
-- (conversation_id, invocation_id),调用次序键是 provider_call_index;
-- call_id 只标识一次 provider 调用及其详细 payload。没有 run_id、route、
-- call_kind、cursor trace 或 official/unresolved 字段;不声明 conversation
-- 或 model 外键,以保留已完成调用历史并支持插件模型。
CREATE TABLE llm_calls (
    call_id TEXT PRIMARY KEY NOT NULL,
    invocation_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    provider_call_index INTEGER NOT NULL CHECK (provider_call_index >= 0),
    -- 可空以容纳没有 model_configs 行的真实插件 provider。
    model_hash TEXT,
    provider_type TEXT NOT NULL CHECK (provider_type IN
      ('openai-chat', 'openai-responses', 'anthropic', 'plugin')),
    provider_url TEXT NOT NULL,
    request_type TEXT NOT NULL CHECK (request_type IN
      ('openai-chat', 'openai-responses', 'anthropic', 'plugin')),
    request_url TEXT NOT NULL,
    model_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN
      ('running', 'completed', 'error', 'cancelled', 'interrupted')),
    finish_reason TEXT,
    created_at_ms INTEGER NOT NULL,
    request_started_at_ms INTEGER,
    response_headers_at_ms INTEGER,
    first_event_at_ms INTEGER,
    first_text_at_ms INTEGER,
    finished_at_ms INTEGER,
    ttfb_ms INTEGER,
    ttft_ms INTEGER,
    duration_ms INTEGER,
    input_tokens INTEGER,
    output_tokens INTEGER,
    total_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    reasoning_tokens INTEGER,
    usage_json TEXT,
    message_count INTEGER NOT NULL CHECK (message_count >= 0),
    tool_count INTEGER NOT NULL CHECK (tool_count >= 0),
    request_bytes INTEGER,
    response_bytes INTEGER NOT NULL DEFAULT 0 CHECK (response_bytes >= 0),
    stream_event_count INTEGER NOT NULL DEFAULT 0 CHECK (stream_event_count >= 0),
    http_status INTEGER,
    error_kind TEXT,
    error_message TEXT,
    detailed INTEGER NOT NULL CHECK (detailed IN (0, 1)),
    reasoning_effort TEXT,
    -- 本次调用实际生效的上下文窗口 token 数;NULL 表示调用方未指定且模型未配置。
    context_window_tokens INTEGER,
    fast INTEGER NOT NULL DEFAULT 0 CHECK (fast IN (0, 1)),
    first_valid_response_at_ms INTEGER,
    ttfr_ms INTEGER
);

CREATE INDEX llm_calls_created ON llm_calls(created_at_ms DESC);
-- 命名唯一索引即聚合约束;不在表定义中重复声明同一 UNIQUE,避免重复索引。
CREATE UNIQUE INDEX llm_calls_invocation
    ON llm_calls(conversation_id, invocation_id, provider_call_index);
CREATE INDEX llm_calls_model ON llm_calls(model_hash, created_at_ms DESC);
CREATE INDEX llm_calls_conversation ON llm_calls(conversation_id, created_at_ms DESC);

-- 详细日志调用的原始请求头/体快照;每次尝试覆盖为最后一次尝试。SQLite 的非
-- INTEGER 主键不隐含 NOT NULL,因此 call_id 显式声明,拒绝 NULL 主键。
CREATE TABLE llm_call_requests (
    call_id TEXT PRIMARY KEY NOT NULL,
    headers_json TEXT NOT NULL,
    body_json TEXT NOT NULL,
    byte_count INTEGER NOT NULL CHECK (byte_count >= 0),
    FOREIGN KEY(call_id) REFERENCES llm_calls(call_id) ON DELETE CASCADE
);

-- 详细日志调用的原始响应字节分片,seq 每次尝试从 0 递增,received_offset_ms
-- 相对该次尝试起点。明细行随 call_id 级联删除。
CREATE TABLE llm_call_response_chunks (
    call_id TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK (seq >= 0),
    received_offset_ms INTEGER NOT NULL CHECK (received_offset_ms >= 0),
    data BLOB NOT NULL,
    byte_count INTEGER NOT NULL CHECK (byte_count >= 0),
    PRIMARY KEY(call_id, seq),
    FOREIGN KEY(call_id) REFERENCES llm_calls(call_id) ON DELETE CASCADE
);