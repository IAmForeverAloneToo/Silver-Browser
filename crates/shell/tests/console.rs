//! What the browser prints, and its exit code, though it is a program of
//! windows, for which Windows opens no console (2026-12-25): they reach
//! a pipe, a file, and the console it was started from. Each starter
//! here waits for the process by its handle: a prompt does not.

#![forbid(unsafe_code)]
#![cfg(windows)]

use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// `CREATE_NO_WINDOW`: the console a helper has is shown to nobody.
const NO_WINDOW: u32 = 0x0800_0000;

/// An option there is none of: said, and the exit code is 2.
const WRONG: &str = "--no-such-option";

/// A file of this test's own in the temporary folder.
fn temporary(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("silver-console-{}-{name}", std::process::id()))
}

#[test]
fn it_is_a_program_of_windows() {
    let program = std::fs::read(BROWSER).expect("the browser read");
    let word = |at: usize| u16::from_le_bytes([program[at], program[at + 1]]);
    let header = usize::from(word(0x3c)) | usize::from(word(0x3e)) << 16;
    // The optional header's subsystem: 2 is the windowed one, 3 a console's.
    assert_eq!(word(header + 24 + 68), 2);
}

#[test]
fn a_pipe_and_a_file_are_told_what_is_wrong_and_the_exit_code() {
    let out = Command::new(BROWSER).arg(WRONG).output().expect("it ran");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("usage: silver-browser"), "{said}");
    assert_eq!(out.status.code(), Some(2));

    let path = temporary("file.txt");
    let status = Command::new(BROWSER)
        .arg(WRONG)
        .stdout(Stdio::null())
        .stderr(File::create(&path).expect("a file"))
        .status()
        .expect("it ran");
    let said = std::fs::read_to_string(&path).expect("read");
    let _ = std::fs::remove_file(&path);
    assert!(said.contains("usage: silver-browser"), "{said}");
    assert_eq!(status.code(), Some(2));
}

/// Runs `script` in a console of its own, seen by nobody: what it writes
/// to `path`.
fn powershell(script: &str, path: &Path) -> String {
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", script])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .status()
        .expect("PowerShell ran");
    let written = std::fs::read_to_string(path);
    let _ = std::fs::remove_file(path);
    written.unwrap_or_else(|e| panic!("nothing written ({status}): {e}"))
}

/// What a prompt hands the browser for its outputs.
enum Outputs<'a> {
    /// None, as it does a program of windows.
    None,
    /// None, but a file for the errors.
    ErrorsIn(&'a Path),
    /// The console's own, as `cargo run` does.
    Consoles,
}

/// PowerShell in a console of its own starts the browser with an option
/// there is none of: the exit code, and what the console shows then.
fn at_a_prompt(outputs: Outputs) -> String {
    let path = temporary(match outputs {
        Outputs::None => "none.txt",
        Outputs::ErrorsIn(_) => "file-too.txt",
        Outputs::Consoles => "consoles.txt",
    });
    // PowerShell's own outputs are what it hands on.
    let hand = match outputs {
        Outputs::None => {
            "$null = $api::SetStdHandle(-11, 0); $null = $api::SetStdHandle(-12, 0)".to_owned()
        }
        Outputs::ErrorsIn(file) => format!(
            "$file = [IO.File]::Open('{}', 'Create', 'Write', 'ReadWrite, Inheritable'); \
             $null = $api::SetStdHandle(-11, 0); \
             $null = $api::SetStdHandle(-12, $file.SafeFileHandle.DangerousGetHandle())",
            file.display()
        ),
        Outputs::Consoles => "$screen = $api::CreateFile('CONOUT$', 0xC0000000L, 3, 0, 3, 0, 0); \
             $null = $api::SetHandleInformation($screen, 1, 1); \
             $null = $api::SetStdHandle(-11, $screen); $null = $api::SetStdHandle(-12, $screen)"
            .to_owned(),
    };
    let script = format!(
        "$api = Add-Type -PassThru -Name Api -MemberDefinition \
           '[DllImport(\"kernel32.dll\")] public static extern bool SetStdHandle(int which, IntPtr to); \
            [DllImport(\"kernel32.dll\")] public static extern bool SetHandleInformation(IntPtr it, uint mask, uint to); \
            [DllImport(\"kernel32.dll\", CharSet = CharSet.Unicode)] public static extern IntPtr CreateFile( \
              string name, uint access, uint share, IntPtr security, uint how, uint flags, IntPtr like);'; \
         {hand}; \
         $start = New-Object Diagnostics.ProcessStartInfo '{BROWSER}', '{WRONG}'; \
         $start.UseShellExecute = $false; \
         $made = [Diagnostics.Process]::Start($start); \
         if (-not $made.WaitForExit(30000)) {{ $made.Kill(); $made.WaitForExit() }}; \
         $screen = $Host.UI.RawUI; $width = $screen.BufferSize.Width; \
         $all = New-Object Management.Automation.Host.Rectangle 0, 0, ($width - 1), 60; \
         $cells = $screen.GetBufferContents($all); \
         $shown = -join ($cells | ForEach-Object {{ $_.Character }}); \
         [IO.File]::WriteAllText('{}', \"$($made.ExitCode) $shown\")",
        path.display()
    );
    powershell(&script, &path)
}

#[test]
fn the_console_it_was_started_from_shows_what_is_wrong() {
    for outputs in [Outputs::None, Outputs::Consoles] {
        let shown = at_a_prompt(outputs);
        assert!(shown.contains("usage: silver-browser"), "{shown}");
        assert!(shown.starts_with("2 "), "{shown}");
    }
}

/// The processes shut in the sandbox: one attached to the user's console
/// could type into it. The console is asked which it has, the process alive
/// for want of its hello; the decoders' ends at once, saying why where it
/// can.
#[test]
fn a_process_shut_in_the_sandbox_joins_no_console() {
    for role in ["--renderer", "--gpu", "--codec"] {
        let path = temporary(&format!("shut{role}.txt"));
        let script = format!(
            "$api = Add-Type -PassThru -Name Api -MemberDefinition \
               '[DllImport(\"kernel32.dll\")] public static extern bool SetStdHandle(int which, IntPtr to); \
                [DllImport(\"kernel32.dll\")] public static extern uint GetConsoleProcessList(uint[] to, uint most);'; \
             $null = $api::SetStdHandle(-11, 0); $null = $api::SetStdHandle(-12, 0); \
             $start = New-Object Diagnostics.ProcessStartInfo '{BROWSER}', '{role}'; \
             $start.UseShellExecute = $false; $start.RedirectStandardInput = $true; \
             $made = [Diagnostics.Process]::Start($start); $null = $made.WaitForExit(3000); \
             $list = New-Object 'uint32[]' 64; $count = $api::GetConsoleProcessList($list, 64); \
             $own = $list -contains $PID; $joined = $list -contains $made.Id; \
             if (-not $made.HasExited) {{ $made.Kill(); $made.WaitForExit() }}; \
             $screen = $Host.UI.RawUI; \
             $all = New-Object Management.Automation.Host.Rectangle 0, 0, ($screen.BufferSize.Width - 1), 60; \
             $shown = -join ($screen.GetBufferContents($all) | ForEach-Object {{ $_.Character }}); \
             [IO.File]::WriteAllText('{}', \"$own $joined $($shown.Trim())\")",
            path.display()
        );
        let said = powershell(&script, &path);
        assert_eq!(said.trim(), "True False", "{role}");
    }
}

/// Nor can one taken over attach to it by itself: tried by the browser's
/// number and by those of the others on its console, in each role; and by a
/// process shut in nothing, which can.
#[test]
fn a_process_shut_in_the_sandbox_cannot_type_into_the_console() {
    let path = temporary("typed.txt");
    let script = format!(
        "$start = New-Object Diagnostics.ProcessStartInfo '{BROWSER}', '--check-processes consoles'; \
         $start.UseShellExecute = $false; $start.RedirectStandardOutput = $true; \
         $start.RedirectStandardError = $true; \
         $made = [Diagnostics.Process]::Start($start); $said = $made.StandardOutput.ReadToEnd(); \
         $wrong = $made.StandardError.ReadToEnd(); $made.WaitForExit(); \
         [IO.File]::WriteAllText('{}', \"$($made.ExitCode)`n$said$wrong\")",
        path.display()
    );
    let said = powershell(&script, &path);
    assert!(said.starts_with("0\n"), "{said}");
    for role in ["renderer", "gpu", "codec"] {
        let lines: Vec<_> = said.lines().filter(|l| l.starts_with(role)).collect();
        // The browser's number and PowerShell's, at least.
        assert!(lines.len() >= 4, "{role}: {said}");
        assert!(!lines.iter().any(|l| l.contains("allowed")), "{said}");
    }
}

#[test]
fn an_output_sent_to_a_file_stays_there_though_the_other_is_the_consoles() {
    let errors = temporary("errors.txt");
    let shown = at_a_prompt(Outputs::ErrorsIn(&errors));
    let said = std::fs::read_to_string(&errors);
    let _ = std::fs::remove_file(&errors);
    let said = said.expect("the errors' file");
    assert!(said.contains("usage: silver-browser"), "{said}");
    assert!(shown.starts_with("2 "), "{shown}");
    assert!(!shown.contains("usage"), "{shown}");
}
