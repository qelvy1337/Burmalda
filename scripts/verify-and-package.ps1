param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Parent = '',
    [switch]$ZeroCache,
    [switch]$SkipTests,
    [switch]$SkipBuild,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$srcDir = Join-Path $root "sources\$Version"
$bldDir = Join-Path $root "builds\$Version"

if (-not (Test-Path -LiteralPath $srcDir)) {
    throw "Source version not found: $srcDir"
}

$running = Get-Process -Name 'burmalda','larp','vodka' -ErrorAction SilentlyContinue
if ($running) {
    throw ("Running target process detected: " + (($running | ForEach-Object { "$($_.ProcessName):$($_.Id)" }) -join ', '))
}

if ($ZeroCache -and [string]::IsNullOrWhiteSpace($Parent)) {
    throw "-ZeroCache requires -Parent <parent-version>"
}
$parentSrcDir = if ($Parent) { Join-Path $root "sources\$Parent" } else { '' }
if ($ZeroCache -and -not (Test-Path -LiteralPath $parentSrcDir)) {
    throw "Parent source version not found: $parentSrcDir"
}

if ($DryRun) {
    Write-Host "[DRY-RUN] Version=$Version Parent=$Parent ZeroCache=$($ZeroCache.IsPresent)"
    Write-Host "[DRY-RUN] Source=$srcDir"
    Write-Host "[DRY-RUN] Build=$bldDir"
    Write-Host "[DRY-RUN] Steps: cargo test (5 crates) -> ShaderGuard -> cargo build --release -p larp -> package builds\$Version -> CLI smoke"
    exit 0
}

$env:RUSTUP_TOOLCHAIN = 'stable'

# 1. Unit tests across 5 active crates (larp-ultrawide excluded due to pre-existing /tmp test)
if (-not $SkipTests) {
    Write-Host "[1/5] Running cargo test (5 crates)..."
    Push-Location $srcDir
    try {
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        $testOut = & cargo test -p larp-gpu -p larp-hle -p larp -p larp-core -p larp-game 2>&1
        $testExit = $LASTEXITCODE
        $ErrorActionPreference = $prevEap
    } finally {
        Pop-Location
    }
    $summaryLines = $testOut | Where-Object { $_ -match '^test result:' }
    if ($summaryLines) { $summaryLines | ForEach-Object { Write-Host "  $_" } }
    if ($testExit -ne 0) {
        Write-Host "--- LAST 60 TEST LINES ---"
        $testOut | Select-Object -Last 60 | ForEach-Object { Write-Host $_ }
        throw "cargo test failed with exit code $testExit"
    }
}

# 2. 0% Shader Cache Guard
if ($ZeroCache) {
    Write-Host "[2/5] Checking 0% Shader Cache Guard vs $Parent..."
    $guardGlobs = @(
        'crates\larp-shader',
        'shaders',
        'crates\larp-formats\src\bcpack',
        'crates\larp-formats\src\bcpack.rs',
        'crates\larp-gpu\src\shader_cache.rs',
        'crates\larp-gpu\src\pipeline\samplers.rs'
    )
    $checked = 0
    $diffs = 0
    foreach ($rel in $guardGlobs) {
        $pNew = Join-Path $srcDir $rel
        $pOld = Join-Path $parentSrcDir $rel
        if ((Test-Path -LiteralPath $pNew) -and (Get-Item -LiteralPath $pNew).PSIsContainer) {
            Get-ChildItem -LiteralPath $pNew -Recurse -File | ForEach-Object {
                $sub = $_.FullName.Substring($srcDir.Length + 1)
                $oldFile = Join-Path $parentSrcDir $sub
                $checked++
                if (-not (Test-Path -LiteralPath $oldFile)) {
                    Write-Warning "ShaderGuard added file: $sub"
                    $diffs++
                } else {
                    $h1 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash
                    $h2 = (Get-FileHash -LiteralPath $oldFile -Algorithm SHA256).Hash
                    if ($h1 -ne $h2) {
                        Write-Warning "ShaderGuard modified file: $sub"
                        $diffs++
                    }
                }
            }
        } elseif (Test-Path -LiteralPath $pNew) {
            $checked++
            if (-not (Test-Path -LiteralPath $pOld)) {
                Write-Warning "ShaderGuard added file: $rel"
                $diffs++
            } else {
                $h1 = (Get-FileHash -LiteralPath $pNew -Algorithm SHA256).Hash
                $h2 = (Get-FileHash -LiteralPath $pOld -Algorithm SHA256).Hash
                if ($h1 -ne $h2) {
                    Write-Warning "ShaderGuard modified file: $rel"
                    $diffs++
                }
            }
        }
    }
    Write-Host "  SHADER_GUARD_CHECKED=$checked SHADER_GUARD_DIFFS=$diffs"
    if ($diffs -gt 0) {
        throw "Shader Cache Guard failed: $diffs file(s) modified!"
    }
}

# 3. Release build
if (-not $SkipBuild) {
    Write-Host "[3/5] Building release binary (cargo build --release -p larp)..."
    Push-Location $srcDir
    try {
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        $env:BURMALDA_BUILD_ID = $Version
        $buildOut = & cargo build --release -p larp 2>&1
        $buildExit = $LASTEXITCODE
        $ErrorActionPreference = $prevEap
    } finally {
        Pop-Location
    }
    if ($buildExit -ne 0) {
        $buildOut | Select-Object -Last 60 | ForEach-Object { Write-Host $_ }
        throw "cargo build failed with exit code $buildExit"
    }
}

# 4. Package into builds\<Version>
Write-Host "[4/5] Packaging builds\$Version..."
if (-not (Test-Path -LiteralPath $bldDir)) {
    if ([string]::IsNullOrWhiteSpace($Parent)) {
        throw "Build directory missing ($bldDir) and -Parent not specified to clone from."
    }
    $newBuildScript = Join-Path $PSScriptRoot 'new-build-version.ps1'
    & $newBuildScript -From $Parent -Name $Version -CacheMode Copy | Out-Null
}

$exeSrc = Join-Path $srcDir 'target\release\burmalda.exe'
$pdbSrc = Join-Path $srcDir 'target\release\burmalda.pdb'
if (-not (Test-Path -LiteralPath $exeSrc)) { throw "Built binary missing: $exeSrc" }
Copy-Item -LiteralPath $exeSrc -Destination (Join-Path $bldDir 'burmalda.exe') -Force
if (Test-Path -LiteralPath $pdbSrc) {
    Copy-Item -LiteralPath $pdbSrc -Destination (Join-Path $bldDir 'burmalda.pdb') -Force
}

# 5. CLI smoke tests
Write-Host "[5/5] Running CLI smoke checks..."
$exeDst = Join-Path $bldDir 'burmalda.exe'
$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
$verOut = & $exeDst --version 2>&1
$verExit = $LASTEXITCODE
if ($verExit -ne 0) { $ErrorActionPreference = $prevEap; throw "--version failed ($verExit)" }
& $exeDst --help 2>&1 | Out-Null
$helpExit = $LASTEXITCODE
if ($helpExit -ne 0) { $ErrorActionPreference = $prevEap; throw "--help failed ($helpExit)" }
& $exeDst config 2>&1 | Out-Null
$cfgExit = $LASTEXITCODE
$ErrorActionPreference = $prevEap
if ($cfgExit -ne 0) { throw "config failed ($cfgExit)" }

Write-Host "VERIFY_AND_PACKAGE_PASS: Version=$Version Exe=$($exeDst) VersionString=$($verOut -join ' ')"
