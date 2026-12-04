#!/usr/bin/env bash
# prune.sh 把完整提取结果裁剪为 manifest 声明的快照。
# 默认裁剪为 tracked 客户端协议;--manifest 用于 server/proto 的内部 wire。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd -P)"
MANIFEST="$PROJECT_DIR/route-manifest.json"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --manifest)
      [[ $# -ge 2 ]] || { echo "--manifest requires a value" >&2; exit 2; }
      MANIFEST="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    -*)
      echo "Usage: $0 [--manifest FILE] <full-extraction-dir> <output-dir>" >&2
      exit 2
      ;;
    *)
      break
      ;;
  esac
done

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 [--manifest FILE] <full-extraction-dir> <output-dir>" >&2
  exit 2
fi

INPUT_DIR="$(cd "$1" && pwd -P)"
MANIFEST="$(cd "$(dirname "$MANIFEST")" && pwd -P)/$(basename "$MANIFEST")"
OUTPUT_ARG="$2"
OUTPUT_PARENT="$(dirname "$OUTPUT_ARG")"
if [[ ! -d "$OUTPUT_PARENT" ]]; then
  echo "Parent directory does not exist: $OUTPUT_PARENT" >&2
  exit 1
fi
OUTPUT_DIR="$(cd "$OUTPUT_PARENT" && pwd -P)/$(basename "$OUTPUT_ARG")"

case "$OUTPUT_DIR" in
  "/"|"$HOME"|"$PROJECT_DIR"|"$SCRIPT_DIR"|"$INPUT_DIR")
    echo "Refusing unsafe output directory: $OUTPUT_DIR" >&2
    exit 1
    ;;
esac
case "$PROJECT_DIR" in
  "$OUTPUT_DIR"/*)
    echo "Refusing unsafe output directory: $OUTPUT_DIR contains $PROJECT_DIR" >&2
    exit 1
    ;;
esac

TEMP_DIR="$(mktemp -d "$(dirname "$OUTPUT_DIR")/.$(basename "$OUTPUT_DIR").tmp.XXXXXX")"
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

(
  cd "$PROJECT_DIR"
  go run ./prune -input "$INPUT_DIR" -manifest "$MANIFEST" -output "$TEMP_DIR"
)

if [[ -e "$OUTPUT_DIR" ]]; then
  BACKUP_DIR="$(mktemp -d "$(dirname "$OUTPUT_DIR")/.$(basename "$OUTPUT_DIR").backup.XXXXXX")"
  rmdir "$BACKUP_DIR"
  mv "$OUTPUT_DIR" "$BACKUP_DIR"
fi
mv "$TEMP_DIR" "$OUTPUT_DIR"
TEMP_DIR=""
if [[ -n "$BACKUP_DIR" ]]; then
  rm -rf "$BACKUP_DIR"
  BACKUP_DIR=""
fi