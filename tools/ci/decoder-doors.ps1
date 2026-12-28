# Temporary (CI run 52260219519): where the time of Windows Server 2025's
# H.264 decoder goes, which takes seconds to decode a small clip and to be
# let go of. The clip is decoded with one of the decoder process's doors left
# open at a time, by a build with codec-faults, 40 s each at most, and the
# stacks of a slow one are printed. It goes out with the fix.
# The runner sets 'stop': one harmless error would end it halfway.
$ErrorActionPreference = 'Continue'
"processors: $env:NUMBER_OF_PROCESSORS, build $([Environment]::OSVersion.Version)"
foreach ($name in 'mfplat', 'msmpeg2vdec', 'msmpeg2adec', 'rtworkq') {
  $dll = Get-Item "$env:SystemRoot\System32\$name.dll" -ErrorAction SilentlyContinue
  "$name $($dll.VersionInfo.FileVersionRaw)"
}
$to = Join-Path ([IO.Path]::GetTempPath()) "decoder-doors-$PID"
$null = New-Item -ItemType Directory $to
$all = [Diagnostics.Stopwatch]::StartNew()
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
$clip = (Resolve-Path 'crates/engine/tests/khronos/resources/red-green.mp4').Path
# Once more as it is at the end, as the machine may only be slow at first:
# time is kept for that rather than for 'container'.
foreach ($name in 'none', 'all', 'started', 'code', 'signature', 'image', 'extension', 'handles', 'graphics', 'integrity', 'workers', 'container', 'none-again') {
  $by = switch ($name) { 'container' { 8.3 } 'none-again' { 10 } default { 9 } }
  if ($all.Elapsed.TotalMinutes -gt $by) { "===== no time left for: $name"; continue }
  $open = $name -replace '-again'
  "===== left open: $name"
  $p = Start-Process -FilePath target\debug\silver-browser.exe -ArgumentList '--check-processes', 'codec-doors', "--left-open=$open", $clip -RedirectStandardOutput "$to\out-$name.txt" -RedirectStandardError "$to\err-$name.txt" -PassThru -NoNewWindow
  $null = $p.Handle
  $watch = [Diagnostics.Stopwatch]::StartNew(); $dumps = 0; $last = ''
  while (-not $p.HasExited -and $watch.Elapsed.TotalSeconds -lt 40) {
    Start-Sleep -Milliseconds 300
    foreach ($d in Get-CimInstance Win32_Process -Filter "Name='silver-browser.exe'" | Where-Object CommandLine -Match ' --codec ') {
      $now = $watch.Elapsed.TotalSeconds
      $last = 'the decoder at {0:n1} s: {1:n1} s of processor time of its own, {2:n1} s in the kernel' -f $now, ($d.UserModeTime / 1e7), ($d.KernelModeTime / 1e7)
      $most = if ($name -eq 'none') { 6 } else { 1 }
      if ($dumps -lt $most -and $now -gt 3 * ($dumps + 1) -and (Test-Path $cdb)) {
        $dumps++
        & $cdb -pv -p $d.ProcessId -c ".dump /mt /o $to\dump-$name-$([int]$now).dmp; qd" > $null 2>&1
      }
    }
  }
  if ($p.HasExited) { "exit $($p.ExitCode) after $([int]$watch.Elapsed.TotalSeconds) s" } else { 'not over after 40 s'; $p.Kill(); $p.WaitForExit() }
  $last
  Get-Content "$to\out-$name.txt"
  Get-Content "$to\err-$name.txt" | Select-String -NotMatch 'asked for output' | Select-Object -First 20 | ForEach-Object Line
  "calls for output over 50 ms: $((Select-String -Path "$to\err-$name.txt" -Pattern 'asked for output').Count)"
}
$env:_NT_SYMBOL_PATH = "srv*$to\symbols*https://msdl.microsoft.com/download/symbols"
Get-ChildItem "$to\dump-*.dmp" | Sort-Object LastWriteTime | ForEach-Object {
  "===== $($_.Name)"
  & $cdb -z $_.FullName -c '!runaway 3; ~*kn 40; q' 2>&1 | Select-String -Pattern 'Id: |^[0-9a-f]{2} |days|Mode Time' | Select-Object -First 120 | ForEach-Object Line
}
Remove-Item -Recurse -Force $to
