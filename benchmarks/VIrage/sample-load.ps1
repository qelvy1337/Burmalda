[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new()
$ErrorActionPreference = 'Stop'
$previous = @{}
while ($true) {
    $current = @{}
    # Compute deltas by PID and creation time. Formatted counter instances can
    # retain a different process's baseline when equal names get renumbered.
    $cpu = @(foreach ($process in Get-CimInstance -ClassName Win32_PerfRawData_PerfProc_Process) {
        if ($process.IDProcess -eq 0) { continue }
        $key = "$($process.IDProcess):$($process.ElapsedTime)"
        $current[$key] = $process
        if (!$previous.ContainsKey($key)) { continue }
        $last = $previous[$key]
        $elapsed = [double]$process.Timestamp_Sys100NS - [double]$last.Timestamp_Sys100NS
        $used = [double]$process.PercentProcessorTime - [double]$last.PercentProcessorTime
        if ($elapsed -gt 0 -and $used -gt 0) {
            @{
                IDProcess = $process.IDProcess
                Name = $process.Name
                PercentProcessorTime = 100.0 * $used / $elapsed
            }
        }
    })
    $gpu = @(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine |
        Where-Object UtilizationPercentage -gt 0 |
        Select-Object Name, UtilizationPercentage)
    if ($previous.Count) {
        @{ cpu = $cpu; gpu = $gpu } | ConvertTo-Json -Compress -Depth 3
    }
    $previous = $current
    Start-Sleep -Milliseconds 1000
}
