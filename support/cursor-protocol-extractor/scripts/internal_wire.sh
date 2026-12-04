#!/usr/bin/env bash
# internal_wire.sh 从完整提取结果生成 server/proto 的 localmock 与 inference 文件。
# 只替换这三个生成文件,保留同目录手写的 wire-manifest.json。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd -P)"
REPOSITORY_DIR="$(cd "$PROJECT_DIR/../.." && pwd -P)"
SERVER_PROTO_DIR="$REPOSITORY_DIR/server/proto"
MANIFEST="$SERVER_PROTO_DIR/wire-manifest.json"
FILES=(localmock_agent.proto localmock_aiserver.proto local_loop_inference.proto)

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <full-extraction-dir>" >&2
  exit 2
fi
if [[ ! -d "$1" ]]; then
  echo "Not a directory: $1" >&2
  exit 1
fi

TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/internal-wire.XXXXXX")"
trap 'rm -rf "$TEMP_DIR"' EXIT

bash "$SCRIPT_DIR/prune.sh" --manifest "$MANIFEST" "$1" "$TEMP_DIR"
# The localmock agent file owns the four qualified agent types used by the
# localmock aiserver responses. Import that internal closure instead of the
# full client snapshot, whose model messages intentionally differ here.
grep -q '^import "agent_v1.proto";$' "$TEMP_DIR/localmock_aiserver.proto" ||
  { echo "localmock_aiserver.proto lost its agent_v1.proto import" >&2; exit 1; }
sed 's/^import "agent_v1.proto";$/import "localmock_agent.proto";/' \
  "$TEMP_DIR/localmock_aiserver.proto" > "$TEMP_DIR/localmock_aiserver.mapped.proto"
mv "$TEMP_DIR/localmock_aiserver.mapped.proto" "$TEMP_DIR/localmock_aiserver.proto"
for FILE in "${FILES[@]}"; do
  [[ -s "$TEMP_DIR/$FILE" ]] || { echo "prune produced no $FILE" >&2; exit 1; }
  cp "$TEMP_DIR/$FILE" "$SERVER_PROTO_DIR/$FILE"
done

echo "Updated internal wire under: $SERVER_PROTO_DIR"