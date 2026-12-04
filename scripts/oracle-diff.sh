#!/usr/bin/env bash
set -euo pipefail

# Differential test: index the synthetic corpus with both the reference
# engine (through lr-oracle) and ours, run tools/oracle/queries.txt in
# keyword and fuzzy mode, and compare every match and score.
#
# Usage: ./scripts/oracle-diff.sh [--listary-table] [--regen]
#   --listary-table  use the installed Listary's pinyin table (exact parity)
#   --regen          regenerate the corpus (slow over /mnt/c)
# Environment: LISTARY_DIR (default "C:\Program Files\Listary")

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"
LISTARY_DIR="${LISTARY_DIR:-C:\\Program Files\\Listary}"
TABLE=()
REGEN=0
for a in "$@"; do
  case "$a" in
    --listary-table) TABLE=(--pinyin-table "${LISTARY_DIR}\\cnmatch.bin") ;;
    --regen) REGEN=1 ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done

WINTEMP="$(cmd.exe /c 'echo %TEMP%' 2>/dev/null </dev/null | tr -d '\r')"
WT="${WINTEMP}\\lr-oracle"
WT_WSL="$(wslpath -u "${WINTEMP}")/lr-oracle"
if [[ ${REGEN} == 1 || ! -d "${WT_WSL}/corpus" ]]; then
  python3 -I tools/oracle/gen_corpus.py "${WT_WSL}/corpus"
fi

cargo build --release --target x86_64-pc-windows-gnu -p lr-cli -p lr-oracle
BIN=target/x86_64-pc-windows-gnu/release
Q="$(wslpath -w tools/oracle/queries.txt)"
OUT=build/oracle
mkdir -p "${OUT}"

"${BIN}/lr.exe" index "${WT}\\corpus" -o "${WT}\\ours.lrix" "${TABLE[@]}" </dev/null
status=0
for mode in keyword fuzzy; do
  flag=()
  [[ ${mode} == fuzzy ]] && flag=(--fuzzy)
  "${BIN}/lr-oracle.exe" --dll "${LISTARY_DIR}\\listary_engine.dll" --corpus "${WT}\\corpus" \
    --queries "${Q}" --work "${WT}\\work-${mode}" -n 100000 "${flag[@]}" \
    >"${OUT}/ref-${mode}.jsonl" 2>"${OUT}/ref-${mode}.err" </dev/null
  "${BIN}/lr.exe" batch "${WT}\\ours.lrix" "${Q}" -n 100000 "${flag[@]}" "${TABLE[@]}" \
    >"${OUT}/ours-${mode}.jsonl" </dev/null
  echo "== ${mode}"
  python3 -I tools/oracle/compare.py "${OUT}/ref-${mode}.jsonl" "${OUT}/ours-${mode}.jsonl" || status=1
done
exit ${status}
