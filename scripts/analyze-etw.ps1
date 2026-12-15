param(
    [string]$EtlPath = "",
    [string]$Proc = "burmalda",
    [string]$PdbDir = "",
    [int]$Top = 25,
    [switch]$SymSrv
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repoRoot "tools\etw\bin\EtwSummary.exe"
if (-not (Test-Path $exe)) {
    throw "EtwSummary.exe not found at $exe"
}

if ([string]::IsNullOrWhiteSpace($EtlPath)) {
    $latest = Get-ChildItem (Join-Path $repoRoot "benchmarks\*.etl") -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $latest) {
        throw "No .etl files found in benchmarks\"
    }
    $EtlPath = $latest.FullName
}

$argsList = @($EtlPath, "--proc", $Proc, "--top", $Top.ToString())

if ([string]::IsNullOrWhiteSpace($PdbDir)) {
    $pdbPatterns = @(
        (Join-Path $repoRoot "builds\*\${Proc}.pdb"),
        (Join-Path $repoRoot "sources\*\target\release\${Proc}.pdb")
    )
    $latestTarget = Get-ChildItem $pdbPatterns -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if ($latestTarget) {
        $PdbDir = $latestTarget.DirectoryName
    }
}
if (-not [string]::IsNullOrWhiteSpace($PdbDir) -and (Test-Path $PdbDir)) {
    $argsList += @("--pdb-dir", $PdbDir)
}
if ($SymSrv) {
    $argsList += "--symsrv"
}

& $exe @argsList
