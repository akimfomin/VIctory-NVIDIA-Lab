param([int]$Target,[string]$OutputFile,[int]$Seconds=60,[string]$ThreadsFile)
function Get-ThreadTimes([Diagnostics.Process]$Process) {
    $times=@{}
    foreach ($thread in $Process.Threads) {
        try { $times[$thread.Id]=$thread.TotalProcessorTime.TotalSeconds } catch { continue }
    }
    return $times
}

$watch=[Diagnostics.Stopwatch]::StartNew()
$prev=Get-Process -Id $Target -ErrorAction Stop
$previousThreads=if ($ThreadsFile) { Get-ThreadTimes $prev } else { @{} }
$cpu=$prev.TotalProcessorTime.TotalSeconds
$t=$watch.Elapsed.TotalSeconds
while ($watch.Elapsed.TotalSeconds -lt $Seconds) {
    Start-Sleep -Milliseconds 1500
    $p=Get-Process -Id $Target -ErrorAction SilentlyContinue
    if (!$p) { break }
    $now=$watch.Elapsed.TotalSeconds
    $total=$p.TotalProcessorTime.TotalSeconds
    if ($ThreadsFile) {
        $currentThreads=Get-ThreadTimes $p
        $utc=[DateTime]::UtcNow.ToString('o')
        $busy=foreach ($tid in $currentThreads.Keys) {
            $threadCpuSeconds=$currentThreads[$tid]
            if ($previousThreads.ContainsKey($tid) -and $threadCpuSeconds -gt $previousThreads[$tid]) {
                [pscustomobject]@{
                    utc=$utc
                    tid=$tid
                    cpu_percent_one_core=[math]::Round(100*($threadCpuSeconds-$previousThreads[$tid])/($now-$t),2)
                }
            }
        }
        if ($busy) {
            $busy | Sort-Object cpu_percent_one_core -Descending | Select-Object -First 8 |
                Export-Csv -NoTypeInformation -Append -LiteralPath $ThreadsFile
        }
        $previousThreads=$currentThreads
    }
    $gpu=@((& "$env:SystemRoot/System32/nvidia-smi.exe" --query-gpu=utilization.gpu,memory.used,temperature.gpu,power.draw --format=csv,noheader,nounits) -split ',\s*')
    $memory=Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -ErrorAction SilentlyContinue
    [pscustomobject]@{
        utc=[DateTime]::UtcNow.ToString('o')
        pid=$Target
        cpu_percent_machine=[math]::Round(100*($total-$cpu)/($now-$t)/[Environment]::ProcessorCount,2)
        process_working_mib=[int]($p.WorkingSet64/1MB)
        process_private_mib=[int]($p.PrivateMemorySize64/1MB)
        ram_available_mib=$memory.AvailableMBytes
        host_commit_mib=$(if ($memory) {[int]($memory.CommittedBytes/1MB)})
        host_commit_limit_mib=$(if ($memory) {[int]($memory.CommitLimit/1MB)})
        host_page_reads_per_sec=$memory.PageReadsPersec
        gpu_card_percent=$gpu[0]
        vram_card_mib=$gpu[1]
        gpu_c=$gpu[2]
        gpu_w=$gpu[3]
    } | Export-Csv -NoTypeInformation -Append -LiteralPath $OutputFile
    $cpu=$total
    $t=$now
}
