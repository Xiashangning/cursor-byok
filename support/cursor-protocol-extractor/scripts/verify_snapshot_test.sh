#!/usr/bin/env bash
# verify_snapshot.sh 的负例回归:在临时目录构造协议快照、manifest 与 fixture
# provenance,不读取真实客户端,也不改写仓库快照。
set -euo pipefail

BASH_BIN="${BASH:-$(command -v bash)}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERIFY_SH="$SCRIPT_DIR/verify_snapshot.sh"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/verify-snapshot-test.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT

PASS=0
FAIL=0

pass() {
  PASS=$((PASS + 1))
}

fail() {
  echo "FAIL: $*" >&2
  FAIL=$((FAIL + 1))
}

write_repo() {
  CASE_DIR="$(mktemp -d "$TMP_ROOT/case.XXXXXX")"
  mkdir -p \
    "$CASE_DIR/support/cursor-protocol-extractor/scripts" \
    "$CASE_DIR/protocols/cursor" \
    "$CASE_DIR/server/src/tests/fixtures/protocol"
  cat > "$CASE_DIR/support/cursor-protocol-extractor/scripts/extract.sh" <<'EOF'
#!/usr/bin/env bash
EXPECTED_CURSOR_VERSION="3.27.22"
EOF
  cat > "$CASE_DIR/support/cursor-protocol-extractor/route-manifest.json" <<'EOF'
{
  "clientVersion": "3.27.22",
  "outputs": [
    {"package": "agent.v1", "file": "agent_v1.proto"},
    {"package": "aiserver.v1", "file": "aiserver_v1.proto"}
  ]
}
EOF
  printf 'syntax = "proto3";\n\npackage agent.v1;\n\nmessage Fixture {}\n' \
    > "$CASE_DIR/protocols/cursor/agent_v1.proto"
  printf 'syntax = "proto3";\n\npackage aiserver.v1;\n\nmessage Fixture {}\n' \
    > "$CASE_DIR/protocols/cursor/aiserver_v1.proto"
  printf '\x0a\x01x' > "$CASE_DIR/server/src/tests/fixtures/protocol/cursor-3.27.22-fixture.bin"
  printf 'fixture: "x"\n' > "$CASE_DIR/server/src/tests/fixtures/protocol/cursor-3.27.22-fixture.textproto"
  local digest
  digest="$(shasum -a 256 "$CASE_DIR/server/src/tests/fixtures/protocol/cursor-3.27.22-fixture.bin" | awk '{print $1}')"
  cat > "$CASE_DIR/server/src/tests/fixtures/protocol/README.md" <<EOF
# Protocol fixtures

- Client: \`Cursor.app\` (version \`3.27.22\`).
- Source: tracked \`protocols/cursor\` snapshot.

| Fixture | Source | SHA-256 |
| --- | --- | --- |
| \`cursor-3.27.22-fixture.bin\` | \`cursor-3.27.22-fixture.textproto\` | \`$digest\` |
EOF
  MANIFEST="$CASE_DIR/support/cursor-protocol-extractor/route-manifest.json"
  PROTO_DIR="$CASE_DIR/protocols/cursor"
  FIXTURE_DIR="$CASE_DIR/server/src/tests/fixtures/protocol"
  PROVENANCE="$FIXTURE_DIR/README.md"
}

replace_in_file() {
  local file="$1" old="$2" new="$3"
  sed "s|$old|$new|" "$file" > "$file.replaced"
  mv "$file.replaced" "$file"
}

run_verify() {
  set +e
  OUTPUT="$("$BASH_BIN" "$VERIFY_SH" "$CASE_DIR" 2>&1)"
  STATUS=$?
  set -e
}

assert_pass() {
  if [[ "$STATUS" -ne 0 ]]; then
    fail "$1: expected success, got exit $STATUS: $OUTPUT"
    return
  fi
  pass
}

assert_fail() {
  local expected="$2"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "$1: expected failure, got exit 0"
    return
  fi
  if ! grep -Fq "$expected" <<< "$OUTPUT"; then
    fail "$1: missing '$expected' in: $OUTPUT"
    return
  fi
  pass
}

write_repo
run_verify
assert_pass "valid snapshot"

write_repo
rm "$PROTO_DIR/aiserver_v1.proto"
run_verify
assert_fail "missing proto" "missing or empty protocol snapshot: aiserver_v1.proto"

write_repo
replace_in_file "$PROTO_DIR/agent_v1.proto" "package agent.v1;" "package agent.v2;"
run_verify
assert_fail "wrong package" "agent_v1.proto declares package 'agent.v2'"

write_repo
replace_in_file "$MANIFEST" '"clientVersion": "3.27.22"' '"clientVersion": "3.27.21"'
run_verify
assert_fail "manifest version drift" "manifest declares client 3.27.21, expected 3.27.22"

write_repo
printf 'syntax = "proto3";\n\npackage anyrun.v1;\n' > "$PROTO_DIR/anyrun_v1.proto"
run_verify
assert_fail "undeclared file" "tracked protocol directory has undeclared files: anyrun_v1.proto"

write_repo
printf '{"fixture":true}\n' > "$FIXTURE_DIR/cursor-3.22.12-old.json"
run_verify
assert_fail "old fixture" "old 3.22 protocol fixtures are still present"

write_repo
rm -rf "$FIXTURE_DIR"
run_verify
assert_fail "missing fixture directory" "missing protocol fixture directory"

write_repo
mv "$FIXTURE_DIR/cursor-3.27.22-fixture.bin" "$FIXTURE_DIR/cursor-3.27.21-fixture.bin"
replace_in_file "$PROVENANCE" "cursor-3.27.22-fixture.bin" "cursor-3.27.21-fixture.bin"
run_verify
assert_fail "fixture version drift" "fixture cursor-3.27.21-fixture.bin does not declare client version 3.27.22"

write_repo
replace_in_file "$PROVENANCE" '`cursor-3.27.22-fixture.textproto`' '`missing.textproto`'
run_verify
assert_fail "undocumented source" "fixture source cursor-3.27.22-fixture.textproto is not documented"

write_repo
printf '\x0a\x02xy' > "$FIXTURE_DIR/cursor-3.27.22-fixture.bin"
run_verify
assert_fail "sha drift" "has no matching SHA-256"

write_repo
replace_in_file "$PROVENANCE" "- Source:" "- Origin:"
run_verify
assert_fail "missing source" "provenance has no Source line"

printf '%d passed, %d failed\n' "$PASS" "$FAIL"
[[ "$FAIL" -eq 0 ]]