//! The processes of a browser a test started, and their end.
//!
//! Windows says of a process the number of the one that started it, and
//! gives that number to another once the first has ended: by the number
//! alone the first one's children are the second's too (CI's 51768366798,
//! 2026-12-25: 136 processes counted for 7). A child is no older than its
//! parent. And nothing is ended by a number: it may be one of the
//! programs of whoever uses the machine (so no `taskkill /T`).

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// `CREATE_NO_WINDOW`: a helper opens no console of its own over what
/// the machine's user is at.
const NO_WINDOW: u32 = 0x0800_0000;

/// A process as Windows lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Process {
    pub id: u32,
    pub parent: u32,
    /// When it was made, in hundreds of nanoseconds since 1601. With its
    /// number, this is which process it is.
    pub made: u64,
    /// The CPU time it has used, in milliseconds.
    pub cpu: f64,
    pub name: String,
    pub command: String,
}

/// Those of `all` that are process `root` or under it.
pub fn under(all: &[Process], root: u32) -> Vec<Process> {
    let mut made: HashMap<u32, u64> = all
        .iter()
        .filter(|process| process.id == root)
        .map(|process| (process.id, process.made))
        .collect();
    loop {
        let known = made.len();
        for process in all {
            if made
                .get(&process.parent)
                .is_some_and(|parent| process.made >= *parent)
            {
                made.entry(process.id).or_insert(process.made);
            }
        }
        if made.len() == known {
            break;
        }
    }
    let ours = all.iter().filter(|process| made.contains_key(&process.id));
    ours.cloned().collect()
}

/// What `script` prints.
pub fn powershell(script: &str) -> String {
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(NO_WINDOW)
        .output()
        .expect("PowerShell ran");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The machine's processes, but for the two that are none.
fn all() -> Vec<Process> {
    let said = powershell(
        "Get-CimInstance Win32_Process | Where-Object CreationDate | ForEach-Object { \
           ($_.ProcessId, $_.ParentProcessId, $_.CreationDate.ToFileTimeUtc(), \
            ($_.KernelModeTime + $_.UserModeTime), $_.Name, \
            ($_.CommandLine -replace '\\s', ' ')) -join \"`t\" }",
    );
    said.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(6, '\t');
            Some(Process {
                id: parts.next()?.parse().ok()?,
                parent: parts.next()?.parse().ok()?,
                made: parts.next()?.parse().ok()?,
                cpu: parts.next()?.parse::<f64>().ok()? / 10_000.0,
                name: parts.next()?.to_owned(),
                command: parts.next()?.to_owned(),
            })
        })
        .collect()
}

/// The browser `root` and the processes under it.
pub fn of(root: u32) -> Vec<Process> {
    under(&all(), root)
}

/// Ends the browser `child`, by its handle and it alone. The processes
/// under it end with it, by the jobs it holds, or this fails.
pub fn end(child: &mut Child) {
    let ours = of(child.id());
    let _ = child.kill();
    let _ = child.wait();
    let began = Instant::now();
    loop {
        let now = all();
        let left = ours.iter().filter(|process| {
            now.iter()
                .any(|other| (other.id, other.made) == (process.id, process.made))
        });
        let left: Vec<_> = left.collect();
        if left.is_empty() {
            return;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "they outlived the browser: {left:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
