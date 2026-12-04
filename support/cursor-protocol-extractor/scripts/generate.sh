#!/usr/bin/env bash
# generate.sh 根据 route-manifest.json 的最终快照生成 Go 消息包。
# Rust 始终消费裁剪后的 tracked 快照;显式 --proto-dir 只用于对完整提取结果
# 做同包审计,不改变 Rust 输入。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd -P)"
REPOSITORY_DIR="$(cd "$PROJECT_DIR/../.." && pwd -P)"
MANIFEST="$PROJECT_DIR/route-manifest.json"
PROTO_DIR="$REPOSITORY_DIR/protocols/cursor"
INTERNAL_MANIFEST="$REPOSITORY_DIR/server/proto/wire-manifest.json"
INTERNAL_PROTO_DIR="$REPOSITORY_DIR/server/proto"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --proto-dir)
      [[ $# -ge 2 ]] || { echo "--proto-dir requires a value" >&2; exit 2; }
      PROTO_DIR="$2"
      shift 2
      ;;
    *)
      echo "Usage: $0 [--proto-dir DIR]" >&2
      exit 2
      ;;
  esac
done

[[ -d "$PROTO_DIR" ]] || { echo "Missing proto directory: $PROTO_DIR" >&2; exit 1; }
[[ -f "$MANIFEST" ]] || { echo "Missing route manifest: $MANIFEST" >&2; exit 1; }
[[ -f "$INTERNAL_MANIFEST" ]] || { echo "Missing internal manifest: $INTERNAL_MANIFEST" >&2; exit 1; }
command -v jq >/dev/null 2>&1 || { echo "jq is required to read $MANIFEST" >&2; exit 1; }
command -v protoc >/dev/null 2>&1 || {
  echo "protoc is required" >&2
  exit 1
}
command -v protoc-gen-go >/dev/null 2>&1 || {
  echo "protoc-gen-go is required" >&2
  exit 1
}

# 协议声明使用 proto3 optional(约 6.5k 个字段)。protoc 在 3.12-3.14 需要显式
# 传入 --experimental_allow_proto3_optional,3.15 起才默认开启。旧版本会直接以
# "This file contains proto3 optional fields, but --experimental_allow_proto3_optional
# was not set" 中断,这里提前给出可操作的提示。
PROTOC_VERSION="$(protoc --version | awk '{print $NF}')"
PROTOC_MAJOR="${PROTOC_VERSION%%.*}"
PROTOC_MINOR="${PROTOC_VERSION#*.}"
PROTOC_MINOR="${PROTOC_MINOR%%.*}"
PROTOC_OPTIONAL_READY=true
if [[ "$PROTOC_MAJOR" =~ ^[0-9]+$ ]] && [[ "$PROTOC_MINOR" =~ ^[0-9]+$ ]]; then
  if (( PROTOC_MAJOR < 3 )); then
    PROTOC_OPTIONAL_READY=false
  elif (( PROTOC_MAJOR == 3 && PROTOC_MINOR < 15 )); then
    PROTOC_OPTIONAL_READY=false
  fi
fi
if [[ "$PROTOC_OPTIONAL_READY" = false ]]; then
  echo "protoc 3.15+ is required (found libprotoc $PROTOC_VERSION):" >&2
  echo "the extracted schema uses proto3 optional fields." >&2
  echo "CI pins 31.1 via arduino/setup-protoc." >&2
  exit 1
fi

PROTO_FILES=()
while IFS= read -r PROTO_FILE; do
  [[ -n "$PROTO_FILE" ]] || continue
  if [[ ! -f "$PROTO_DIR/$PROTO_FILE" ]]; then
    echo "Missing Proto source: $PROTO_DIR/$PROTO_FILE" >&2
    exit 1
  fi
  PROTO_FILES+=( "$PROTO_DIR/$PROTO_FILE" )
done < <(jq -er '.outputs[].file' "$MANIFEST")

[[ "${#PROTO_FILES[@]}" -gt 0 ]] || { echo "manifest declares no proto files" >&2; exit 1; }

protoc \
  --proto_path="$PROTO_DIR" \
  --go_out="$PROJECT_DIR" \
  --go_opt="module=github.com/leookun/cursor-byok/cursor-proto" \
  "${PROTO_FILES[@]}"

# capture 需要外围 mock 类型。用独立的 proto package 生成到 gen/capture,
# 避免与 tracked 的 agent.v1/aiserver.v1 在 Go protobuf registry 中重名。
CAPTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cursor-capture-proto.XXXXXX")"
trap 'rm -rf "$CAPTURE_DIR"' EXIT
sed 's/^package agent\.v1;$/package capture.agent.v1;/' \
  "$INTERNAL_PROTO_DIR/localmock_agent.proto" > "$CAPTURE_DIR/localmock_agent.proto"
sed -e 's/^package aiserver\.v1;$/package capture.aiserver.v1;/' \
  -e 's/agent\.v1\./capture.agent.v1./g' \
  "$INTERNAL_PROTO_DIR/localmock_aiserver.proto" > "$CAPTURE_DIR/localmock_aiserver.proto"

(
  cd "$CAPTURE_DIR"
  protoc \
    --proto_path=. \
    --go_out="$PROJECT_DIR" \
    --go_opt="module=github.com/leookun/cursor-byok/cursor-proto" \
    --go_opt="Mlocalmock_agent.proto=github.com/leookun/cursor-byok/cursor-proto/gen/capture/agent/v1" \
    --go_opt="Mlocalmock_aiserver.proto=github.com/leookun/cursor-byok/cursor-proto/gen/capture/aiserver/v1" \
    localmock_agent.proto localmock_aiserver.proto
)

echo "Generated Go packages under: $PROJECT_DIR/gen"