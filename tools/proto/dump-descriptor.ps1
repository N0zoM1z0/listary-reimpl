# Dump the serialized protobuf FileDescriptorProto embedded in a generated C#
# *Reflection class of the reference Listary install.
#
# The obfuscator encrypts the descriptor's base64 literal, so instead of
# decrypting it statically we let the CLR run the class's static constructor
# and read FileDescriptor.SerializedData back out.
#
# Usage (from WSL):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w tools/proto/dump-descriptor.ps1)" `
#       -ListaryDir 'C:\Program Files\Listary' -TypeName 'Listary.MiniCore.IndexedSearchServiceReflection' `
#       -OutFile '<windows path>\IndexedSearchService.desc'
param(
    [string]$ListaryDir = 'C:\Program Files\Listary',
    [string]$Assembly = 'Listary.exe',
    [Parameter(Mandatory = $true)][string]$TypeName,
    [Parameter(Mandatory = $true)][string]$OutFile
)

$ErrorActionPreference = 'Stop'

# The reference app relies on app.config binding redirects (e.g. System.Memory),
# which a PowerShell host does not apply. Resolve every request by simple name from
# the install directory. The handler is compiled C#: a PowerShell scriptblock
# handler invoked from a CLR loader callback can deadlock the host.
Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Reflection;
public static class LrSimpleNameResolver {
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
}
"@
[LrSimpleNameResolver]::Install($ListaryDir)

$asm = [System.Reflection.Assembly]::LoadFrom((Join-Path $ListaryDir $Assembly))
$type = $asm.GetType($TypeName, $true)
$descriptor = $type.GetProperty('Descriptor').GetValue($null, $null)
$bytes = $descriptor.SerializedData.ToByteArray()
[System.IO.File]::WriteAllBytes($OutFile, $bytes)
Write-Output ("{0}: {1} bytes ({2})" -f $TypeName, $bytes.Length, $descriptor.Name)
