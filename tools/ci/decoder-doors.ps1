# Temporary (CI run 52438740064): Windows Server 2025's H.264 decoder is slow
# where our container has it refused word of changes to the system's features
# (CI run 52660707299: in 12 runs of 12, and fast in the 5 where it was not).
# Whether that refusal alone does it: a build with codec-faults decodes the
# clip as shipped, with a function of its own that says yes in the place of
# that one, with the capability that lets the question through, and with a
# function of its own that refuses as Windows does. Three times each, 40 s at
# most; each says its times and which DLL looked the function up and called it,
# how often. Never called proves nothing: a DLL may have looked it up as it was
# loaded, before ours stood there. Which have its name at all is listed once.
# It goes out with the fix. Nothing of it is in what ships.
# How it is read, written before it ran. Yes fast and refused slow, three of
# three each, with a call logged in both: that refusal is the cause. Yes slow
# with calls logged: not the cause alone. No call logged: it says nothing,
# whatever the times. Refused fast: loading the decoders before the doors close
# changes it, a find of its own. A crash is our function's fault, not slowness.
# A run that says INCOMPLETE had DLLs ours was not in.
$ErrorActionPreference = 'Continue'
"processors: $env:NUMBER_OF_PROCESSORS, build $([Environment]::OSVersion.Version)"
$to = Join-Path ([IO.Path]::GetTempPath()) "decoder-doors-$PID"
$null = New-Item -ItemType Directory $to
$all = [Diagnostics.Stopwatch]::StartNew()
$clip = (Resolve-Path 'crates/engine/tests/khronos/resources/red-green.mp4').Path
$ways = @('none', 'answer:yes', 'with:lpacAppExperience', 'answer:refused') * 3
$n = 0
foreach ($way in $ways) {
  $n++
  if ($all.Elapsed.TotalMinutes -gt 10) { "===== no time left for: $way"; continue }
  "===== $way"
  $p = Start-Process -FilePath target\debug\silver-browser.exe -ArgumentList '--check-processes', 'codec-doors', "--left-open=$way", $clip -RedirectStandardOutput "$to\out-$n.txt" -RedirectStandardError "$to\err-$n.txt" -NoNewWindow -PassThru
  $null = $p.Handle
  if ($p.WaitForExit(40000)) { "exit $($p.ExitCode)$(if ($p.ExitCode -lt 0) { ': A CRASH, not slowness' })" } else { 'not over after 40 s'; $p.Kill(); $p.WaitForExit() }
  Get-Content "$to\out-$n.txt" | Where-Object { $n -eq 1 -or $_ -notmatch '^(has the name|without it)' }
  $said = Get-Content "$to\err-$n.txt"
  $said | Select-String '^stand-in:' | ForEach-Object Line
  $said | Select-String -NotMatch 'asked for output', '^stand-in:' | Select-Object -First 16 | ForEach-Object Line
}
Remove-Item -Recurse -Force $to
