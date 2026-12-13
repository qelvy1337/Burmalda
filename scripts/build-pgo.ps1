#Requires -Version 5.1
<#
.SYNOPSIS
Reproducible 2-pass LLVM IR-PGO builder for Burmalda (Windows x86_64-pc-windows-msvc).

.DESCRIPTION
Supports 3 explicit phases:
  - Generate: Builds Pass 1 instrumented binary (`--cfg burmalda_pgo_flush`, `-C profile-generate`, Fat LTO, CGU=1)
              with strict build.rs / proc-macro isolation via `--target` + `CARGO_TARGET_*_RUSTFLAGS`.
  - Merge:    Validates `.profraw` (> 64 KB), runs `llvm-profdata merge`, and exports `--topn=25` summary.
  - Use:      Builds final Pass 2 PGO-optimized binary (`-C profile-use`, Fat LTO, CGU=1, `-pgo-warn-missing-function`)
              and checks `pass2-build.log` for hot-function profile mismatches.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$SourceDir,

    [Parameter(Mandatory = $true)]
    [ValidateSet('Generate', 'Merge', 'Use')]
    [string]$Phase,

    [Parameter(Mandatory = $true)]
    [string]$BuildId,

    [string]$PgoDir = (Join-Path $env:LOCALAPPDATA 'burmalda-pgo\m27'),
    [string]$Target = 'x86_64-pc-windows-msvc',
    [ValidateSet('x86-64-v3', 'raptorlake', 'alderlake', 'native')]
    [string]$TargetCpu = 'x86-64-v3',
    [int]$VpCountersPerSite = 6,
    [string]$BinName = 'burmalda',
    [string]$ProfdataPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-Logged {
    param(
        [string]$Label,
        [string]$LogFile,
        [scriptblock]$Command
    )
    Write-Host "`n=== $Label ===" -ForegroundColor Cyan
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Command 2>&1 | Tee-Object -FilePath $LogFile
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }
    if ($code -ne 0) {
        throw "$Label failed with exit code $code (see $LogFile)"
    }
}

if ($PgoDir -match '\s') {
    throw "PgoDir must not contain whitespace: $PgoDir"
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$resolvedSource = if ([System.IO.Path]::IsPathRooted($SourceDir)) {
    (Resolve-Path $SourceDir).Path
} else {
    (Resolve-Path (Join-Path $repoRoot $SourceDir)).Path
}

if (-not (Test-Path (Join-Path $resolvedSource 'Cargo.toml'))) {
    throw "Cargo.toml not found in SourceDir: $resolvedSource"
}

$env:RUSTUP_TOOLCHAIN = 'stable'
$sysroot = (& rustc --print sysroot).Trim()
if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($sysroot)) {
    throw "Failed to resolve rustc sysroot"
}
$llvmProfdata = Join-Path $sysroot "lib\rustlib\$Target\bin\llvm-profdata.exe"
if (-not (Test-Path $llvmProfdata)) {
    throw "Missing $llvmProfdata. Install via: rustup component add llvm-tools"
}

New-Item -ItemType Directory -Force -Path $PgoDir | Out-Null
$mergedProfdata = Join-Path $PgoDir 'merged.profdata'
$targetBase = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
    if ([System.IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $resolvedSource $env:CARGO_TARGET_DIR
    }
} else {
    Join-Path $resolvedSource 'target'
}
$releaseDir = Join-Path $targetBase "$Target\release"
$exePath = Join-Path $releaseDir "$BinName.exe"
$pdbPath = Join-Path $releaseDir "$BinName.pdb"
$targetEnvVar = 'CARGO_TARGET_' + ($Target.ToUpperInvariant() -replace '-', '_') + '_RUSTFLAGS'

# Strictly isolate host artifacts (apps/larp/build.rs, cc, proc-macros) from PGO flags.
Remove-Item Env:\RUSTFLAGS -ErrorAction SilentlyContinue
Remove-Item Env:\CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
Remove-Item Env:\LLVM_PROFILE_FILE -ErrorAction SilentlyContinue

$env:CARGO_INCREMENTAL = '0'
$env:CARGO_PROFILE_RELEASE_LTO = 'fat'
$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '1'
$env:BURMALDA_BUILD_ID = $BuildId
if ($BinName -eq 'vodka') {
    $env:VODKA_BUILD_ID = $BuildId
}

Push-Location $resolvedSource
try {
    switch ($Phase) {
        'Generate' {
            Write-Host "Cleaning stale .profraw / merged.profdata in $PgoDir..." -ForegroundColor Yellow
            Get-ChildItem -Path $PgoDir -Filter '*.profraw' -ErrorAction SilentlyContinue | Remove-Item -Force
            Remove-Item -Path $mergedProfdata -Force -ErrorAction SilentlyContinue

            $pgoCfgFlag = if ($BinName -eq 'vodka') { 'vodka_pgo_flush' } else { 'burmalda_pgo_flush' }
            $pass1Flags = @(
                '-C', "target-cpu=$TargetCpu",
                '--cfg', $pgoCfgFlag,
                '-C', "profile-generate=$PgoDir",
                '-C', "llvm-args=-vp-counters-per-site=$VpCountersPerSite"
            )
            Set-Item -Path "Env:$targetEnvVar" -Value ($pass1Flags -join ' ')

            $pass1Log = Join-Path $PgoDir 'pass1-build.log'
            Invoke-Logged -Label "PASS 1 (Generate): $BuildId" -LogFile $pass1Log -Command {
                cargo build --release --target $Target -p larp --bin $BinName
            }

            if (-not (Test-Path $exePath) -or -not (Test-Path $pdbPath)) {
                throw "Missing Pass 1 artifacts in $releaseDir"
            }
            $exeItem = Get-Item $exePath
            $pdbItem = Get-Item $pdbPath
            $sha = (Get-FileHash $exePath -Algorithm SHA256).Hash
            Write-Host ("PASS 1 OK: {0}.exe={1} B (SHA256={2}), {0}.pdb={3} B" -f $BinName, $exeItem.Length, $sha, $pdbItem.Length) -ForegroundColor Green
        }
        'Merge' {
            $profraws = @(Get-ChildItem -Path $PgoDir -Filter '*.profraw' -ErrorAction SilentlyContinue | Where-Object { $_.Length -gt 65536 })
            if ($profraws.Count -eq 0) {
                throw "No valid .profraw files (> 64 KB) found in $PgoDir"
            }
            $totalMB = (($profraws | Measure-Object Length -Sum).Sum) / 1MB
            Write-Host ("Found {0} .profraw file(s) totaling {1:N2} MB" -f $profraws.Count, $totalMB) -ForegroundColor Cyan

            & $llvmProfdata merge -o $mergedProfdata @($profraws.FullName)
            if ($LASTEXITCODE -ne 0) {
                throw "llvm-profdata merge failed with exit code $LASTEXITCODE"
            }

            $topReport = Join-Path $PgoDir 'pgo-top25.txt'
            & $llvmProfdata show --detailed-summary --topn=25 $mergedProfdata | Out-File -FilePath $topReport -Encoding utf8
            if ($LASTEXITCODE -ne 0) {
                throw "llvm-profdata show failed with exit code $LASTEXITCODE"
            }
            Write-Host "`n=== PGO Hot Functions Summary ($topReport) ===" -ForegroundColor Green
            Get-Content $topReport -TotalCount 35 | Write-Host
        }
        'Use' {
            $activeProfdata = if (-not [string]::IsNullOrWhiteSpace($ProfdataPath)) { $ProfdataPath } else { $mergedProfdata }
            if (-not (Test-Path $activeProfdata)) {
                throw "Missing $activeProfdata for Pass 2. Run -Phase Merge first or pass -ProfdataPath."
            }
            $pass2Flags = @(
                '-C', "target-cpu=$TargetCpu",
                '-C', "profile-use=$activeProfdata",
                '-C', 'llvm-args=-pgo-warn-missing-function'
            )
            Set-Item -Path "Env:$targetEnvVar" -Value ($pass2Flags -join ' ')

            $pass2Log = Join-Path $PgoDir 'pass2-build.log'
            Invoke-Logged -Label "PASS 2 (Use): $BuildId (profdata=$activeProfdata)" -LogFile $pass2Log -Command {
                cargo build --release --target $Target -p larp --bin $BinName
            }

            Write-Host "`n=== Pass 2 Hot-Function Match Check ===" -ForegroundColor Cyan
            $hotPattern = 'stage_lists|larp_read_in_place|State\.\.bind|list_entry|dsp\.\.run|subframe|run_guarded|execute_indirect|heapfeed|HostList\.\.clear|hash mismatch'
            $badMatches = @(Select-String -Path $pass2Log -Pattern $hotPattern)
            if ($badMatches.Count -gt 0) {
                $badMatches | Select-Object -First 25 | ForEach-Object { Write-Warning $_.Line }
                throw "PGO Pass 2 aborted: detected $($badMatches.Count) missing/mismatch warning(s) on hot symbols or CFG hash mismatches (see $pass2Log). Re-run -Phase Generate and -Phase Merge on the current source."
            } else {
                Write-Host "OK: zero hot-symbol missing/hash-mismatch warnings." -ForegroundColor Green
            }

            if (-not (Test-Path $exePath) -or -not (Test-Path $pdbPath)) {
                throw "Missing Pass 2 artifacts in $releaseDir"
            }
            $exeItem = Get-Item $exePath
            $pdbItem = Get-Item $pdbPath
            $sha = (Get-FileHash $exePath -Algorithm SHA256).Hash
            Write-Host ("PASS 2 OK: {0}.exe={1} B (SHA256={2}), {0}.pdb={3} B" -f $BinName, $exeItem.Length, $sha, $pdbItem.Length) -ForegroundColor Green
        }
    }
} finally {
    Remove-Item "Env:$targetEnvVar" -ErrorAction SilentlyContinue
    Pop-Location
}
