#!/usr/bin/env bash
# extract.sh 的回归测试:在临时目录复制脚本、替换默认输入并注入替身 go,
# 不读取真实 Cursor 安装,也不覆盖 protocols/cursor。
set -euo pipefail

BASH_BIN="${BASH:-$(command -v bash)}"

if ! command -v jq >/dev/null 2>&1; then
  echo "jq is required to run extract_test.sh" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
EXTRACT_SH="$SCRIPT_DIR/extract.sh"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/extract-test.XXXXXX")"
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

fingerprint() {
  local dir="$1"
  (
    cd "$dir"
    find . -type f -print | LC_ALL=C sort | while IFS= read -r file; do
      printf '%s ' "$file"
      cksum < "$file"
    done
  ) | cksum
}

write_daemon_marker() {
  local resources_app="$1"
  local marker="$resources_app/extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs"
  mkdir -p "$(dirname "$marker")"
  printf '// local-loop daemon marker\n' > "$marker"
}

make_app() {
  local app="$1"
  local version="$2"
  mkdir -p "$app/Contents/Resources/app"
  printf '{"name":"Cursor","version":"%s"}\n' "$version" \
    > "$app/Contents/Resources/app/package.json"
  printf 'makeMessageType(\n' > "$app/Contents/Resources/app/bundle.js"
  write_daemon_marker "$app/Contents/Resources/app"
}

make_app_with_package() {
  local app="$1"
  local package_json="$2"
  mkdir -p "$app/Contents/Resources/app"
  printf '%s\n' "$package_json" > "$app/Contents/Resources/app/package.json"
  printf 'makeMessageType(\n' > "$app/Contents/Resources/app/bundle.js"
  write_daemon_marker "$app/Contents/Resources/app"
}

make_flat_app() {
  local app="$1"
  local version="$2"
  local resources_dir="$3"
  mkdir -p "$app/$resources_dir"
  printf '{"name":"Cursor","version":"%s"}\n' "$version" \
    > "$app/$resources_dir/package.json"
  printf 'makeMessageType(\n' > "$app/$resources_dir/bundle.js"
  write_daemon_marker "$app/$resources_dir"
}

new_case() {
  CASE_DIR="$(mktemp -d "$TMP_ROOT/case.XXXXXX")"
  mkdir -p \
    "$CASE_DIR/support/cursor-protocol-extractor/scripts" \
    "$CASE_DIR/protocols/cursor" \
    "$CASE_DIR/server/proto" \
    "$CASE_DIR/bin"
  sed -e "s|^DEFAULT_APP_MACOS=.*|DEFAULT_APP_MACOS=\"$CASE_DEFAULT_APP\"|" \
    -e "s|^DEFAULT_APP_LINUX=.*|DEFAULT_APP_LINUX=\"$CASE_DEFAULT_APP\"|" \
    "$EXTRACT_SH" > "$CASE_DIR/support/cursor-protocol-extractor/scripts/extract.sh"
  printf 'OLD SNAPSHOT\n' > "$CASE_DIR/protocols/cursor/agent_v1.proto"
  printf 'OLD INTERNAL\n' > "$CASE_DIR/server/proto/localmock_agent.proto"
  TEST_SCRIPT="$CASE_DIR/support/cursor-protocol-extractor/scripts/extract.sh"
  TEST_OUTPUT="$CASE_DIR/protocols/cursor"
  TEST_INTERNAL="$CASE_DIR/server/proto"
  SAFE_OUTPUT="$CASE_DIR/full-extraction"
  TEST_LOG="$CASE_DIR/go.log"
  if ! grep -Fq "DEFAULT_APP_MACOS=\"$CASE_DEFAULT_APP\"" "$TEST_SCRIPT" \
    || ! grep -Fq "DEFAULT_APP_LINUX=\"$CASE_DEFAULT_APP\"" "$TEST_SCRIPT"; then
    echo "harness: failed to inject fixture default input into extract.sh" >&2
    exit 1
  fi
  if grep -Fq '/Applications/Cursor.app' "$TEST_SCRIPT"; then
    echo "harness: fixture extract.sh still references the real Cursor app" >&2
    exit 1
  fi
  cat > "$CASE_DIR/bin/go" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >> "$STUB_LOG"
output=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    -output)
      output="$2"
      shift 2
      ;;
    *)
      shift
      ;;
  esac
done
[[ -n "$output" ]]
mkdir -p "$output"
printf 'NEW SNAPSHOT\n' > "$output/agent_v1.proto"
STUB
  chmod +x "$CASE_DIR/bin/go"
}

run_extract_with_path() {
  local path_value="$1"
  shift
  set +e
  STUB_LOG="$TEST_LOG" PATH="$path_value" "$BASH_BIN" "$TEST_SCRIPT" "$@" \
    >"$CASE_DIR/stdout" 2>"$CASE_DIR/stderr"
  STATUS=$?
  set -e
}

run_extract() {
  run_extract_with_path "$CASE_DIR/bin:$PATH" "$@"
}

run_extract_from_case() {
  set +e
  (
    cd "$CASE_DIR"
    STUB_LOG="$TEST_LOG" PATH="$CASE_DIR/bin:$PATH" "$BASH_BIN" "$TEST_SCRIPT" "$@"
  ) >"$CASE_DIR/stdout" 2>"$CASE_DIR/stderr"
  STATUS=$?
  set -e
}

assert_rejected() {
  local label="$1"
  local before="$2"
  local expected="$3"
  local after
  if [[ "$STATUS" -eq 0 ]]; then
    fail "$label: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing default input' "$CASE_DIR/stderr"; then
    fail "$label: missing 'Refusing default input' message"
    return
  fi
  if ! grep -Fq "$expected" "$CASE_DIR/stderr"; then
    fail "$label: missing diagnostic '$expected'"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "$label: extractor was invoked"
    return
  fi
  after="$(fingerprint "$TEST_OUTPUT")"
  if [[ "$after" != "$before" ]]; then
    fail "$label: output snapshot changed"
    return
  fi
  pass
}

assert_temp_extracted() {
  local label="$1"
  local before="$2"
  local output
  if [[ "$STATUS" -ne 0 ]]; then
    fail "$label: expected success, got exit $STATUS"
    return
  fi
  if [[ ! -s "$TEST_LOG" ]]; then
    fail "$label: extractor was not invoked"
    return
  fi
  output="$(sed -n 's/^Full extraction: //p' "$CASE_DIR/stdout" | tail -1)"
  if [[ -z "$output" || ! -d "$output" ]]; then
    fail "$label: default output is not a temporary directory ($output)"
    return
  fi
  if [[ "$output" == "$TEST_OUTPUT" || "$output" == "$TEST_OUTPUT"/* ]]; then
    fail "$label: default output wrote the tracked snapshot"
    return
  fi
  if ! grep -Fq 'NEW SNAPSHOT' "$output/agent_v1.proto"; then
    fail "$label: unexpected output content"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "$label: tracked snapshot changed"
    return
  fi
  pass
}

assert_output_extracted() {
  local label="$1"
  local before="$2"
  local output="$3"
  if [[ "$STATUS" -ne 0 ]]; then
    fail "$label: expected success, got exit $STATUS"
    return
  fi
  if [[ ! -s "$TEST_LOG" ]]; then
    fail "$label: extractor was not invoked"
    return
  fi
  if ! grep -Fq 'NEW SNAPSHOT' "$output/agent_v1.proto"; then
    fail "$label: unexpected output content"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "$label: tracked snapshot changed"
    return
  fi
  pass
}

assert_tracked_output_rejected() {
  local label="$1"
  local before_protocol="$2"
  local before_internal="$3"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "$label: expected rejection, got exit 0"
    return 1
  fi
  if ! grep -Fq 'Refusing tracked protocol directory as extraction output' "$CASE_DIR/stderr"; then
    fail "$label: missing tracked-output diagnostic"
    return 1
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "$label: extractor was invoked"
    return 1
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before_protocol" ]]; then
    fail "$label: tracked protocol snapshot changed"
    return 1
  fi
  if [[ "$(fingerprint "$TEST_INTERNAL")" != "$before_internal" ]]; then
    fail "$label: server/proto snapshot changed"
    return 1
  fi
  return 0
}

# 守卫在创建临时目录前退出；这里确认没有留下 .tmp/.backup 残留。
assert_no_output_residue() {
  local label="$1"
  local output="$2"
  local parent
  local basename
  parent="$(dirname "$output")"
  basename="$(basename "$output")"
  if [[ -n "$(find "$parent" -maxdepth 1 -name ".${basename}.*" -print -quit)" ]]; then
    fail "$label: left temporary output residue"
    return 1
  fi
  return 0
}

test_syntax() {
  if "$BASH_BIN" -n "$EXTRACT_SH"; then
    pass
  else
    fail "syntax: bash -n failed"
  fi
}

test_default_match() {
  make_app "$TMP_ROOT/app-match" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-match"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_temp_extracted "default version match" "$before"
}

test_default_version_mismatch() {
  make_app "$TMP_ROOT/app-old" "3.14.27"
  CASE_DEFAULT_APP="$TMP_ROOT/app-old"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default version mismatch" "$before" "is Cursor 3.14.27, expected 3.27.22"
}

test_default_missing_package() {
  local app="$TMP_ROOT/app-no-package"
  mkdir -p "$app/Contents/Resources/app"
  printf 'makeMessageType(\n' > "$app/Contents/Resources/app/bundle.js"
  CASE_DEFAULT_APP="$app"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default missing package.json" "$before" "no package.json found"
}

test_default_missing_daemon_marker() {
  local app="$TMP_ROOT/app-no-daemon"
  mkdir -p "$app/Contents/Resources/app"
  printf '{"name":"Cursor","version":"3.27.22"}\n' > "$app/Contents/Resources/app/package.json"
  printf 'makeMessageType(\n' > "$app/Contents/Resources/app/bundle.js"
  CASE_DEFAULT_APP="$app"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default missing daemon marker" "$before" "missing the local-loop daemon marker"
}

test_default_empty_version() {
  make_app_with_package "$TMP_ROOT/app-empty-version" '{"name":"Cursor","version":""}'
  CASE_DEFAULT_APP="$TMP_ROOT/app-empty-version"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default empty version" "$before" "has no usable version"
}

test_default_missing_version() {
  make_app_with_package "$TMP_ROOT/app-missing-version" '{"name":"Cursor"}'
  CASE_DEFAULT_APP="$TMP_ROOT/app-missing-version"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default missing version" "$before" "cannot read a string version"
}

test_default_invalid_json() {
  make_app_with_package "$TMP_ROOT/app-invalid-json" '{"version":"3.27.22"'
  CASE_DEFAULT_APP="$TMP_ROOT/app-invalid-json"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default invalid JSON" "$before" "cannot read a string version"
}

test_default_missing_path() {
  CASE_DEFAULT_APP="$TMP_ROOT/app-absent"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default path missing" "$before" "is not a directory"
}

test_default_path_is_file() {
  printf 'not an app\n' > "$TMP_ROOT/app-file"
  CASE_DEFAULT_APP="$TMP_ROOT/app-file"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default path is a file" "$before" "is not a directory"
}

test_default_jq_missing() {
  make_app "$TMP_ROOT/app-jq-missing" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-jq-missing"
  new_case
  local before minbin
  minbin="$CASE_DIR/minbin"
  mkdir -p "$minbin"
  ln -s "$(command -v dirname)" "$minbin/dirname"
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract_with_path "$minbin"
  assert_rejected "default jq missing" "$before" "jq is required"
}

test_default_number_version() {
  make_app_with_package "$TMP_ROOT/app-number-version" '{"name":"Cursor","version":123}'
  CASE_DEFAULT_APP="$TMP_ROOT/app-number-version"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default number version" "$before" "cannot read a string version"
}

test_default_array_version() {
  make_app_with_package "$TMP_ROOT/app-array-version" '{"name":"Cursor","version":["3.27.22"]}'
  CASE_DEFAULT_APP="$TMP_ROOT/app-array-version"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_rejected "default array version" "$before" "cannot read a string version"
}

test_default_flat_resources_layout() {
  make_flat_app "$TMP_ROOT/app-flat" "3.27.22" "resources/app"
  CASE_DEFAULT_APP="$TMP_ROOT/app-flat"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_temp_extracted "default flat resources layout" "$before"
}

test_default_legacy_resources_layout() {
  make_flat_app "$TMP_ROOT/app-legacy" "3.27.22" "Resources/app"
  CASE_DEFAULT_APP="$TMP_ROOT/app-legacy"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_temp_extracted "default legacy resources layout" "$before"
}

test_default_appimage_layout() {
  make_flat_app "$TMP_ROOT/app-appimage" "3.27.22" "usr/share/cursor/resources/app"
  CASE_DEFAULT_APP="$TMP_ROOT/app-appimage"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  assert_temp_extracted "default AppImage layout" "$before"
}

test_explicit_old_version_with_output() {
  make_app "$TMP_ROOT/app-explicit-old" "3.14.27"
  CASE_DEFAULT_APP="$TMP_ROOT/app-absent"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$TMP_ROOT/app-explicit-old" "$SAFE_OUTPUT"
  assert_output_extracted "explicit old version" "$before" "$SAFE_OUTPUT"
}

test_explicit_input_defaults_to_temp() {
  make_app "$TMP_ROOT/app-explicit-temp" "3.14.27"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$TMP_ROOT/app-explicit-temp"
  assert_temp_extracted "explicit input with default output" "$before"
}

test_explicit_tracked_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-output" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$TMP_ROOT/app-tracked-output" "$TEST_OUTPUT"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "explicit tracked output: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing tracked protocol directory as extraction output' "$CASE_DIR/stderr"; then
    fail "explicit tracked output: missing tracked-output diagnostic"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "explicit tracked output: extractor was invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "explicit tracked output: tracked snapshot changed"
    return
  fi
  pass
}

test_explicit_tracked_file_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-file" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$TEST_OUTPUT/agent_v1.proto"
  run_extract "$TMP_ROOT/app-tracked-file" "$output"
  if ! assert_tracked_output_rejected "explicit tracked file output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -f "$output" ]] || ! grep -Fq 'OLD SNAPSHOT' "$output"; then
    fail "explicit tracked file output: tracked file was replaced"
    return
  fi
  if ! assert_no_output_residue "explicit tracked file output" "$output"; then
    return
  fi
  pass
}

test_explicit_tracked_subdir_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-subdir" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$TEST_OUTPUT/newdir"
  run_extract "$TMP_ROOT/app-tracked-subdir" "$output"
  if ! assert_tracked_output_rejected "explicit tracked subdir output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ -e "$output" ]]; then
    fail "explicit tracked subdir output: output was created"
    return
  fi
  if ! assert_no_output_residue "explicit tracked subdir output" "$output"; then
    return
  fi
  pass
}

test_explicit_internal_file_output_rejected() {
  make_app "$TMP_ROOT/app-internal-file" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$TEST_INTERNAL/localmock_agent.proto"
  run_extract "$TMP_ROOT/app-internal-file" "$output"
  if ! assert_tracked_output_rejected "explicit internal proto file output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -f "$output" ]] || ! grep -Fq 'OLD INTERNAL' "$output"; then
    fail "explicit internal proto file output: internal proto file was replaced"
    return
  fi
  if ! assert_no_output_residue "explicit internal proto file output" "$output"; then
    return
  fi
  pass
}

test_explicit_internal_subdir_output_rejected() {
  make_app "$TMP_ROOT/app-internal-subdir" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$TEST_INTERNAL/newdir"
  run_extract "$TMP_ROOT/app-internal-subdir" "$output"
  if ! assert_tracked_output_rejected "explicit internal proto subdir output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ -e "$output" ]]; then
    fail "explicit internal proto subdir output: output was created"
    return
  fi
  if ! assert_no_output_residue "explicit internal proto subdir output" "$output"; then
    return
  fi
  pass
}

test_explicit_relative_tracked_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-relative" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  run_extract_from_case "$TMP_ROOT/app-tracked-relative" "protocols/cursor/agent_v1.proto"
  if ! assert_tracked_output_rejected "relative tracked file output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -f "$TEST_OUTPUT/agent_v1.proto" ]]; then
    fail "relative tracked file output: tracked file was replaced"
    return
  fi
  pass
}

test_explicit_dotdot_tracked_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-dotdot" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$CASE_DIR/protocols/cursor/../cursor/agent_v1.proto"
  run_extract "$TMP_ROOT/app-tracked-dotdot" "$output"
  if ! assert_tracked_output_rejected "dot-dot tracked file output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -f "$TEST_OUTPUT/agent_v1.proto" ]]; then
    fail "dot-dot tracked file output: tracked file was replaced"
    return
  fi
  pass
}

test_explicit_trailing_slash_tracked_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-slash" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$TEST_OUTPUT/"
  run_extract "$TMP_ROOT/app-tracked-slash" "$output"
  if ! assert_tracked_output_rejected "trailing-slash tracked output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -d "$TEST_OUTPUT" || ! -f "$TEST_OUTPUT/agent_v1.proto" ]]; then
    fail "trailing-slash tracked output: tracked directory was replaced"
    return
  fi
  pass
}

test_explicit_symlink_tracked_output_rejected() {
  make_app "$TMP_ROOT/app-tracked-link" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  ln -s "$TEST_OUTPUT" "$CASE_DIR/tracked-link"
  output="$CASE_DIR/tracked-link/agent_v1.proto"
  run_extract "$TMP_ROOT/app-tracked-link" "$output"
  if ! assert_tracked_output_rejected "symlink tracked file output" "$before_protocol" "$before_internal"; then
    return
  fi
  if [[ ! -L "$CASE_DIR/tracked-link" || ! -f "$TEST_OUTPUT/agent_v1.proto" ]]; then
    fail "symlink tracked file output: symlink or tracked file was replaced"
    return
  fi
  pass
}

test_explicit_internal_parent_output_rejected() {
  make_app "$TMP_ROOT/app-internal-parent" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before_protocol before_internal output
  before_protocol="$(fingerprint "$TEST_OUTPUT")"
  before_internal="$(fingerprint "$TEST_INTERNAL")"
  output="$CASE_DIR/server"
  run_extract "$TMP_ROOT/app-internal-parent" "$output"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "internal parent output: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing unsafe output directory' "$CASE_DIR/stderr"; then
    fail "internal parent output: missing unsafe-output diagnostic"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "internal parent output: extractor was invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before_protocol" ]]; then
    fail "internal parent output: tracked protocol snapshot changed"
    return
  fi
  if [[ "$(fingerprint "$TEST_INTERNAL")" != "$before_internal" ]]; then
    fail "internal parent output: server/proto snapshot changed"
    return
  fi
  pass
}

test_explicit_missing_does_not_fall_back() {
  make_app "$TMP_ROOT/app-default-match" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-default-match"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$TMP_ROOT/app-explicit-missing" "$SAFE_OUTPUT"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "explicit missing input: expected failure, got exit 0"
    return
  fi
  if ! grep -Fq 'No supported Cursor JS bundle found' "$CASE_DIR/stderr"; then
    fail "explicit missing input: missing no-bundle message"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "explicit missing input: extractor was invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "explicit missing input: output snapshot changed"
    return
  fi
  pass
}

test_explicit_file_is_passed_to_extractor() {
  local file="$TMP_ROOT/plain.js"
  printf '// no protocol marker\n' > "$file"
  make_app "$TMP_ROOT/app-unused" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$file" "$SAFE_OUTPUT"
  assert_output_extracted "explicit plain file" "$before" "$SAFE_OUTPUT"
}

test_extra_arguments_rejected() {
  make_app "$TMP_ROOT/app-extra-args" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-extra-args"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$TMP_ROOT/app-extra-args" "$TEST_OUTPUT" extra
  if [[ "$STATUS" -eq 0 ]]; then
    fail "extra arguments: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Usage:' "$CASE_DIR/stderr"; then
    fail "extra arguments: missing usage message"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "extra arguments: extractor was invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "extra arguments: output snapshot changed"
    return
  fi
  pass
}

test_output_ancestor_rejected() {
  make_app "$TMP_ROOT/app-ancestor" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-ancestor"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$CASE_DEFAULT_APP" "$CASE_DIR"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "output ancestor: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing unsafe output directory' "$CASE_DIR/stderr"; then
    fail "output ancestor: missing unsafe-output diagnostic"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "output ancestor: extractor was invoked"
    return
  fi
  if [[ ! -f "$TEST_SCRIPT" ]]; then
    fail "output ancestor: test repository was moved or replaced"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "output ancestor: output snapshot changed"
    return
  fi
  pass
}

test_output_protocol_parent_rejected() {
  make_app "$TMP_ROOT/app-protocol-parent" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-protocol-parent"
  new_case
  local before
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract "$CASE_DEFAULT_APP" "$CASE_DIR/protocols"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "output protocol parent: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing unsafe output directory' "$CASE_DIR/stderr"; then
    fail "output protocol parent: missing unsafe-output diagnostic"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "output protocol parent: extractor was invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "output protocol parent: tracked snapshot changed"
    return
  fi
  pass
}

test_output_contains_input_rejected() {
  local container="$TMP_ROOT/input-container"
  local app="$container/app"
  make_app "$app" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-unused"
  new_case
  run_extract "$app" "$container"
  if [[ "$STATUS" -eq 0 ]]; then
    fail "output contains input: expected rejection, got exit 0"
    return
  fi
  if ! grep -Fq 'Refusing output directory that contains an input bundle' "$CASE_DIR/stderr"; then
    fail "output contains input: missing containment diagnostic"
    return
  fi
  if [[ -s "$TEST_LOG" ]]; then
    fail "output contains input: extractor was invoked"
    return
  fi
  if [[ ! -f "$app/Contents/Resources/app/bundle.js" ]]; then
    fail "output contains input: input tree was modified"
    return
  fi
  pass
}

test_schema_only_chunk_is_selected() {
  make_app "$TMP_ROOT/app-schema-chunk" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-schema-chunk"
  cat > "$TMP_ROOT/app-schema-chunk/Contents/Resources/app/schema-chunk.js" <<'EOF'
class xr extends ye{static $p(){return"agent.v1."}static $(){return["SchemaOnly|1 id 9"]}}
EOF
  new_case
  local before input_count expected_chunk
  before="$(fingerprint "$TEST_OUTPUT")"
  expected_chunk="$(cd "$TMP_ROOT/app-schema-chunk/Contents/Resources/app" && pwd -P)/schema-chunk.js"
  run_extract
  assert_temp_extracted "schema-only chunk" "$before"
  input_count="$(grep -Fxc -- '-input' "$TEST_LOG")"
  if [[ "$input_count" -ne 2 ]]; then
    fail "schema-only chunk: expected 2 -input, got $input_count"
    return
  fi
  if ! grep -Fxq -- "$expected_chunk" "$TEST_LOG"; then
    fail "schema-only chunk: schema chunk was not passed to the extractor"
    return
  fi
}

test_extractor_flag_contract() {
  make_app "$TMP_ROOT/app-flags" "3.27.22"
  CASE_DEFAULT_APP="$TMP_ROOT/app-flags"
  new_case
  local before output_arg output_dir inputs
  before="$(fingerprint "$TEST_OUTPUT")"
  run_extract
  if [[ "$STATUS" -ne 0 ]]; then
    fail "extractor flag contract: expected success, got exit $STATUS"
    return
  fi
  if [[ ! -s "$TEST_LOG" ]]; then
    fail "extractor flag contract: extractor was not invoked"
    return
  fi
  if [[ "$(fingerprint "$TEST_OUTPUT")" != "$before" ]]; then
    fail "extractor flag contract: tracked snapshot changed"
    return
  fi
  output_dir="$(sed -n 's/^Full extraction: //p' "$CASE_DIR/stdout" | tail -1)"
  if [[ -z "$output_dir" || ! -d "$output_dir" ]]; then
    fail "extractor flag contract: default output is not a temporary directory"
    return
  fi
  if ! grep -Fq 'NEW SNAPSHOT' "$output_dir/agent_v1.proto"; then
    fail "extractor flag contract: unexpected output content"
    return
  fi
  for flag in -skip-format -strict -output -input; do
    if ! grep -Fxq -- "$flag" "$TEST_LOG"; then
      fail "extractor flag contract: missing $flag"
      return
    fi
  done
  if grep -Fxq -- '-strict=false' "$TEST_LOG"; then
    fail "extractor flag contract: strict was explicitly disabled"
    return
  fi
  output_arg="$(awk 'previous == "-output" { print; exit } { previous = $0 }' "$TEST_LOG")"
  if [[ "$output_arg" == "$TEST_OUTPUT" || "$output_arg" == "$TEST_OUTPUT"/* ]]; then
    fail "extractor flag contract: extractor wrote directly to the tracked snapshot"
    return
  fi
  inputs="$(grep -Fxc -- '-input' "$TEST_LOG")"
  if [[ "$inputs" -ne 1 ]]; then
    fail "extractor flag contract: expected 1 -input, got $inputs"
    return
  fi
  pass
}

test_syntax
test_default_match
test_default_version_mismatch
test_default_missing_package
test_default_missing_daemon_marker
test_default_empty_version
test_default_missing_version
test_default_invalid_json
test_default_missing_path
test_default_path_is_file
test_default_jq_missing
test_default_number_version
test_default_array_version
test_default_flat_resources_layout
test_default_legacy_resources_layout
test_default_appimage_layout
test_explicit_old_version_with_output
test_explicit_input_defaults_to_temp
test_explicit_tracked_output_rejected
test_explicit_tracked_file_output_rejected
test_explicit_tracked_subdir_output_rejected
test_explicit_internal_file_output_rejected
test_explicit_internal_subdir_output_rejected
test_explicit_relative_tracked_output_rejected
test_explicit_dotdot_tracked_output_rejected
test_explicit_trailing_slash_tracked_output_rejected
test_explicit_symlink_tracked_output_rejected
test_explicit_internal_parent_output_rejected
test_explicit_missing_does_not_fall_back
test_explicit_file_is_passed_to_extractor
test_extra_arguments_rejected
test_output_ancestor_rejected
test_output_protocol_parent_rejected
test_output_contains_input_rejected
test_schema_only_chunk_is_selected
test_extractor_flag_contract

printf '%d passed, %d failed\n' "$PASS" "$FAIL"
[[ "$FAIL" -eq 0 ]]