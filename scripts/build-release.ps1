# Compila el ejecutable que se publica y comprueba que no contiene rutas de este equipo.
#
# Uso:  powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
# El resultado queda en target\release\takeout-meta.exe.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }

Push-Location $root
try {
    $ErrorActionPreference = 'Continue'
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    $ErrorActionPreference = 'Stop'
} finally {
    Pop-Location
}

$exe = Join-Path $root 'target\release\takeout-meta.exe'
$bytes = [IO.File]::ReadAllBytes($exe)
$ascii = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
$utf16 = [Text.Encoding]::Unicode.GetString($bytes)
$utf16odd = [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1)
foreach ($path in @($env:USERPROFILE, $cargoHome, $root)) {
    foreach ($text in @($ascii, $utf16, $utf16odd)) {
        if ($text.IndexOf($path, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "$exe still contains a local path"
        }
    }
}
if ($ascii.IndexOf('VCRUNTIME140.dll', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    throw "$exe depends on the Visual C++ runtime (crt-static was not applied)"
}
"OK: $exe"
"    $($bytes.Length) bytes, no local paths, static CRT"
"    SHA-256 $((Get-FileHash $exe -Algorithm SHA256).Hash)"
