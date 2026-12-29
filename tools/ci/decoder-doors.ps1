# Temporary (CI run 52438740064): Windows Server 2025's H.264 decoder seems
# to ask the system for ever which of its features are on, as if nobody in
# our container were answered. The clip is decoded in each of the ways that
# might let the answer through, by a build with codec-faults, 40 s each at
# most; each says its times, and then, by starts of their own, what the
# process is still refused and what Windows answered. It goes out with the
# fix.
$ErrorActionPreference = 'Continue'
"processors: $env:NUMBER_OF_PROCESSORS, build $([Environment]::OSVersion.Version)"
$to = Join-Path ([IO.Path]::GetTempPath()) "decoder-doors-$PID"
$null = New-Item -ItemType Directory $to
$all = [Diagnostics.Stopwatch]::StartNew()
$clip = (Resolve-Path 'crates/engine/tests/khronos/resources/red-green.mp4').Path
$one = 'registryRead', 'lpacInstrumentation', 'lpacCom', 'lpacMedia', 'lpacAppExperience', 'lpacServicesManagement', 'lpacSessionManagement', 'lpacPnPNotifications', 'lpacIdentityServices', 'lpacCryptoServices', 'lpacEnterprisePolicyChangeNotifications'
$ways = @('none', 'container', 'packages', 'with:lpacAppExperience', "with:$($one -join ',')") + 'none' + 'with:lpacAppExperience' + ($one | Where-Object { $_ -ne 'lpacAppExperience' } | ForEach-Object { "with:$_" })
$n = 0
foreach ($way in $ways) {
  $n++
  if ($all.Elapsed.TotalMinutes -gt 10) { "===== no time left for: $way"; continue }
  "===== $way"
  $p = Start-Process -FilePath target\debug\silver-browser.exe -ArgumentList '--check-processes', 'codec-doors', "--left-open=$way", $clip -RedirectStandardOutput "$to\out-$n.txt" -RedirectStandardError "$to\err-$n.txt" -NoNewWindow -PassThru
  $null = $p.Handle
  if ($p.WaitForExit(40000)) { "exit $($p.ExitCode)" } else { 'not over after 40 s'; $p.Kill(); $p.WaitForExit() }
  Get-Content "$to\out-$n.txt"
  Get-Content "$to\err-$n.txt" | Select-String -NotMatch 'asked for output' | Select-Object -First 24 | ForEach-Object Line
}
Remove-Item -Recurse -Force $to
