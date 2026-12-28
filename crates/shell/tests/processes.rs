//! The browser's renderers as processes of its executable (M34.2,
//! docs/design/processes.md): started, answering, ended and killed.

#![forbid(unsafe_code)]

use std::io::Read;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use engine::ipc::{self, IPC_VERSION, ToBrowser, ToRenderer};

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// `CREATE_NO_WINDOW`: a helper opens no console of its own over what
/// the machine's user is at.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

#[test]
fn the_browser_starts_renderers_and_ends_them() {
    let out = Command::new(BROWSER)
        .arg("--check-processes")
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.contains("renderer 1: Shutdown, exit code 0"), "{said}");
    // Killed: 1 on Windows, where the browser ends it so; a signal's end,
    // without a code, elsewhere. The check fails on a code of zero.
    assert!(
        said.contains("renderer 2: BadMessage(\"the check's\"), exit code "),
        "{said}"
    );
    assert!(!said.contains("renderer 2: BadMessage(\"the check's\"), exit code 0"));
}

#[test]
fn a_renderer_answers_the_hello_and_ends_with_its_input() {
    let mut renderer = Command::new(BROWSER)
        .args(["--renderer", "4"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("started");
    let to_renderer = ipc::Sender::<ToRenderer>::new(renderer.stdin.take().expect("a pipe"));
    let mut from_renderer = renderer.stdout.take().expect("a pipe");
    to_renderer
        .send(&ToRenderer::Hello {
            version: IPC_VERSION,
            process: 4,
        })
        .expect("sent");
    let answer = ipc::read_message::<ToBrowser>(&mut from_renderer).expect("read");
    assert_eq!(
        answer,
        Some(ToBrowser::Hello {
            version: IPC_VERSION
        })
    );
    to_renderer.close();
    assert!(matches!(
        ipc::read_message::<ToBrowser>(&mut from_renderer),
        Ok(None)
    ));
    assert!(renderer.wait().expect("ended").success());
}

#[test]
fn a_renderer_refuses_a_hello_of_another_version() {
    let mut renderer = Command::new(BROWSER)
        .args(["--renderer", "5"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("started");
    let to_renderer = ipc::Sender::<ToRenderer>::new(renderer.stdin.take().expect("a pipe"));
    to_renderer
        .send(&ToRenderer::Hello {
            version: IPC_VERSION + 1,
            process: 5,
        })
        .expect("sent");
    let status = renderer.wait().expect("ended");
    let mut said = String::new();
    renderer
        .stderr
        .take()
        .expect("a pipe")
        .read_to_string(&mut said)
        .expect("read");
    assert!(!status.success());
    assert!(said.contains("a hello of version"), "{said}");
}

/// Whether a process of number `id` runs, the browser's program: the
/// number another program's process took since is not it.
#[cfg(windows)]
fn runs(id: u32) -> bool {
    let image = std::path::Path::new(BROWSER)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the browser's file name");
    let list = Command::new("tasklist")
        .args([
            "/FI",
            &format!("PID eq {id}"),
            "/FI",
            &format!("IMAGENAME eq {image}"),
            "/NH",
        ])
        .creation_flags(NO_WINDOW)
        .output()
        .expect("tasklist ran");
    String::from_utf8_lossy(&list.stdout).contains(&format!(" {id} "))
}

#[cfg(windows)]
#[test]
fn a_renderer_ends_with_the_browser_that_started_it() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "orphan"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    let (id, made) = said
        .trim()
        .strip_prefix("renderer 3: process ")
        .and_then(|rest| rest.split_once(" made "))
        .and_then(|(id, made)| Some((id.parse::<u32>().ok()?, made.parse::<u64>().ok()?)))
        .expect("its process's number and when it was made");
    // The renderer is its number and when it was made: a busy machine
    // gives the number to another process soon, another renderer of a
    // test beside this among them (2026-12-07: a full gate's run saw
    // the number run past the deadline). Thirty seconds guard a hang;
    // the time it took is said, and a second is already long.
    let began = std::time::Instant::now();
    while runs_made(id, made) && began.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let took = began.elapsed();
    assert!(
        !runs_made(id, made),
        "renderer process {id} (made {made}) outlived its browser by {took:?}"
    );
    if took > std::time::Duration::from_secs(1) {
        eprintln!("renderer process {id} took {took:?} to end after its browser");
    }
}

/// G288: a browser killed at any step of a launch leaves nothing.
#[cfg(windows)]
#[test]
fn a_browser_killed_while_it_starts_a_process_leaves_none_behind() {
    let left = |kind: &str, step: u32| {
        let out = Command::new(BROWSER)
            .args(["--check-processes", "launch", kind, &step.to_string()])
            .output()
            .expect("the check ran");
        let said = String::from_utf8_lossy(&out.stdout);
        let complained = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{kind}, {said}{complained}");
        let (id, made) = said
            .trim()
            .strip_prefix(&format!("step {step}: process "))
            .and_then(|rest| rest.split_once(" made "))
            .and_then(|(id, made)| Some((id.parse::<u32>().ok()?, made.parse::<u64>().ok()?)))
            .expect("its process's number and when it was made");
        let began = std::time::Instant::now();
        while runs_made(id, made) {
            if began.elapsed() > std::time::Duration::from_secs(30) {
                // Not left for the user's machine to carry.
                end_made(id, made);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    };
    let mut found = Vec::new();
    for kind in ["renderer", "gpu"] {
        found.extend(
            (1..=3)
                .filter(|&step| left(kind, step))
                .map(|step| (kind, step)),
        );
    }
    assert!(found.is_empty(), "left behind: {found:?}");
}

/// Whether the process of number `id` made at `made` (Windows' time,
/// hundreds of nanoseconds since 1601) runs: one given the number since
/// is not it. Asked of WMI, which needs no handle of the process, a
/// sandboxed renderer's among them; one made at `0`, unknown, is told by
/// its number and program alone.
#[cfg(windows)]
fn runs_made(id: u32, made: u64) -> bool {
    if made == 0 {
        return runs(id);
    }
    // WMI's creation time is to the microsecond: the same process's is
    // within ten of Windows' hundreds of nanoseconds.
    made_at(id).is_some_and(|then| then.abs_diff(made) < 10)
}

/// When the process that has number `id` now was made.
#[cfg(windows)]
fn made_at(id: u32) -> Option<u64> {
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter 'ProcessId = {id}'; \
         if ($p) {{ $p.CreationDate.ToFileTimeUtc() }}"
    );
    let asked = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(NO_WINDOW)
        .output()
        .expect("powershell ran");
    String::from_utf8_lossy(&asked.stdout).trim().parse().ok()
}

/// Ends the process of number `id` made at `made`, and no other: its
/// handle is taken before it is asked when it was made, and it is ended
/// by that one.
#[cfg(windows)]
fn end_made(id: u32, made: u64) {
    let script = format!(
        "$p = Get-Process -Id {id}; $held = $p.Handle; \
         if ($held -and [Math]::Abs($p.StartTime.ToFileTimeUtc() - {made}) -lt 10) {{ $p.Kill() }}"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(NO_WINDOW)
        .output();
}

#[cfg(windows)]
#[test]
fn only_the_process_meant_is_ended() {
    let mut child = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep 120",
        ])
        .creation_flags(NO_WINDOW)
        .spawn()
        .expect("powershell started");
    let id = child.id();
    let made = made_at(id).expect("it runs");
    // As if its number had been another's a second before.
    end_made(id, made - 10_000_000);
    assert!(child.try_wait().expect("asked").is_none(), "another ended");
    end_made(id, made);
    let ended = (0..200).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        child.try_wait().expect("asked")
    });
    let _ = child.kill();
    let _ = child.wait();
    assert!(ended.is_some(), "it runs on");
}

/// A decoder process behind its doors (docs/design/video.md): what it is
/// refused, a clip's pictures and sound through it, and no two in one
/// container. The check removes the containers it made.
#[cfg(windows)]
#[test]
fn a_decoder_process_decodes_behind_closed_doors() {
    let clip = |path: &str| format!("{}/../engine/tests/{path}", env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(BROWSER)
        .args(["--check-processes", "codec"])
        // Red above green, and the note A4.
        .args([
            clip("khronos/resources/red-green.mp4"),
            clip("wpt/media/A4.mp4"),
        ])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    for line in [
        "the user's file, read: refused",
        "its container's folder, written: refused",
        "its container's folder, a stream of it: refused",
        "its container's registry, written: refused",
        "the machine's own network: refused",
        "code made at run time: refused",
        "a door open again: refused",
        "the kernel's graphics calls: refused",
        // Red, green, and the note's pitch.
        "H264: 150 of 150 packets, 80x128, Bt601, above (76, 84, 254), below (150, 42, 19)",
        "Aac: 132 of 132 packets, 44100 Hz, 1 channels, 135168 frames, a tone of 440 Hz",
        "decoder: exit code 0",
        // Both clips' pictures and sound, however often they are opened.
        "the first clip: 384 outputs in",
        "the others: 222 outputs in",
        "the first again, beside them: 384 outputs in",
        "the first again, alone: 384 outputs in",
        "the same, flushed: 384 outputs in",
        "decoders at once: 8, and no more",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    // Each call of the system's decoders is timed.
    println!("{complained}");
    for call in ["opened", "told its end", "flushed", "released"] {
        assert!(complained.contains(&format!(" {call}: ")), "{complained}");
    }
}

/// Two MP4 files in one page, through the relay and one decoder process.
#[cfg(windows)]
#[test]
fn a_page_plays_h264_and_aac() {
    let clip = |path: &str| format!("{}/../engine/tests/{path}", env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(BROWSER)
        .args(["--check-processes", "codec-page"])
        .args([
            clip("khronos/resources/red-green.mp4"),
            clip("wpt/media/A4.mp4"),
        ])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    println!("{said}{complained}");
    assert!(out.status.success(), "{said}{complained}");
    for line in [
        "canPlayType: probably",
        "video 0: ended at 5.0 s",
        "video 1: ended at 3.1 s",
        "once more: first picture",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    assert_eq!(said.matches("a decoder starts").count(), 1, "{said}");
    // Its calls are timed, for where this fails and not here.
    assert!(
        complained.contains("decoder 1: ") && complained.contains(" opened: "),
        "{complained}"
    );
}

#[cfg(windows)]
#[test]
fn a_renderer_runs_in_the_sandbox() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "sandbox"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    for refused in [
        "the user's file, read: refused",
        "the user's folder, listed: refused",
        "the temporary folder, written: refused",
        "the folder of the profile, written: refused",
        "a folder of the users, written at low integrity: refused",
        "the executable, written: refused",
        "a child process: refused",
        "more memory than a renderer may have: refused",
        "the desktop's global state, changed: refused",
    ] {
        assert!(said.contains(refused), "{refused}: {said}");
    }
    assert!(said.contains("the system's fonts, read: allowed"), "{said}");
}

#[cfg(windows)]
#[test]
fn a_renderers_crash_leaves_a_dump_the_browser_wrote() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "crash"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(
        said.contains("renderer 8 (panic): Ended, exit code 0x65, dump of "),
        "{said}"
    );
    assert!(said.contains("the check's panic"), "{said}");
    assert!(
        said.contains("renderer 9 (fault): Ended, exit code 0xc0000005, dump of "),
        "{said}"
    );
}

#[test]
fn a_renderer_killed_mid_animation_leaves_a_page_that_a_reload_brings_back() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "kill"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.contains("the page saying so: true"), "{said}");
}

#[test]
fn a_tab_keeps_at_most_the_cap_of_renderer_processes() {
    let server = net::test_server::TestServer::plain(|_| {
        net::test_server::Reply::ok("text/html", b"<p>a site</p>")
    });
    let out = Command::new(BROWSER)
        .args(["--check-processes", "cap", &server.port().to_string()])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.contains("site 19: 16 renderers"), "{said}");
}

/// `navigator.deviceMemory` (2026-11-20): the renderer reads the
/// physical memory in its sandbox as the browser does, and tells it
/// rounded as the reference does. On Windows alone, where the shell reads
/// it (GlobalMemoryStatusEx); elsewhere it is not read, and the engine
/// tells the reference's value for none (CI 44792575288).
#[cfg(windows)]
#[test]
fn a_renderer_reads_the_device_memory_in_its_sandbox() {
    let server = net::test_server::TestServer::plain(|_| {
        net::test_server::Reply::ok(
            "text/html",
            b"<script>document.title = String(navigator.deviceMemory)</script>",
        )
    });
    let out = Command::new(BROWSER)
        .args([
            "--check-processes",
            "devicememory",
            &server.port().to_string(),
        ])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.starts_with("device memory: renderer says "), "{said}");
}

/// M35.1: the memory of each class of page, the page-load benchmark's
/// pages, each shown in a renderer of its own.
#[test]
fn what_a_renderer_holds_is_said_for_each_class_of_page() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/benches/pages");
    let mut pages: Vec<String> = std::fs::read_dir(&root)
        .expect("the benchmark's pages")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".html"))
        .collect();
    pages.sort();
    let served = root.clone();
    let server = net::test_server::TestServer::plain(move |request| {
        let path = request.target.split('?').next().unwrap_or("");
        let file = served.join(path.trim_start_matches('/'));
        let kind = match file.extension().and_then(|kind| kind.to_str()) {
            Some("html") => "text/html",
            Some("css") => "text/css",
            Some("png") => "image/png",
            _ => "application/octet-stream",
        };
        match std::fs::read(&file) {
            Ok(bytes) if !path.contains("..") => net::test_server::Reply::ok(kind, &bytes),
            _ => net::test_server::Reply::with_fields(404, &[], b""),
        }
    });
    let out = Command::new(BROWSER)
        .args(["--check-processes", "memory", &server.port().to_string()])
        .args(&pages)
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    for page in &pages {
        let line = said
            .lines()
            .find(|line| line.starts_with(&format!("{page}: renderer process ")))
            .unwrap_or_else(|| panic!("no line for {page}: {said}"));
        assert!(!line.ends_with("working set 0 KB"), "{line}");
    }
    assert!(said.contains("browser process: private "), "{said}");
}

#[test]
fn a_renderer_process_shows_a_page_for_the_browser() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "page"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.starts_with("page: about:silver Loaded, "), "{said}");
}

#[test]
fn the_devtools_panel_is_shown_by_a_renderer_process_of_its_own() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "devtools"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(
        said.starts_with("devtools: panel Loaded in renderer process Some("),
        "{said}"
    );
    assert!(said.contains(" locked devtools:, asked "), "{said}");
    assert!(said.contains(r#""method":"page.info""#), "{said}");
    assert!(said.contains(r#""title":"Silver Browser""#), "{said}");
}

#[test]
fn the_gpu_process_is_started_through_the_relay_and_answers_for_an_adapter() {
    // M41, D38: the same executable with `--gpu`, sandboxed as a renderer
    // is on Windows; an adapter or none, as the machine has (CI's Windows
    // runners have none the GPU service takes).
    let out = Command::new(BROWSER)
        .args(["--check-processes", "gpu"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(
        said.starts_with("gpu process: running\nadapter: "),
        "{said}"
    );
    // With an adapter, a device under the GPU process's sandbox, and a
    // buffer its queue wrote read back (M41 step 2).
    if !said.contains("adapter: none") {
        assert!(
            said.ends_with("device: made\nbuffer: read [1, 2, 3, 4]\nmapped: ok\n"),
            "{said}"
        );
    }
}

#[test]
fn the_webgl_acceptance_pages_draw_through_a_renderer_and_the_gpu_process() {
    // M41.6: the pages of engine::webgl::acceptance in a renderer, drawn
    // by the GPU process, give the reference browser's lines; where the
    // machine has no adapter, the pages say "no gl".
    let out = Command::new(BROWSER)
        .args(["--check-processes", "webgl"])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    assert!(said.starts_with("webgl: renderer process Some("), "{said}");
    assert!(
        said.ends_with("acceptance: the reference's\n") || said.ends_with("\nno gl\n"),
        "{said}"
    );
}

/// The replay clock's code is in a build with the `replay` feature
/// alone (2026-12-07): the js crate's marker is in the browser's binary
/// exactly when the feature is on, never in a release or dogfood build.
#[test]
fn the_replay_clock_is_in_a_replay_build_alone() {
    let binary = std::fs::read(BROWSER).expect("the browser's binary");
    let mark: &[u8] = b"silver-replay-clock-and-seed";
    let held = binary.windows(mark.len()).any(|window| window == mark);
    assert_eq!(held, cfg!(feature = "replay"));
}

/// The DLLs loaded when they are first called come from System32 alone:
/// with one of each one's name beside the executable, where a downloaded
/// file could sit, not one of those is loaded.
#[cfg(all(windows, target_env = "msvc"))]
#[test]
fn a_dll_beside_the_executable_is_not_loaded() {
    let script = include_str!("../build.rs");
    let names: Vec<String> = script
        .split_once("const LATE")
        .and_then(|(_, rest)| rest.split_once("= ["))
        .and_then(|(_, rest)| rest.split_once("];"))
        .map(|(names, _)| names.split('"').skip(1).step_by(2))
        .expect("the names")
        .map(|name| format!("{name}.dll"))
        .collect();
    assert_eq!(names.len(), 13, "{names:?}");
    let system =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("Windows")).join("System32");
    let folder = std::env::temp_dir().join(format!("silver-late-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let browser = folder.join("silver-browser.exe");
    std::fs::copy(BROWSER, &browser).expect("the browser copied");
    for name in &names {
        // Any DLL does, as long as it loads.
        std::fs::copy(system.join("version.dll"), folder.join(name)).expect("a DLL planted");
    }
    let out = Command::new(&browser)
        .args(["--check-processes", "late"])
        .args(&names)
        .output();
    let _ = std::fs::remove_dir_all(&folder);
    let out = out.expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    for name in &names {
        let line = format!("{name}: {}", system.join(name).display()).to_lowercase();
        assert!(said.contains(&line), "{line}: {said}");
    }
}

/// A program that is not Silver's own, as Explorer is with a download, has
/// none of the limits on DLLs that Silver's processes have: it finds one in
/// `PATH`'s folders, and System32 is not looked in first for it. Explorer
/// itself is Windows' own, whatever is beside the executable.
#[cfg(windows)]
#[test]
fn a_program_that_is_started_looks_for_its_dlls_as_it_would() {
    let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("Windows"));
    let system = windows.join("System32");
    let folder = std::env::temp_dir().join(format!("silver-starts-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    std::fs::copy(
        system.join("version.dll"),
        folder.join("silver-planted.dll"),
    )
    .expect("a DLL planted");
    let script = "$k = Add-Type -PassThru -Name K -MemberDefinition \
         '[DllImport(\"kernel32\", CharSet = CharSet.Unicode)] \
         public static extern IntPtr LoadLibrary(string name);'; \
         \"found: $($k::LoadLibrary('silver-planted.dll') -ne 0)\"; \
         \"first: $((Get-ProcessMitigation -Id $PID).ImageLoad.PreferSystem32)\"";
    let mut path = folder.clone().into_os_string();
    path.push(";");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let out = Command::new(BROWSER)
        .args(["--check-processes", "starts"])
        .arg(system.join("WindowsPowerShell\\v1.0\\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("PATH", path)
        .creation_flags(NO_WINDOW)
        .output()
        .expect("the check ran");
    let _ = std::fs::remove_dir_all(&folder);
    let said = String::from_utf8_lossy(&out.stdout);
    let complained = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}{complained}");
    let explorer = format!("opens with {}", windows.join("explorer.exe").display());
    assert!(said.contains(&explorer), "{said}");
    assert!(said.contains("found: True"), "{said}{complained}");
    let first = said.lines().find_map(|line| line.strip_prefix("first: "));
    assert!(first.is_some_and(|on| on != "ON"), "{said}{complained}");
}

/// Every function loaded late is in its DLL's table. Where two crates
/// spell a DLL's name in two ways, Microsoft's linker leaves one's
/// functions out, and the first call of one crashes: winit's were lost so
/// to the clipboard's `USER32.dll` (vendor/README.md). A slot that waits
/// for its function points at the code that loads it, which names the slot.
#[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
#[test]
fn every_late_import_is_in_its_dlls_table() {
    let exe = std::fs::read(BROWSER).expect("the browser read");
    let long = |at: usize| u32::from_le_bytes(exe[at..at + 4].try_into().expect("four")) as usize;
    let quad = |at: usize| u64::from_le_bytes(exe[at..at + 8].try_into().expect("eight")) as usize;
    let header = long(60);
    let optional = header + 24;
    let (base, sizes) = (quad(optional + 24), long(header + 20) & 0xffff);
    // Each section's place in memory, its length there and in the file, and
    // its place in the file.
    let sections: Vec<[usize; 4]> = (0..long(header + 6) & 0xffff)
        .map(|n| optional + sizes + n * 40)
        .map(|at| [long(at + 12), long(at + 16), long(at + 20), at])
        .collect();
    let place = |address: usize| {
        sections
            .iter()
            .find(|[from, length, ..]| (*from..from + length).contains(&address))
            .map(|[from, _, file, _]| address - from + file)
    };
    // The late DLLs' own tables: 32 bytes a DLL.
    let mut tables = Vec::new();
    let mut at = place(long(optional + 112 + 13 * 8)).expect("late DLLs");
    while long(at + 4) != 0 {
        let names = place(long(at + 16)).expect("a DLL's functions");
        let count = (0..).take_while(|n| quad(names + n * 8) != 0).count();
        let from = long(at + 12);
        tables.push(from..from + count * 8);
        at += 32;
    }
    assert!(tables.len() >= 10, "{} late DLLs", tables.len());
    let mut slots = Vec::new();
    for [from, length, file, _] in &sections {
        for n in (0..length.saturating_sub(7)).step_by(8) {
            let Some(code) = quad(file + n).checked_sub(base) else {
                continue;
            };
            // lea rax, [the slot]
            if let Some(at) = place(code)
                && exe[at..].starts_with(&[0x48, 0x8d, 0x05])
                && code + 7 + long(at + 3) == from + n
            {
                slots.push(from + n);
            }
        }
    }
    let kept: usize = tables.iter().map(|table| table.len() / 8).sum();
    let lost = slots
        .iter()
        .filter(|slot| !tables.iter().any(|table| table.contains(slot)))
        .count();
    assert_eq!(
        (slots.len(), lost),
        (kept, 0),
        "late functions, and those in no table"
    );
}

/// What is copied is pasted, through Windows' clipboard, on another than
/// the user's.
#[cfg(windows)]
#[test]
fn what_is_copied_is_pasted() {
    let out = Command::new(BROWSER)
        .args(["--check-processes", "clipboard"])
        .output()
        .expect("the browser ran");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?}: {said}", out.status);
}
