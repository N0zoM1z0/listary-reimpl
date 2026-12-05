#!/usr/bin/env bash
set -euo pipefail

# Build the file-app adapter fixtures and run `listary-reimpl --selftest-fileapps`
# against them (from WSL2, on the Windows host).
#
#   tools/fixtures/fileapps/WpfFixture.cs -> Files.exe, OneCommander.exe, wps.exe
#   crates/app/examples/fixture_dialogs.rs -> WinRAR.exe, Explzh.exe
#
# Everything lands in %TEMP%\lr-fixtures; the fixtures run offscreen and are
# closed by the test. Needs the .NET Framework 4 C# compiler (part of Windows).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET=x86_64-pc-windows-gnu
WIN_TEMP="$(cmd.exe /c echo %TEMP% </dev/null 2>/dev/null | tr -d '\r')"
OUT_WIN="${WIN_TEMP}\\lr-fixtures"
OUT="$(wslpath -u "${OUT_WIN}")"
FW_WIN='C:\Windows\Microsoft.NET\Framework64\v4.0.30319'
CSC="$(wslpath -u "${FW_WIN}")/csc.exe"

cd "${ROOT_DIR}"
cargo build --release --target "${TARGET}" -p lr-app --bin listary-reimpl --example fixture_dialogs
mkdir -p "${OUT}"
cp "target/${TARGET}/release/listary-reimpl.exe" "${OUT}/"
for name in WinRAR Explzh; do
  cp "target/${TARGET}/release/examples/fixture_dialogs.exe" "${OUT}/${name}.exe"
done

"${CSC}" /nologo /target:winexe /out:"${OUT_WIN}\\Files.exe" \
  /r:"${FW_WIN}\\WPF\\PresentationFramework.dll" /r:"${FW_WIN}\\WPF\\PresentationCore.dll" \
  /r:"${FW_WIN}\\WPF\\WindowsBase.dll" /r:System.Xaml.dll \
  /r:"${FW_WIN}\\WPF\\UIAutomationProvider.dll" /r:"${FW_WIN}\\WPF\\UIAutomationTypes.dll" \
  "$(wslpath -w tools/fixtures/fileapps/WpfFixture.cs)" </dev/null
for name in OneCommander wps; do
  cp "${OUT}/Files.exe" "${OUT}/${name}.exe"
done

cd "${OUT}"
./listary-reimpl.exe --selftest-fileapps "${OUT_WIN}" </dev/null
