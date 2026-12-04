#!/usr/bin/env bash
# verify_snapshot.sh 只读校验 tracked 3.27.22 协议快照、route manifest 与
# 协议 fixture provenance。它不重新提取客户端,也不证明 bundle hash。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPOSITORY_DIR="${1:-$(cd "$SCRIPT_DIR/../../.." && pwd)}"
PROTO_DIR="$REPOSITORY_DIR/protocols/cursor"
EXTRACT_SCRIPT="$REPOSITORY_DIR/support/cursor-protocol-extractor/scripts/extract.sh"
MANIFEST="$REPOSITORY_DIR/support/cursor-protocol-extractor/route-manifest.json"
FIXTURE_DIR="$REPOSITORY_DIR/server/src/tests/fixtures/protocol"
PROVENANCE_FILE="$FIXTURE_DIR/README.md"

fail() {
  echo "protocol snapshot: $*" >&2
  exit 1
}

command -v jq >/dev/null 2>&1 || fail "jq is required to read the route manifest"
[[ -d "$PROTO_DIR" ]] || fail "missing protocol directory: $PROTO_DIR"
[[ -f "$EXTRACT_SCRIPT" ]] || fail "missing extractor script: $EXTRACT_SCRIPT"
[[ -f "$MANIFEST" ]] || fail "missing route manifest: $MANIFEST"

EXPECTED_VERSION="$(sed -n 's/^EXPECTED_CURSOR_VERSION="\([^"]*\)"$/\1/p' "$EXTRACT_SCRIPT")"
[[ -n "$EXPECTED_VERSION" ]] || fail "extract.sh does not pin EXPECTED_CURSOR_VERSION"
MANIFEST_VERSION="$(jq -er '.clientVersion' "$MANIFEST")" || fail "manifest has no clientVersion"
[[ "$MANIFEST_VERSION" == "$EXPECTED_VERSION" ]] ||
  fail "manifest declares client $MANIFEST_VERSION, expected $EXPECTED_VERSION"

EXPECTED_FILES=()
while IFS=$'\t' read -r FILE PACKAGE; do
  [[ -n "$FILE" ]] || continue
  EXPECTED_FILES+=("$FILE")
  FILE_PATH="$PROTO_DIR/$FILE"
  [[ -s "$FILE_PATH" ]] || fail "missing or empty protocol snapshot: $FILE"
  DECLARATIONS="$(grep -c '^package ' "$FILE_PATH" || true)"
  [[ "$DECLARATIONS" == 1 ]] || fail "$FILE must declare exactly one package, found ${DECLARATIONS:-0}"
  ACTUAL_PACKAGE="$(sed -n 's/^package \([^;]*\);$/\1/p' "$FILE_PATH")"
  [[ "$ACTUAL_PACKAGE" == "$PACKAGE" ]] ||
    fail "$FILE declares package '$ACTUAL_PACKAGE', expected '$PACKAGE'"
done < <(jq -r '.outputs[] | "\(.file)\t\(.package)"' "$MANIFEST")
[[ "${#EXPECTED_FILES[@]}" -gt 0 ]] || fail "manifest declares no outputs"

EXTRA_FILES=()
while IFS= read -r FILE; do
  [[ -n "$FILE" ]] || continue
  NAME="$(basename "$FILE")"
  FOUND=0
  for EXPECTED in "${EXPECTED_FILES[@]}"; do
    [[ "$NAME" == "$EXPECTED" ]] && FOUND=1
  done
  [[ "$FOUND" == 1 ]] || EXTRA_FILES+=("$NAME")
done < <(find "$PROTO_DIR" -maxdepth 1 -type f -name '*.proto' | sort)
[[ "${#EXTRA_FILES[@]}" -eq 0 ]] ||
  fail "tracked protocol directory has undeclared files: ${EXTRA_FILES[*]}"

find "$REPOSITORY_DIR/server/src/tests/fixtures" -name 'cursor-3.22*' -type f | grep -q . &&
  fail "old 3.22 protocol fixtures are still present"

[[ -d "$FIXTURE_DIR" ]] || fail "missing protocol fixture directory: $FIXTURE_DIR"
[[ -f "$PROVENANCE_FILE" ]] || fail "missing protocol fixture provenance: $PROVENANCE_FILE"
grep -qE '^- Client:' "$PROVENANCE_FILE" || fail "provenance has no Client line"
grep -qE '^- Source:' "$PROVENANCE_FILE" || fail "provenance has no Source line"

BINARIES=()
while IFS= read -r FILE; do
  [[ -n "$FILE" ]] || continue
  BINARIES+=("$FILE")
done < <(find "$FIXTURE_DIR" -maxdepth 1 -type f -name 'cursor-*.bin' | sort)
[[ "${#BINARIES[@]}" -gt 0 ]] || fail "no protocol binary fixtures under $FIXTURE_DIR"

for BINARY in "${BINARIES[@]}"; do
  NAME="$(basename "$BINARY")"
  [[ "$NAME" == cursor-"$EXPECTED_VERSION"-*.bin ]] ||
    fail "fixture $NAME does not declare client version $EXPECTED_VERSION"
  [[ -s "$BINARY" ]] || fail "fixture $NAME is empty"
  TEXT="$FIXTURE_DIR/${NAME%.bin}.textproto"
  [[ -s "$TEXT" ]] || fail "fixture $NAME has no matching textproto source"
  grep -Fq "\`$NAME\`" "$PROVENANCE_FILE" || fail "fixture $NAME is not documented in provenance"
  grep -Fq "\`$(basename "$TEXT")\`" "$PROVENANCE_FILE" ||
    fail "fixture source $(basename "$TEXT") is not documented in provenance"
  DIGEST="$(shasum -a 256 "$BINARY" | awk '{print $1}')"
  grep -Fq "$DIGEST" "$PROVENANCE_FILE" || fail "fixture $NAME has no matching SHA-256 in provenance"
done

printf 'protocol snapshot: %d proto files (%s), client %s, %d binary fixtures\n' \
  "${#EXPECTED_FILES[@]}" "protocols/cursor" "$EXPECTED_VERSION" "${#BINARIES[@]}"