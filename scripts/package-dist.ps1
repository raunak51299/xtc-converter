<#
.SYNOPSIS
    Package the portable Windows dist: exe + full non-system DLL closure.

.DESCRIPTION
    Copies -Exe into -DistDir, then walks the DLL import closure with
    objdump -p (the exe, every DLL already present in -DistDir, and every
    DLL copied in). Any non-system import missing from -DistDir is copied
    from -Msys2Bin; an import found in neither place fails loudly.
    Idempotent: re-running copies nothing new once the closure is complete.

    System DLLs (inbox Windows DLLs, never copied and never required):
    kernel32, ntdll, msvcrt, advapi32, user32, gdi32, ole32, shell32,
    dwmapi, imm32, opengl32, propsys, shlwapi, uxtheme, userenv, ws2_32,
    bcryptprimitives, uiautomationcore, and anything matching
    api-ms-win-* or ext-ms-win-* (all case-insensitive). oleaut32, rpcrt4,
    usp10 and dwrite are also treated as system: they ship inbox in
    System32 and are imported by some bundled DLLs, but are not shipped
    by MSYS2 and must not be bundled.

    The repo LICENSE, when present at the repo root, is copied into the
    dist as LICENSE.txt for GPL compliance.

    If the dist exe is locked because the app is running, stop/close the
    app first (or rename-swap the old dist exe aside) before re-running;
    this script never kills a process.

.EXAMPLE
    .\scripts\package-dist.ps1
.EXAMPLE
    .\scripts\package-dist.ps1 -Exe target\release\xtc-converter.exe -DistDir dist\xtc-converter-win64 -Msys2Bin C:\msys64\mingw64\bin
#>
param(
    [string]$Exe = "target\release\xtc-converter.exe",
    [string]$DistDir = "dist\xtc-converter-win64",
    [string]$Msys2Bin = "C:\msys64\mingw64\bin"
)

$ErrorActionPreference = "Stop"

# Repo root is the parent of this script's folder (scripts\).
$RepoRoot = if ($PSScriptRoot) { Split-Path $PSScriptRoot -Parent } else { (Get-Location).Path }

function Resolve-RepoPath([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) { return $Path }
    return (Join-Path $RepoRoot $Path)
}

$Exe = Resolve-RepoPath $Exe
$DistDir = Resolve-RepoPath $DistDir
if (-not [System.IO.Path]::IsPathRooted($Msys2Bin)) {
    $Msys2Bin = Join-Path (Get-Location).Path $Msys2Bin
}

# --- 1. Validate exe, ensure DistDir, copy exe -------------------------------
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "Exe not found: '$Exe'. Build first (cargo build --release) or pass -Exe."
}
if (-not (Test-Path -LiteralPath $DistDir)) {
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
}
$DistExe = Join-Path $DistDir (Split-Path $Exe -Leaf)
Copy-Item -LiteralPath $Exe -Destination $DistExe -Force
Write-Host "Copied exe: $DistExe"

# --- 2. Locate objdump ---------------------------------------------------------
$Objdump = $null
$ObjdumpInMsys2 = Join-Path $Msys2Bin "objdump.exe"
if (Test-Path -LiteralPath $ObjdumpInMsys2 -PathType Leaf) {
    $Objdump = $ObjdumpInMsys2
} else {
    $cmd = Get-Command "objdump.exe" -ErrorAction SilentlyContinue
    if (-not $cmd) { $cmd = Get-Command "objdump" -ErrorAction SilentlyContinue }
    if ($cmd) { $Objdump = $cmd.Source }
}
if (-not $Objdump) {
    throw "objdump not found: not in '$Msys2Bin' and not on PATH. Install MSYS2 (mingw64) or pass -Msys2Bin pointing at its bin folder."
}
Write-Host "Using objdump: $Objdump"

# --- 3. System DLL classification ---------------------------------------------
$SystemDlls = @(
    "kernel32", "ntdll", "msvcrt", "advapi32", "user32", "gdi32", "ole32",
    "shell32", "dwmapi", "imm32", "opengl32", "propsys", "shlwapi",
    "uxtheme", "userenv", "ws2_32", "bcryptprimitives", "uiautomationcore",
    # Inbox Windows DLLs also imported by the bundled closure (see header).
    "oleaut32", "rpcrt4", "usp10", "dwrite"
)
$SystemSet = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
foreach ($s in $SystemDlls) { [void]$SystemSet.Add($s) }

function Test-SystemDll([string]$Name) {
    $base = ($Name -replace '\.dll$', '').ToLowerInvariant()
    if ($SystemSet.Contains($base)) { return $true }
    if ($base -like 'api-ms-win-*') { return $true }
    if ($base -like 'ext-ms-win-*') { return $true }
    return $false
}

function Get-Imports([string]$File) {
    $lines = & $Objdump -p $File 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "objdump -p failed (exit $LASTEXITCODE) for '$File': $lines"
    }
    $names = @()
    foreach ($line in $lines) {
        if ($line -match '^\s*DLL Name:\s*(\S+)\s*$') {
            $names += $Matches[1].Trim()
        }
    }
    return $names
}

# --- 4. Walk the import closure (BFS) ------------------------------------------
$queue = New-Object 'System.Collections.Generic.Queue[string]'
$visited = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
$missing = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
$newlyCopied = New-Object 'System.Collections.Generic.List[string]'

$queue.Enqueue($DistExe)
# Also inspect every DLL already present in DistDir (present/copied closure).
Get-ChildItem -LiteralPath $DistDir -Filter *.dll -File | ForEach-Object { $queue.Enqueue($_.FullName) }

while ($queue.Count -gt 0) {
    $file = $queue.Dequeue()
    if (-not $visited.Add($file)) { continue }
    foreach ($import in (Get-Imports $file)) {
        if (Test-SystemDll $import) { continue }
        $inDist = Join-Path $DistDir $import
        if (Test-Path -LiteralPath $inDist -PathType Leaf) {
            $queue.Enqueue($inDist)
            continue
        }
        $inMsys2 = Join-Path $Msys2Bin $import
        if (Test-Path -LiteralPath $inMsys2 -PathType Leaf) {
            Copy-Item -LiteralPath $inMsys2 -Destination $inDist -Force
            $newlyCopied.Add($import)
            Write-Host "Copied DLL: $import"
            $queue.Enqueue($inDist)
        } else {
            [void]$missing.Add($import)
        }
    }
}

# --- 5. LICENSE (GPL compliance) ----------------------------------------------
$licenseCopied = $false
$repoLicense = Join-Path $RepoRoot "LICENSE"
if (Test-Path -LiteralPath $repoLicense -PathType Leaf) {
    Copy-Item -LiteralPath $repoLicense -Destination (Join-Path $DistDir "LICENSE.txt") -Force
    $licenseCopied = $true
}

# --- 6. Summary / fail loudly on missing ---------------------------------------
$dllCount = @(Get-ChildItem -LiteralPath $DistDir -Filter *.dll -File).Count

if ($missing.Count -gt 0) {
    $missingList = @($missing) | Sort-Object
    Write-Host "Exe: $DistExe"
    Write-Host "DLL count: $dllCount"
    Write-Host "Newly copied DLLs: $(if ($newlyCopied.Count) { $newlyCopied -join ', ' } else { 'none' })"
    throw "FAIL: $($missingList.Count) non-system import(s) found neither in DistDir ('$DistDir') nor Msys2Bin ('$Msys2Bin'): $($missingList -join ', ')"
}

Write-Host "Exe: $DistExe"
Write-Host "DLL count: $dllCount"
Write-Host "Newly copied DLLs: $(if ($newlyCopied.Count) { $newlyCopied -join ', ' } else { 'none' })"
if ($licenseCopied) { Write-Host "LICENSE.txt copied from repo LICENSE" }
Write-Host "PASS: import closure satisfied - every non-system import resolves in $DistDir"
