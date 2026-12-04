# Decrypt obfuscated string literals of the reference Listary.exe.
#
# The obfuscator replaces literals with calls like `_E1EF._E070(21524)`.
# Instead of reimplementing its cipher, this script calls the obfuscator's
# own static decryptor through reflection for every id passed in, and
# writes `id<TAB>base64(utf8 string)` lines (base64 keeps newlines intact).
#
# Usage (from WSL):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w tools/ilspy/decrypt-strings.ps1)" `
#       -IdsFile '<win path to ids.txt>' -OutFile '<win path to strings.tsv>' [-TypeName _E1EF] [-MethodName _E070]
param(
    [string]$ListaryDir = 'C:\Program Files\Listary',
    [string]$Assembly = 'Listary.exe',
    [string]$TypeName = '_E1EF',
    [string]$MethodName = '_E070',
    [Parameter(Mandatory = $true)][string]$IdsFile,
    [Parameter(Mandatory = $true)][string]$OutFile
)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Reflection;
public static class LrSimpleNameResolver2 {
    static string dir;
    public static void Install(string d) {
        dir = d;
        AppDomain.CurrentDomain.AssemblyResolve += (s, e) => {
            string name = new AssemblyName(e.Name).Name;
            foreach (string ext in new[] { ".dll", ".exe" }) {
                string p = Path.Combine(dir, name + ext);
                if (File.Exists(p)) return Assembly.LoadFrom(p);
            }
            return null;
        };
    }
    // ILSpy renders private-use identifier chars (U+E000..U+F8FF) as `_EXXXX`.
    static string Unmangle(string n) {
        var sb = new System.Text.StringBuilder();
        for (int i = 0; i < n.Length; i++) {
            if (n[i] == '_' && i + 5 <= n.Length && (n[i + 1] == 'E' || n[i + 1] == 'F')) {
                int cp;
                if (int.TryParse(n.Substring(i + 1, 4), System.Globalization.NumberStyles.HexNumber, null, out cp) && cp >= 0xE000 && cp <= 0xF8FF) {
                    sb.Append((char)cp);
                    i += 4;
                    continue;
                }
            }
            sb.Append(n[i]);
        }
        return sb.ToString();
    }
    public static string[] Decrypt(Assembly asm, string typeName, string method, int[] ids) {
        typeName = Unmangle(typeName);
        method = Unmangle(method);
        Type t = null;
        Type[] all;
        try { all = asm.GetTypes(); } catch (ReflectionTypeLoadException e) { all = e.Types; }
        foreach (Type x in all) { if (x != null && x.Name == typeName) { t = x; break; } }
        if (t == null) throw new Exception("type not found: " + typeName);
        MethodInfo m = t.GetMethod(method, BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic, null, new[] { typeof(int) }, null);
        if (m == null) throw new Exception("method not found: " + method);
        string[] outp = new string[ids.Length];
        for (int i = 0; i < ids.Length; i++) {
            try {
                string s = (string)m.Invoke(null, new object[] { ids[i] });
                outp[i] = ids[i] + "\t" + Convert.ToBase64String(System.Text.Encoding.UTF8.GetBytes(s ?? ""));
            } catch (Exception e) {
                outp[i] = ids[i] + "\t!" + (e.InnerException ?? e).GetType().Name;
            }
        }
        return outp;
    }
}
"@
[LrSimpleNameResolver2]::Install($ListaryDir)
$asm = [System.Reflection.Assembly]::LoadFrom((Join-Path $ListaryDir $Assembly))
$ids = Get-Content $IdsFile | Where-Object { $_ -match '^\d+$' } | ForEach-Object { [int]$_ }
$lines = [LrSimpleNameResolver2]::Decrypt($asm, $TypeName, $MethodName, [int[]]$ids)
[System.IO.File]::WriteAllLines($OutFile, $lines)
Write-Output ("decrypted {0} ids" -f $lines.Length)
