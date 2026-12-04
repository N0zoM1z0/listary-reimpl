#!/usr/bin/env bash
set -euo pipefail

# Decompile one .NET assembly of the reference Listary install into re-cache/ilspy/<name>/.
# Raw decompiler output never leaves re-cache/ (gitignored).
#
# Usage:
#   ./scripts/ilspy-dump.sh <Assembly.dll|exe> [extra ilspycmd args...]
#
# Environment overrides:
#   LISTARY_DIR  Reference install (default: "/mnt/c/Program Files/Listary")
#   ILSPYCMD     ilspycmd binary (default: ~/.dotnet/tools/ilspycmd)

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <Assembly.dll|exe> [extra ilspycmd args...]" >&2
  exit 2
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LISTARY_DIR="${LISTARY_DIR:-/mnt/c/Program Files/Listary}"
ILSPYCMD="${ILSPYCMD:-${HOME}/.dotnet/tools/ilspycmd}"

ASM="$1"
shift
[[ "${ASM}" == /* ]] || ASM="${LISTARY_DIR}/${ASM}"
NAME="$(basename "${ASM}")"
OUT="${ROOT_DIR}/re-cache/ilspy/${NAME%.*}"

mkdir -p "${OUT}"
# -p: emit a project tree (one file per type); -r: resolve references next to the target.
# nice + a single run keeps CPU usage polite on a shared workstation.
exec nice -n 10 "${ILSPYCMD}" -p -o "${OUT}" -r "$(dirname "${ASM}")" "$@" "${ASM}"
