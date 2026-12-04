#!/usr/bin/env bash
set -Eeuo pipefail

usage() {
  cat <<'EOF'
用法: ./clear-all-cache.sh [--yes]

离线清空 Cursor BYOK 的调用、会话与缓存数据。

脚本只做确认，然后调用持数据库 lease 的唯一维护入口：
  cursor-db-maintenance reset <数据库路径>

数据库必须是实例数据根的直接子文件；实例根由 CURSOR_BYOK_DATA_DIR 或
~/.cursor-byok 决定。实例根外的数据库会被拒绝。数据库参数是文件系统路径，
不接受 SQLite URL、query、percent 或 fragment 别名（? % #）；脚本和
cursor-db-maintenance 都要求数据库是已存在的普通文件，并拒绝符号链接。

完整清空删除所有可安全结算的 best-of-n worktree 目录与分支、local-loop、
service.runtime.json、cursor-state.vscdb、cache（含嵌入模型权重）、rules、
remote-ssh 生成文件、logs，以及 Calls、路由和 worktree 登记。
保留数据库与 schema、模型配置、应用设置、整个 plugins 目录和本地 CA。

重置顺序固定为：获取数据库 lease → 获取 local-loop lease → 受控路径预检 →
worktree 整批 preflight → 恢复 Cursor 原始设置 → 逐行删除 worktree 目录/分支
并删除登记行 → 删除受控文件 → 清空业务数据（保留模型配置与应用设置）→ 释放双锁。
server 存活时数据库 lease 拒绝；孤儿 Node 持 local-loop lease 时第二步拒绝；
任何预检失败都在物理或业务删除之前终止。

worktree 进度按 best_of_n_worktrees 登记行测量，不是逐行物理账本。Remote 行的
repo_root 保存首包提供并验证的 ssh://[user@]host[:port]/path。IPv6 URI 保留完整
括号与可选 zone id；调用 OpenSSH 时仅去掉字面量 brackets，zone 转为 %iface，
user/port 仍独立传递。reset 在双 lease 内使用该身份和
<实例根>/remote-ssh/ssh-config 启动独立 SSH 进程执行远端 Git；不依赖
运行中的 server、Node 或 child Bidi，也不在服务器本地执行 Remote 路径的 Git。
SSH 配置缺失、非交互认证/连接失败、远端验证或删除失败都会保留该行并允许重试。
Local 行检查 worktree 内 .gitmodules；Remote 行通过 direct SSH 检查 index/未跟踪
.gitmodules 和 git submodule status。只要发现 submodule 或检测失败就整批阻断，
在任何 Local/Remote 删除前保留全部 ownership。branch-only 重试不访问已删除的
worktree。仍有活跃 request、dirty、Git locked、含 submodule、路径不属于该 child
或无法验证的项在 preflight 整批阻断，此时不删除任何 worktree、缓存或业务数据。
preflight 通过后某一行物理删除失败时，该行 ownership 保留，后面的行不再处理；
已删除的行和目录不会恢复。若 worktree 已删除而 branch/row 删除失败，重试会从
branch-only 状态继续，不要求已删除的 worktree 重新出现。Error 会报告已删除行数，
不能声称完整 reset。若上次崩溃留下 local active ownership，先启动并正常退出 App
一次让启动对账收敛该 owner；否则 preflight 会以 “still has an active request” 阻断。

受控文件清理在数据库 reset 之前。数据库 reset 失败时 CLI 原样报告底层错误，
并标明 worktree/文件清理阶段已完成；Store API 只返回一个错误，CLI 不能区分
COMMIT 未开始、COMMIT 返回错误（是否落盘未知）和 COMMIT 后外键/VACUUM/尺寸失败。
因此不能仅凭 exit code 判断 COMMIT 是否已落盘，也不能声称未提交。文件清理失败时
数据库尚未 reset。

执行前必须完全退出 Cursor BYOK。
--yes 可跳过交互确认。
EOF
}

die() {
  printf '错误: %s\n' "$*" >&2
  exit 1
}

assume_yes=false
case "${1:-}" in
  "") ;;
  --yes) assume_yes=true ;;
  -h|--help)
    usage
    exit 0
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac

if [[ -n "${CURSOR_BYOK_DATA_DIR:-}" ]]; then
  data_dir="$CURSOR_BYOK_DATA_DIR"
else
  home_dir="${HOME:?HOME 未设置；请设置 HOME 或 CURSOR_BYOK_DATA_DIR。}"
  data_dir="$home_dir/.cursor-byok"
fi
[[ "$data_dir" == /* ]] || die "CURSOR_BYOK_DATA_DIR 必须是绝对路径。"

database="$data_dir/cursor-byok.db"
if [[ -n "${CURSOR_DATABASE_URL:-}" ]]; then
  url="$CURSOR_DATABASE_URL"
  case "$url" in
    sqlite://*) database="${url#sqlite://}" ;;
    sqlite:*) database="${url#sqlite:}" ;;
    *) die "CURSOR_DATABASE_URL 必须是 sqlite:// 数据库路径。" ;;
  esac
  [[ -n "$database" ]] || die "CURSOR_DATABASE_URL 未指定数据库文件。"
  case "$database" in
    *\?*) die "CURSOR_DATABASE_URL 不支持查询参数（内存模式）。" ;;
    file:*) die "CURSOR_DATABASE_URL 不支持 SQLite URI 文件名。" ;;
  esac
  [[ "$database" != */ ]] || die "CURSOR_DATABASE_URL 必须是数据库文件，不是目录。"
  [[ "$database" == /* ]] || database="$PWD/$database"
fi

[[ -d "$data_dir" ]] || die "数据目录不存在: $data_dir"
database_dir="$(dirname -- "$database")"
[[ -d "$database_dir" ]] || die "数据库目录不存在: $database_dir"
resolved_data_dir="$(cd -- "$data_dir" && pwd -P)"
resolved_database_dir="$(cd -- "$database_dir" && pwd -P)"
[[ "$resolved_database_dir" == "$resolved_data_dir" ]] \
  || die "数据库必须是实例数据目录的直接子文件: ${database}（实例根: ${data_dir}）"
database="$resolved_database_dir/$(basename -- "$database")"
[[ -f "$database" ]] || die "数据库不存在: $database"
if [[ -L "$database" ]]; then
  die "数据库不能是符号链接: $database"
fi

if [[ "$assume_yes" != true ]]; then
  [[ -t 0 ]] || die "非交互执行必须传入 --yes。"
  printf '将清空调用、会话、缓存、本地规则和可安全结算的 worktree。\n'
  printf '保留: 数据库、模型配置、应用设置、插件目录、本地 CA。\n'
  printf '数据库: %s\n' "$database"
  printf '输入 RESET 继续: '
  read -r confirmation
  [[ "$confirmation" == "RESET" ]] || die "已取消。"
fi

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd -- "$repo_root"
exec cargo run --quiet --locked -p cursor-server --bin cursor-db-maintenance -- reset "$database"
