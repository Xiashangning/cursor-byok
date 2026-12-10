#!/usr/bin/env bash
# extract.sh 从 Cursor 安装目录安全提取 Proto 文件。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd -P)"
REPOSITORY_DIR="$(cd "$PROJECT_DIR/../.." && pwd -P)"
DEFAULT_APP_MACOS="/Applications/Cursor.app"
DEFAULT_APP_LINUX="/usr/share/cursor"
case "${OSTYPE:-}" in
  darwin*) INSTALLED_CURSOR_DEFAULT="$DEFAULT_APP_MACOS" ;;
  linux*) INSTALLED_CURSOR_DEFAULT="$DEFAULT_APP_LINUX" ;;
  *)
    echo "Unsupported host for default Cursor discovery: ${OSTYPE:-unknown}" >&2
    echo "Pass the extraction input explicitly: $0 /path/to/Cursor [output-dir]" >&2
    exit 1
    ;;
esac
INPUT_DEFAULT="$INSTALLED_CURSOR_DEFAULT"
# 基线版本的唯一来源;默认输入守卫与 manifest 不再各自硬编码。
MANIFEST="$PROJECT_DIR/route-manifest.json"
# 本地运行链路的 daemon bundle;缺少它就不是可提取的基线 local-loop 客户端。
DAEMON_MARKER="extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs"

if [[ $# -gt 2 ]]; then
  echo "Usage: $0 [input] [output-dir]" >&2
  exit 2
fi

INPUT_WAS_DEFAULT=0
if [[ $# -lt 1 ]]; then
  INPUT_WAS_DEFAULT=1
fi

INPUT_ROOT="${1:-$INPUT_DEFAULT}"

# 未显式给出输出目录时,完整提取只写一个新的临时目录。tracked 快照只能由
# prune.sh 按 route-manifest.json 生成,绝不在这里直接覆盖。
OUTPUT_WAS_DEFAULT=0
if [[ $# -lt 2 ]]; then
  OUTPUT_WAS_DEFAULT=1
fi
OUTPUT_DIR="${2:-}"

refuse_default() {
  echo "Refusing default input: $*" >&2
  echo "Pass the target app explicitly: $0 /path/to/Cursor.app [output-dir]" >&2
  echo "Explicit input skips version validation and does not require jq." >&2
  exit 1
}

# Cursor 客户端的 JS 根目录有三种受支持布局:
#   macOS .app:          <root>/Contents/Resources/app
#   解包后的安装目录:     <root>/Resources/app 或 <root>/resources/app
#   AppImage 解包根:      <root>/usr/share/cursor/resources/app
resolve_resources_app() {
  local root="$1"
  local candidate
  for candidate in \
    "$root/Contents/Resources/app" \
    "$root/Resources/app" \
    "$root/resources/app" \
    "$root/usr/share/cursor/resources/app"; do
    if [[ -f "$candidate/package.json" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

if [[ "$INPUT_WAS_DEFAULT" == 1 ]]; then
  if [[ ! -d "$INPUT_ROOT" ]]; then
    refuse_default "$INPUT_ROOT is not a directory."
  fi
  if ! RESOURCES_APP="$(resolve_resources_app "$INPUT_ROOT")"; then
    refuse_default "no package.json found under $INPUT_ROOT."
  fi
  if ! command -v jq >/dev/null 2>&1; then
    refuse_default "jq is required to verify the Cursor version."
  fi
  if ! EXPECTED_CURSOR_VERSION="$(jq -er '.clientVersion | strings | select(length > 0)' "$MANIFEST" 2>/dev/null)"; then
    refuse_default "cannot read a baseline clientVersion from $MANIFEST."
  fi
  if ! DETECTED_VERSION="$(jq -er '.version | strings' "$RESOURCES_APP/package.json" 2>/dev/null)"; then
    refuse_default "cannot read a string version from $RESOURCES_APP/package.json."
  fi
  if [[ -z "$DETECTED_VERSION" ]]; then
    refuse_default "$RESOURCES_APP/package.json has no usable version."
  fi
  if [[ "$DETECTED_VERSION" != "$EXPECTED_CURSOR_VERSION" ]]; then
    refuse_default "$INPUT_ROOT is Cursor $DETECTED_VERSION, expected $EXPECTED_CURSOR_VERSION."
  fi
  if [[ ! -s "$RESOURCES_APP/$DAEMON_MARKER" ]]; then
    refuse_default "$INPUT_ROOT is missing the local-loop daemon marker $DAEMON_MARKER."
  fi
fi

if [[ "$OUTPUT_WAS_DEFAULT" == 1 ]]; then
  OUTPUT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cursor-protocol-extract.XXXXXX")"
  rmdir "$OUTPUT_DIR"
fi

canonicalize_path() {
  local path="$1"
  local parent
  local base
  if [[ -d "$path" ]]; then
    (cd "$path" && pwd -P)
    return
  fi
  parent="$(dirname "$path")"
  base="$(basename "$path")"
  if [[ ! -d "$parent" ]]; then
    echo "Parent directory does not exist: $parent" >&2
    return 1
  fi
  printf '%s/%s\n' "$(cd "$parent" && pwd -P)" "$base"
}

# 文件输入只提取自身；目录输入优先解析受支持的 app 布局，再扫描工作台、
# 扩展宿主和扩展产物。
INPUT_PATHS=()

add_input() {
  local candidate="$1"
  local existing
  if [[ ! -f "$candidate" ]]; then
    return 0
  fi
  # 这两个变体宿主复制了不同版本的协议声明,不属于 local-loop 客户端基线;
  # 把它们当输入会产生无法证明一致的重复声明。
  case "$candidate" in
    */molten/*|*/cursor-resolver/dist/browser/*) return 0 ;;
  esac
  for existing in "${INPUT_PATHS[@]-}"; do
    [[ "$existing" == "$candidate" ]] && return
  done
  INPUT_PATHS+=("$candidate")
}

# 协议 marker 出现即视为输入候选，避免按文件名匹配漏掉改版后的新入口。
# newFieldList 覆盖只有字段表、没有工厂调用的旧式声明所在文件。
# static $() 覆盖只含 schema 类、没有工厂调用的 chunk（如 3.22 的 915.js）。
PROTOCOL_MARKER_PATTERN='makeMessageType\(|setEnumType\(|makeEnum\(|newFieldList\(|static \$\(\)'

if [[ -f "$INPUT_ROOT" ]]; then
  add_input "$INPUT_ROOT"
elif [[ -d "$INPUT_ROOT" ]]; then
  SCAN_ROOT="$INPUT_ROOT"
  if RESOLVED_APP="$(resolve_resources_app "$INPUT_ROOT")"; then
    SCAN_ROOT="$RESOLVED_APP"
  fi
  # 优先保留主工作台与扩展宿主，让它们的完整声明在合并时先落位。
  CANDIDATES=(
    "$SCAN_ROOT/out/vs/workbench/workbench.desktop.main.js"
    "$SCAN_ROOT/out/vs/workbench/workbench.glass.main.js"
    "$SCAN_ROOT/out/vs/workbench/api/node/extensionHostProcess.js"
    "$SCAN_ROOT/extensions/cursor-always-local/dist/main.js"
    "$SCAN_ROOT/extensions/cursor-agent-host/dist/main.js"
  )
  for CANDIDATE in "${CANDIDATES[@]}"; do
    add_input "$CANDIDATE"
  done
  while IFS= read -r JS_FILE; do
    add_input "$JS_FILE"
  done < <(grep -r -l -m1 -E "$PROTOCOL_MARKER_PATTERN" \
    --include="*.js" --include="*.mjs" --include="*.cjs" \
    --exclude-dir=node_modules --exclude-dir=molten "$SCAN_ROOT" 2>/dev/null | sort)
fi

if [[ -z "${INPUT_PATHS[*]-}" ]]; then
  echo "No supported Cursor JS bundle found under: $INPUT_ROOT" >&2
  echo "Install/update Cursor, or pass an explicit input bundle:" >&2
  echo "  $0 /path/to/Cursor.app [output-dir]" >&2
  exit 1
fi

for INDEX in "${!INPUT_PATHS[@]}"; do
  INPUT_PATHS[$INDEX]="$(canonicalize_path "${INPUT_PATHS[$INDEX]}")"
done
OUTPUT_DIR="$(canonicalize_path "$OUTPUT_DIR")"
CURRENT_DIR="$(pwd -P)"

# tracked 快照由 prune.sh / internal_wire.sh 生成；显式 output 等于或位于
# protocols/cursor、server/proto 内都必须拒绝，否则会替换 tracked 文件或创建
# 同名目录。OUTPUT_DIR 已规范化，因此相对路径、.. 和 symlink 都以物理路径比较。
PROTOCOL_BASELINE="$REPOSITORY_DIR/protocols/cursor"
if [[ -d "$PROTOCOL_BASELINE" ]]; then
  PROTOCOL_BASELINE="$(cd "$PROTOCOL_BASELINE" && pwd -P)"
fi
INTERNAL_BASELINE="$REPOSITORY_DIR/server/proto"
if [[ -d "$INTERNAL_BASELINE" ]]; then
  INTERNAL_BASELINE="$(cd "$INTERNAL_BASELINE" && pwd -P)"
fi
for TRACKED_DIR in "$PROTOCOL_BASELINE" "$INTERNAL_BASELINE"; do
  case "$OUTPUT_DIR" in
    "$TRACKED_DIR"|"$TRACKED_DIR"/*)
      echo "Refusing tracked protocol directory as extraction output: $OUTPUT_DIR" >&2
      echo "Run scripts/prune.sh / internal_wire.sh to update tracked protocol files." >&2
      exit 1
      ;;
  esac
done

case "$OUTPUT_DIR" in
  "/"|"$HOME"|"$PROJECT_DIR"|"$SCRIPT_DIR"|"$CURRENT_DIR")
    echo "Refusing unsafe output directory: $OUTPUT_DIR" >&2
    exit 1
    ;;
esac

# 输出目录若是仓库或 extractor 目录的祖先，下面的 mv 会把整个目录树换成
# 仅含 proto 的临时目录。显式 output 也必须拒绝，而不是只依赖默认路径。
case "$PROJECT_DIR" in
  "$OUTPUT_DIR"/*)
    echo "Refusing unsafe output directory: $OUTPUT_DIR contains $PROJECT_DIR" >&2
    exit 1
    ;;
esac

# protocols/ 与 server/ 是 tracked 快照的父目录；把祖先整体替换会连同协议
# 产物一起移走。
for TRACKED_DIR in "$PROTOCOL_BASELINE" "$INTERNAL_BASELINE"; do
  case "$TRACKED_DIR" in
    "$OUTPUT_DIR"/*)
      echo "Refusing unsafe output directory: $OUTPUT_DIR contains $TRACKED_DIR" >&2
      exit 1
      ;;
  esac
done
for INPUT_PATH in "${INPUT_PATHS[@]}"; do
  case "$INPUT_PATH" in
    "$OUTPUT_DIR"|"$OUTPUT_DIR"/*)
      echo "Refusing output directory that contains an input bundle: $OUTPUT_DIR" >&2
      exit 1
      ;;
  esac
done

OUTPUT_PARENT="$(dirname "$OUTPUT_DIR")"
OUTPUT_BASENAME="$(basename "$OUTPUT_DIR")"
TEMP_DIR="$(mktemp -d "$OUTPUT_PARENT/.${OUTPUT_BASENAME}.tmp.XXXXXX")"
BACKUP_DIR=""

cleanup() {
  if [[ -n "$TEMP_DIR" && -d "$TEMP_DIR" ]]; then
    rm -rf "$TEMP_DIR"
  fi
  if [[ -n "$BACKUP_DIR" && -e "$BACKUP_DIR" ]]; then
    if [[ ! -e "$OUTPUT_DIR" ]]; then
      mv "$BACKUP_DIR" "$OUTPUT_DIR"
    else
      rm -rf "$BACKUP_DIR"
    fi
  fi
}
trap cleanup EXIT

EXTRACT_ARGS=()
for INPUT_PATH in "${INPUT_PATHS[@]}"; do
  EXTRACT_ARGS+=( -input "$INPUT_PATH" )
done

(
  cd "$PROJECT_DIR"
  go run ./extractor \
    "${EXTRACT_ARGS[@]}" \
    -output "$TEMP_DIR" \
    -skip-format \
    -strict
)

if [[ -e "$OUTPUT_DIR" ]]; then
  BACKUP_DIR="$(mktemp -d "$OUTPUT_PARENT/.${OUTPUT_BASENAME}.backup.XXXXXX")"
  rmdir "$BACKUP_DIR"
  mv "$OUTPUT_DIR" "$BACKUP_DIR"
fi
mv "$TEMP_DIR" "$OUTPUT_DIR"
TEMP_DIR=""
if [[ -n "$BACKUP_DIR" ]]; then
  rm -rf "$BACKUP_DIR"
  BACKUP_DIR=""
fi
printf 'Full extraction: %s\n' "$OUTPUT_DIR"
if [[ "$OUTPUT_WAS_DEFAULT" == 1 ]]; then
  printf 'Run scripts/prune.sh with route-manifest.json to update protocols/cursor.\n'
fi
