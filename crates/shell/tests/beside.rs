//! No DLL beside the executable, where a downloaded file could sit, is
//! loaded by any of Silver's processes. Beside a copy of it are planted an
//! empty DLL of every name System32 has, of every name the executable holds
//! and of every name the DLLs its processes load hold: so no list has to be
//! kept, a new crate's are among them, and so are those System32 lacks. So
//! are the files by which Windows sends a program's DLLs to its folder.
//! Then a page that draws, plays and uses WebGL is shown, and each planted
//! file is deleted: Windows refuses that of one a process has.
//!
//! It shows a window, aside, as `idle_cpu` does and on the same terms:
//! `SILVER_WINDOWED_TESTS`.

#![forbid(unsafe_code)]
#![cfg(all(windows, target_env = "msvc"))]

use std::collections::BTreeSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use net::test_server::{Reply, TestServer};

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// `CREATE_NO_WINDOW`.
const NO_WINDOW: u32 = 0x0800_0000;

const PAGE: &[u8] = b"<!DOCTYPE html><title>beside</title><input value=x><canvas id=c></canvas>\
    <audio id=a muted loop src=/silence.wav></audio><script>\
    var g = c.getContext('webgl');\
    if (g) { g.clearColor(0, 1, 0, 1); g.clear(g.COLOR_BUFFER_BIT); }\
    a.play().catch(function () {});\
    setTimeout(function () { fetch('/said?' + (g ? 'webgl' : 'none')); }, 3000);\
    </script>";

/// Two seconds of nothing.
fn silence() -> Vec<u8> {
    let samples = 48_000 * 2 * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + samples).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&96_000u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&samples.to_le_bytes());
    wav.resize(wav.len() + samples as usize, 0);
    wav
}

/// The names of DLLs in `file`, in letters of a byte and of two. Rust puts
/// its texts one after another with nothing between: with `joined`, every
/// end of a name is one too.
fn names_in(file: &[u8], joined: bool, names: &mut BTreeSet<String>) {
    let mut from = 0;
    while let Some(dot) = file[from..].iter().position(|&byte| byte == b'.') {
        let at = from + dot;
        from = at + 1;
        for width in [1, 2] {
            let letter = |back: usize| {
                let start = at.checked_sub(back * width)?;
                let wide = width == 1 || file.get(start + 1) == Some(&0);
                let byte = file[start].to_ascii_lowercase();
                (wide && (byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))).then_some(byte)
            };
            let ends = b"dll".iter().zip(1..).all(|(want, n)| {
                file.get(at + n * width).map(u8::to_ascii_lowercase) == Some(*want)
            });
            if !ends {
                continue;
            }
            let mut name: Vec<u8> = (1..=40).map_while(letter).collect();
            let shortest = if joined { 1 } else { name.len().max(1) };
            name.reverse();
            for start in 0..(name.len() + 1).saturating_sub(shortest) {
                let name = String::from_utf8_lossy(&name[start..]);
                names.insert(format!("{name}.dll"));
            }
        }
    }
}

/// The DLLs of System32: their names, and the smallest that a process of
/// 64 bits can load.
fn system(folder: &Path) -> (BTreeSet<String>, PathBuf) {
    let mut names = BTreeSet::new();
    let mut smallest: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(folder).expect("System32").flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Ok(kept) = entry.metadata() else { continue };
        if !name.ends_with(".dll") || !kept.is_file() {
            continue;
        }
        names.insert(name);
        if smallest
            .as_ref()
            .is_none_or(|(least, _)| kept.len() < *least)
            && std::fs::read(entry.path()).is_ok_and(|dll| is_64_bit(&dll))
        {
            smallest = Some((kept.len(), entry.path()));
        }
    }
    (names, smallest.expect("a DLL").1)
}

fn is_64_bit(dll: &[u8]) -> bool {
    let header = dll
        .get(60..64)
        .map(|at| u32::from_le_bytes([at[0], at[1], at[2], at[3]]) as usize);
    header.and_then(|at| dll.get(at..at + 6)) == Some(b"PE\0\0\x64\x86")
}

/// Ends the browser `id` and every process under it.
fn end(id: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &id.to_string(), "/T", "/F"])
        .creation_flags(NO_WINDOW)
        .output();
}

/// The files the browser `id` and the processes under it have loaded, and
/// how many of those processes are Silver's and which of them does not
/// look in System32 first, as they are made to. (Windows adds one of its
/// own, the console's.)
fn modules(id: u32) -> (Vec<PathBuf>, String) {
    let script = format!(
        "$all = Get-CimInstance Win32_Process; $ids = @({id}); \
         do {{ $n = $ids.Count; $ids += $all | Where-Object {{ \
         $ids -contains $_.ParentProcessId -and $ids -notcontains $_.ProcessId }} | \
         ForEach-Object {{ $_.ProcessId }} }} while ($ids.Count -gt $n); \
         $under = $all | Where-Object {{ $ids -contains $_.ProcessId -and \
         $_.ProcessId -ne {id} -and $_.Name -like 'silver*' }}; \
         $not = $under | Where-Object {{ \
         (Get-ProcessMitigation -Id $_.ProcessId).ImageLoad.PreferSystem32 -ne 'ON' }}; \
         \"$(@($under).Count) $($not.CommandLine)\"; \
         $ids | ForEach-Object {{ (Get-Process -Id $_).Modules.FileName }} | Sort-Object -Unique"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(NO_WINDOW)
        .output()
        .expect("PowerShell");
    let said = String::from_utf8_lossy(&out.stdout);
    let mut lines = said.lines();
    let under = lines.next().unwrap_or_default().to_owned();
    let files = lines.map(|line| PathBuf::from(line.trim())).collect();
    (files, under)
}

/// Puts beside the executable the two files that Windows takes DLLs from its
/// folder by, for a program with no manifest of its own.
fn sent_beside(folder: &Path) {
    let manifest = br#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
        <file name="dxgi.dll"/><file name="dwmapi.dll"/><file name="uxtheme.dll"/></assembly>"#;
    std::fs::write(folder.join("silver-browser.exe.manifest"), manifest).expect("a manifest");
    std::fs::write(folder.join("silver-browser.exe.local"), b"").expect("a file");
}

/// Shows the page with `browser` and gives what it said, once it drew and
/// played, while `look` is given the browser.
fn show<T>(browser: &Path, look: impl FnOnce(u32) -> T) -> (Result<String, String>, T) {
    let (says, said) = mpsc::channel();
    let server = TestServer::plain(move |request| match request.target.split_once('?') {
        Some(("/said", what)) => {
            let _ = says.send(what.to_owned());
            Reply::ok("text/plain", b"")
        }
        _ if request.target == "/silence.wav" => Reply::ok("audio/wav", &silence()),
        _ => Reply::ok("text/html", PAGE),
    });
    let mut child = Command::new(browser)
        .args(["--temporary-profile", "--window-aside", "--enable-scripts"])
        .arg(server.url("/").as_str())
        .creation_flags(NO_WINDOW)
        .spawn()
        .expect("the browser started");
    let shown = said
        .recv_timeout(Duration::from_secs(60))
        .map_err(|e| format!("{e}; the browser: {:?}", child.try_wait()));
    let seen = look(child.id());
    end(child.id());
    let _ = child.wait();
    (shown, seen)
}

#[test]
fn no_dll_beside_the_executable_is_loaded() {
    if std::env::var_os("SILVER_WINDOWED_TESTS").is_none() {
        eprintln!("left out: set SILVER_WINDOWED_TESTS to show a window");
        return;
    }
    let (first, (modules, under)) = show(Path::new(BROWSER), modules);
    let first = first.expect("the page shown");
    let (count, not) = under.split_once(' ').expect("the processes counted");
    let count: usize = count.parse().expect("a number");
    assert!(
        count > 1 && not.is_empty(),
        "{count}, not System32 first: {not:?}"
    );
    assert!(modules.len() > 50, "{modules:?}");
    let root = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows"));
    let (mut names, empty) = system(&root.join("System32"));
    let had = names.len();
    names_in(
        &std::fs::read(BROWSER).expect("the browser read"),
        true,
        &mut names,
    );
    for module in modules.iter().filter(|m| *m != Path::new(BROWSER)) {
        if let Ok(file) = std::fs::read(module) {
            names_in(&file, false, &mut names);
        }
    }
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("beside-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let browser = folder.join("silver-browser.exe");
    std::fs::copy(BROWSER, &browser).expect("the browser copied");
    let empty = std::fs::read(empty).expect("an empty DLL");
    names.retain(|name| std::fs::write(folder.join(name), &empty).is_ok());
    sent_beside(&folder);
    let (shown, loaded) = show(&browser, |_| {
        let kept = names
            .iter()
            .filter(|name| std::fs::remove_file(folder.join(name)).is_err());
        kept.collect::<Vec<_>>()
    });
    // Windows lets a file go a moment after its process.
    for _ in 0..50 {
        if std::fs::remove_dir_all(&folder).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let lacked = names.len() - had;
    eprintln!(
        "{} names planted, {lacked} not System32's; {first}, {shown:?}",
        names.len()
    );
    assert!(lacked > 0);
    assert!(loaded.is_empty(), "loaded from beside it: {loaded:?}");
    assert_eq!(shown, Ok(first));
}

/// What `file`, an executable, keeps in its section of resources.
fn resources(file: &[u8]) -> &[u8] {
    let two = |at: usize| usize::from(u16::from_le_bytes([file[at], file[at + 1]]));
    let four = |at: usize| two(at) | two(at + 2) << 16;
    let head = four(0x3c);
    let sections = head + 24 + two(head + 20);
    let own = (0..two(head + 6))
        .map(|n| sections + n * 40)
        .find(|&at| file[at..].starts_with(b".rsrc\0"))
        .expect("the executable has resources");
    &file[four(own + 20)..][..four(own + 16)]
}

/// The manifest is what shuts out the two files of `sent_beside`, and it
/// says what Windows takes a program with none to be: run as whoever starts
/// it. Anything more (scaling, versions of Windows, a code page, long paths,
/// common controls) would change how Silver runs.
#[test]
fn the_executable_has_a_manifest_that_asks_for_nothing() {
    let file = std::fs::read(BROWSER).expect("the browser read");
    let text = String::from_utf8_lossy(resources(&file));
    assert_eq!(text.matches("<assembly").count(), 1, "{text}");
    let manifest = &text[text.find("<assembly").expect("it is there")..];
    let end = manifest.find("</assembly>").expect("it ends");
    let manifest = manifest[..end].replace('\'', "\"");
    let elements: Vec<&str> = manifest
        .split('<')
        .filter(|tag| !tag.is_empty() && !tag.starts_with('/'))
        .map(|tag| tag.split([' ', '>', '/']).next().unwrap_or_default())
        .collect();
    let asked = [
        "assembly",
        "trustInfo",
        "security",
        "requestedPrivileges",
        "requestedExecutionLevel",
    ];
    assert_eq!(elements, asked, "{manifest}");
    assert!(
        manifest.contains(r#"level="asInvoker" uiAccess="false""#),
        "{manifest}"
    );
}

#[test]
fn a_dlls_name_is_found_in_either_letters_and_joined() {
    let mut file = b"\0one.dlltwo.DLL\0 not.dl\0\0\0".to_vec();
    file.extend("Wide.dll".encode_utf16().flat_map(u16::to_le_bytes));
    let mut names = BTreeSet::new();
    names_in(&file, false, &mut names);
    let found: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(found, ["one.dll", "one.dlltwo.dll", "wide.dll"]);
    names_in(&file, true, &mut names);
    assert!(
        names.contains("two.dll") && names.contains("ide.dll"),
        "{names:?}"
    );
}
