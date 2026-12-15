<#
.SYNOPSIS
    Single-pass AFK benchmark + ETW CPU profiler (`wpr.exe`) for Burmalda.

.DESCRIPTION
    Launches the automated multi-zone flyover benchmark on `burmalda.exe`,
    monitors `scenario.jsonl` under `-RunsRoot`, starts `wpr.exe -start CPU -filemode`
    exclusively on Pass 6 `checkpoint:three_quarters`, stops capture cleanly on
    `finish:session` into `benchmarks\<name>.etl`, and prints the Top-25 symbol
    summary via `scripts\analyze-etw.ps1`.
#>
[CmdletBinding()]
param(
    [string]$BuildDir = '',
    [string]$RunsRoot = 'C:\Temp\virage-runs',
    [string]$OutDir = '',
    [string]$Name = '',
    [string]$Track = 'virage-reference',
    [switch]$DryRun,
    [switch]$SimulateScenario
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Split-Path -Parent $PSScriptRoot)).Path.TrimEnd('\')
if ([string]::IsNullOrWhiteSpace($BuildDir)) {
    $BuildDir = Join-Path $repoRoot 'builds\burmalda-m30g-hle-mips-vram'
} elseif (-not [System.IO.Path]::IsPathRooted($BuildDir)) {
    $BuildDir = Join-Path $repoRoot $BuildDir
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $repoRoot 'benchmarks'
} elseif (-not [System.IO.Path]::IsPathRooted($OutDir)) {
    $OutDir = Join-Path $repoRoot $OutDir
}
if ([string]::IsNullOrWhiteSpace($Name)) {
    $stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
    $Name = "etw_virage_m30g_$stamp"
}
$safeName = ($Name -replace '[\\/:*?"<>|\s]+', '_')
$etlPath = Join-Path $OutDir "$safeName.etl"

function Invoke-ScenarioEtwWatcher {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string]$ScenarioFile,
        [Parameter(Mandatory = $true)]
        [scriptblock]$OnStart,
        [Parameter(Mandatory = $true)]
        [scriptblock]$OnStop,
        [scriptblock]$ShouldAbort = { $false },
        [int]$PollMs = 150,
        [int]$TimeoutSeconds = 900
    )

    $currentPass = ''
    $started = $false
    $stopped = $false
    $ignoredEarly = 0
    $offset = [int64]0
    $remainder = ''
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)

    while ((Get-Date) -lt $deadline) {
        if (Test-Path -LiteralPath $ScenarioFile -PathType Leaf) {
            $fs = [System.IO.File]::Open(
                $ScenarioFile,
                [System.IO.FileMode]::Open,
                [System.IO.FileAccess]::Read,
                [System.IO.FileShare]::ReadWrite
            )
            try {
                if ($fs.Length -gt $offset) {
                    $null = $fs.Seek($offset, [System.IO.SeekOrigin]::Begin)
                    $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8, $true, 4096, $true)
                    try {
                        $chunk = $sr.ReadToEnd()
                        $offset = $fs.Position
                    } finally {
                        $sr.Dispose()
                    }
                    $combined = $remainder + $chunk
                    $lines = $combined -split "`r?`n"
                    if ($combined.EndsWith("`n")) {
                        $remainder = ''
                        $completeCount = $lines.Length - 1
                    } else {
                        $remainder = $lines[$lines.Length - 1]
                        $completeCount = $lines.Length - 1
                    }
                    for ($i = 0; $i -lt $completeCount; $i++) {
                        $raw = $lines[$i].Trim()
                        if ([string]::IsNullOrWhiteSpace($raw)) { continue }
                        $ev = $raw | ConvertFrom-Json
                        if ($ev.event -eq 'pass') {
                            $currentPass = [string]$ev.name
                        } elseif ($ev.event -eq 'checkpoint' -and $ev.name -eq 'three_quarters') {
                            if ($currentPass -eq '6' -and -not $started) {
                                $started = $true
                                & $OnStart
                            } else {
                                $ignoredEarly++
                            }
                        } elseif ($ev.event -eq 'finish' -and $ev.name -eq 'session') {
                            if ($started -and -not $stopped) {
                                $stopped = $true
                                & $OnStop
                            }
                            return [pscustomobject]@{
                                Started = $started
                                Stopped = $stopped
                                IgnoredEarly = $ignoredEarly
                                LastPass = $currentPass
                            }
                        }
                    }
                }
            } finally {
                $fs.Dispose()
            }
        }

        if (& $ShouldAbort) {
            if ($started -and -not $stopped) {
                $stopped = $true
                & $OnStop
            }
            return [pscustomobject]@{
                Started = $started
                Stopped = $stopped
                IgnoredEarly = $ignoredEarly
                LastPass = $currentPass
            }
        }
        Start-Sleep -Milliseconds $PollMs
    }

    if ($started -and -not $stopped) {
        $stopped = $true
        & $OnStop
    }
    throw "Timed out waiting for finish:session in $ScenarioFile (last pass='$currentPass', started=$started)"
}

if ($SimulateScenario) {
    $simFile = Join-Path $env:TEMP ("burmalda_sim_{0}.jsonl" -f [guid]::NewGuid().ToString('N'))
    try {
        $simLines = @(
            '{"event":"anchor","name":"player","qpc_ticks":100,"qpc_hz":10000000}'
            '{"event":"pass","name":"1"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"finish","name":"flyover"}'
            '{"event":"pass","name":"2"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"pass","name":"3"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"pass","name":"4"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"pass","name":"5"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"pass","name":"6"}'
            '{"event":"checkpoint","name":"quarter"}'
            '{"event":"checkpoint","name":"half"}'
            '{"event":"checkpoint","name":"three_quarters"}'
            '{"event":"finish","name":"flyover"}'
            '{"event":"finish","name":"session"}'
        )
        [System.IO.File]::WriteAllLines($simFile, $simLines, (New-Object System.Text.UTF8Encoding($false)))

        $script:mockStarts = New-Object System.Collections.Generic.List[string]
        $script:mockStops = New-Object System.Collections.Generic.List[string]
        $res = Invoke-ScenarioEtwWatcher -ScenarioFile $simFile `
            -OnStart { $script:mockStarts.Add('pass6:three_quarters') } `
            -OnStop { $script:mockStops.Add('finish:session') } `
            -PollMs 10 -TimeoutSeconds 10

        if (-not $res.Started -or -not $res.Stopped) {
            throw "Simulation failed: Started=$($res.Started) Stopped=$($res.Stopped)"
        }
        if ($script:mockStarts.Count -ne 1 -or $script:mockStops.Count -ne 1 -or $res.IgnoredEarly -ne 5) {
            throw "Simulation count mismatch: starts=$($script:mockStarts.Count) stops=$($script:mockStops.Count) ignoredEarly=$($res.IgnoredEarly)"
        }
        Write-Host "[SIMULATE OK] IgnoredPasses1to5=$($res.IgnoredEarly) Pass6Starts=$($script:mockStarts.Count) SessionStops=$($script:mockStops.Count)"
        exit 0
    } finally {
        Remove-Item -LiteralPath $simFile -Force -ErrorAction SilentlyContinue
    }
}

$exePath = Join-Path $BuildDir 'burmalda.exe'
$pdbPath = Join-Path $BuildDir 'burmalda.pdb'
$analyzeScript = Join-Path $PSScriptRoot 'analyze-etw.ps1'
$virageRoot = Join-Path $repoRoot 'benchmarks\VIrage'
$viragePy = Join-Path $virageRoot '.venv\Scripts\python.exe'
$wpr = Get-Command 'wpr.exe' -ErrorAction SilentlyContinue

$missing = @()
if (-not (Test-Path -LiteralPath $BuildDir -PathType Container)) { $missing += "BuildDir: $BuildDir" }
if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) { $missing += "Executable: $exePath" }
if (-not (Test-Path -LiteralPath $pdbPath -PathType Leaf)) { $missing += "Symbols: $pdbPath" }
if (-not (Test-Path -LiteralPath $analyzeScript -PathType Leaf)) { $missing += "Analyzer: $analyzeScript" }
if (-not (Test-Path -LiteralPath $virageRoot -PathType Container)) { $missing += "RunnerDir: $virageRoot" }
if (-not (Test-Path -LiteralPath $viragePy -PathType Leaf)) { $missing += "PythonVenv: $viragePy" }
if (-not $wpr) { $missing += 'wpr.exe in PATH' }

if ($missing.Count -gt 0) {
    throw ("Missing prerequisites:`n - " + ($missing -join "`n - "))
}

$gameDir = $env:LARP_GAME_DIR
if ([string]::IsNullOrWhiteSpace($gameDir)) {
    $gameDirFile = Join-Path $repoRoot 'game-dir.txt'
    if (Test-Path -LiteralPath $gameDirFile -PathType Leaf) {
        $gameDir = (Get-Content -LiteralPath $gameDirFile -Raw).Trim()
    }
}
if ([string]::IsNullOrWhiteSpace($gameDir) -and (Test-Path -LiteralPath $BuildDir -PathType Container)) {
    $batHint = Get-ChildItem -LiteralPath $BuildDir -Filter 'play-*.bat' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($batHint) {
        $m = Select-String -LiteralPath $batHint.FullName -Pattern 'LARP_GAME_DIR=([^"]+)' | Select-Object -First 1
        if ($m) { $gameDir = $m.Matches[0].Groups[1].Value.Trim() }
    }
}
$gameExe = if (-not [string]::IsNullOrWhiteSpace($gameDir)) { Join-Path $gameDir 'game_scarlett_master.exe' } else { '' }
$titleSettings = Join-Path $BuildDir 'data\7952987A'
$savesDir = Join-Path $titleSettings 'saves'

if ($DryRun) {
    Write-Host '[DRY-RUN OK]'
    Write-Host "  BuildDir:   $BuildDir"
    Write-Host "  Executable: $exePath"
    Write-Host "  Symbols:    $pdbPath"
    Write-Host "  GameExe:    $gameExe"
    Write-Host "  SaveDir:    $savesDir"
    Write-Host "  TitleSettings: $titleSettings"
    Write-Host "  Track:      $Track"
    Write-Host "  RunsRoot:   $RunsRoot"
    Write-Host "  EtlOut:     $etlPath"
    Write-Host "  WPR:        $($wpr.Source) (trigger=Pass6/three_quarters -> stop=finish:session)"
    Write-Host "  Analyzer:   $analyzeScript -EtlPath `"$etlPath`" -Proc burmalda -PdbDir `"$BuildDir`""
    exit 0
}

if ([string]::IsNullOrWhiteSpace($gameExe) -or -not (Test-Path -LiteralPath $gameExe -PathType Leaf)) {
    throw "Title binary not found: '$gameExe' (configure game-dir.txt or LARP_GAME_DIR)."
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
New-Item -ItemType Directory -Force -Path $RunsRoot | Out-Null

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host '[virage-etw] Administrator privileges required for wpr.exe (requesting UAC)...' -ForegroundColor Yellow
    $argList = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', ('"{0}"' -f $PSCommandPath),
        '-BuildDir', ('"{0}"' -f $BuildDir),
        '-RunsRoot', ('"{0}"' -f $RunsRoot),
        '-OutDir', ('"{0}"' -f $OutDir),
        '-Name', ('"{0}"' -f $safeName),
        '-Track', ('"{0}"' -f $Track)
    )
    $proc = Start-Process -FilePath 'powershell.exe' -Verb RunAs -ArgumentList $argList -Wait -PassThru
    exit $proc.ExitCode
}

$cacheDir = Join-Path $BuildDir 'cache'
$launchTime = Get-Date
$null = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c', 'wpr.exe -cancel >nul 2>&1' -WindowStyle Hidden -Wait -PassThru

$virageArgs = @(
    '-m', 'virage',
    '--executable', ('"{0}"' -f $exePath),
    '--game', ('"{0}"' -f $gameExe),
    '--runs', ('"{0}"' -f $RunsRoot),
    '--track', $Track,
    '--cache', ('"{0}"' -f $cacheDir)
)
if (Test-Path -LiteralPath $savesDir -PathType Container) {
    $virageArgs += @('--save', ('"{0}"' -f $savesDir))
    if (Test-Path -LiteralPath $titleSettings -PathType Container) {
        $virageArgs += @('--title-settings', ('"{0}"' -f $titleSettings))
    }
}

Write-Host "[virage-etw] Starting automated benchmark (Track=$Track)..." -ForegroundColor Cyan
$benchProc = Start-Process -FilePath $viragePy -ArgumentList $virageArgs -WorkingDirectory $virageRoot -NoNewWindow -PassThru

$waitDeadline = $launchTime.AddSeconds(180)
$scenarioPath = $null
while (-not $scenarioPath -and (Get-Date) -lt $waitDeadline) {
    if ($benchProc.HasExited) {
        throw "Benchmark runner exited early with code $($benchProc.ExitCode) before scenario.jsonl appeared."
    }
    $candidate = Get-ChildItem -LiteralPath $RunsRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.CreationTime -ge $launchTime.AddSeconds(-2) } |
        Sort-Object CreationTime -Descending |
        Select-Object -First 1
    if ($candidate) {
        $probe = Join-Path $candidate.FullName 'scenario.jsonl'
        if (Test-Path -LiteralPath $probe -PathType Leaf) {
            $scenarioPath = $probe
            break
        }
    }
    Start-Sleep -Milliseconds 300
}
if (-not $scenarioPath) {
    throw "Timed out waiting for new scenario.jsonl under $RunsRoot."
}
Write-Host "[virage-etw] Watching scenario: $scenarioPath"

$watcherResult = Invoke-ScenarioEtwWatcher -ScenarioFile $scenarioPath `
    -OnStart {
        Write-Host '[virage-etw] Pass 6 three_quarters reached -> starting WPR CPU trace...' -ForegroundColor Yellow
        $rc = (Start-Process -FilePath $wpr.Source -ArgumentList @('-start', 'CPU', '-filemode') -WindowStyle Hidden -Wait -PassThru).ExitCode
        if ($rc -ne 0) { throw "wpr -start CPU failed (exit=$rc)" }
    } `
    -OnStop {
        Write-Host "[virage-etw] Session finished -> stopping WPR into $etlPath..." -ForegroundColor Yellow
        $rc = (Start-Process -FilePath $wpr.Source -ArgumentList @('-stop', ('"{0}"' -f $etlPath)) -WindowStyle Hidden -Wait -PassThru).ExitCode
        if ($rc -ne 0) { throw "wpr -stop failed (exit=$rc)" }
    } `
    -ShouldAbort { $benchProc.HasExited }

if (-not $benchProc.HasExited) {
    $benchProc.WaitForExit()
}

if (-not $watcherResult.Stopped -or -not (Test-Path -LiteralPath $etlPath -PathType Leaf)) {
    $null = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c', 'wpr.exe -cancel >nul 2>&1' -WindowStyle Hidden -Wait -PassThru
    throw "WPR trace did not complete cleanly (Started=$($watcherResult.Started), Stopped=$($watcherResult.Stopped), BenchExit=$($benchProc.ExitCode))."
}

$fi = Get-Item -LiteralPath $etlPath
Write-Host "[OK] Captured: $etlPath ($([Math]::Round($fi.Length / 1MB, 1)) MB)" -ForegroundColor Green
& $analyzeScript -EtlPath $etlPath -Proc 'burmalda' -PdbDir $BuildDir
exit $LASTEXITCODE
