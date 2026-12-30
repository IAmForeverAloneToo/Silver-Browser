//! The shell's processes (M34, docs/design/processes.md): a renderer's
//! life when the executable is started with `--renderer <number>`, its
//! channel the process's standard input and output; and
//! `--check-processes`, which starts renderers the way the browser does
//! and says on standard output what became of them, for the shell's tests
//! and for a user who wants to know; among them the sandbox's probes
//! (M34.3), run in a renderer started as any other.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use engine::service::{
    Event, Gone, HELLO_TIMEOUT, Launcher, MAX_RENDERER_MEMORY, RemoteTab, Renderer,
};
use engine::{FrameTime, LoadState, Url, View};

use crate::platform::ProcessLauncher;

/// A role of a process: what runs in it, and gives its exit code.
type Role = fn() -> i32;

/// The browser's processes that are shut in the sandbox, each by the first
/// word of its command line. They alone are started so, and they join no
/// console (`main`).
pub(crate) const SHUT_IN: [(&str, Role); 3] =
    [("--renderer", renderer), ("--gpu", gpu), ("--codec", codec)];

/// Runs this process as a renderer; its exit code. After its number,
/// `--crash` and three handles' values set it up to report its crash to
/// the browser (M34.4); then `--probe` and a file of the user's run the
/// sandbox's probes instead and say what became of each, and
/// `--crash-now` with `panic`, `fault` or `overflow` (its stack's, on a
/// thread of the engine's, G253) crashes it, for the check of the dumps. A panic that ends it is reported, its exit code 101's.
fn renderer() -> i32 {
    let mut arguments: Vec<OsString> = std::env::args_os().skip(3).collect();
    if arguments
        .first()
        .is_some_and(|first| first == "--replay-start")
    {
        #[cfg(feature = "replay")]
        if let Some(start_ms) = arguments
            .get(1)
            .and_then(|value| value.to_str()?.parse::<f64>().ok())
        {
            engine::replay_start_from(start_ms);
        }
        arguments.drain(..arguments.len().min(2));
    }
    if arguments.first().is_some_and(|first| first == "--crash") {
        let handles: Vec<usize> = arguments
            .iter()
            .skip(1)
            .take(3)
            .filter_map(|value| value.to_str()?.parse().ok())
            .collect();
        if let Ok(handles) = <[usize; 3]>::try_from(handles) {
            crate::platform::report_crashes(handles);
        }
        arguments.drain(..arguments.len().min(4));
    }
    #[cfg(windows)]
    if probed_consoles(&arguments) {
        return 0;
    }
    if arguments.first().is_some_and(|first| first == "--probe") {
        let file = arguments.get(1).map(PathBuf::from).unwrap_or_default();
        for (probe, outcome) in probe(&file) {
            println!("{probe}: {outcome}");
        }
        return 0;
    }
    // The site sweep's renderers time their phases (`--sweep-phases`).
    if arguments
        .iter()
        .any(|argument| argument == "--sweep-phases")
    {
        engine::time_phases();
    }
    let crash = arguments
        .first()
        .is_some_and(|first| first == "--crash-now")
        .then(|| arguments.get(1).and_then(|how| how.to_str()))
        .flatten();
    let ran = std::panic::catch_unwind(|| {
        match crash {
            Some("panic") => panic!("the check's panic"),
            Some("fault") => crate::platform::fault(),
            Some("overflow") => {
                let _ = std::thread::Builder::new()
                    .stack_size(engine::STACK_SIZE)
                    .spawn(|| overflow(0))
                    .map(std::thread::JoinHandle::join);
            }
            _ => {}
        }
        // On a thread of the engine's stack, which its scripts and its
        // layout need (G253), on every system alike: a main thread's is
        // the system's to give.
        std::thread::Builder::new()
            .name("renderer".to_owned())
            .stack_size(engine::STACK_SIZE)
            .spawn(|| engine::renderer::run(std::io::stdin(), std::io::stdout()))
            .map_err(|error| format!("no renderer thread: {error}"))
            .and_then(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
    });
    match ran {
        Ok(Ok(())) => 0,
        Ok(Err(why)) => {
            eprintln!("{why}");
            1
        }
        Err(_) => {
            crate::platform::crashed_by_panic();
            101
        }
    }
}

/// Runs this process as the GPU process (M41, D38), its channel the
/// process's standard input and output; after `--gpu`, `--crash` and
/// three handles' values set it up to report its crash as a renderer's
/// do. A panic that ends it is reported, its exit code 101's.
fn gpu() -> i32 {
    #[allow(unused_mut)]
    let mut arguments: Vec<OsString> = std::env::args_os().skip(2).collect();
    if arguments.first().is_some_and(|first| first == "--crash") {
        let handles: Vec<usize> = arguments
            .iter()
            .skip(1)
            .take(3)
            .filter_map(|value| value.to_str()?.parse().ok())
            .collect();
        if let Ok(handles) = <[usize; 3]>::try_from(handles) {
            crate::platform::report_crashes(handles);
        }
        arguments.drain(..arguments.len().min(4));
    }
    #[cfg(windows)]
    if probed_consoles(&arguments) {
        return 0;
    }
    #[cfg(feature = "gpu")]
    {
        let ran = std::panic::catch_unwind(|| {
            engine::gpu::process::run(std::io::stdin(), std::io::stdout())
        });
        match ran {
            Ok(Ok(())) => 0,
            Ok(Err(why)) => {
                eprintln!("{why}");
                1
            }
            Err(_) => {
                crate::platform::crashed_by_panic();
                101
            }
        }
    }
    #[cfg(not(feature = "gpu"))]
    {
        eprintln!("this build has no GPU service");
        1
    }
}

/// Runs this process as a decoder process (docs/design/video.md), its
/// channel the process's standard input and output: its doors closed
/// first, or nothing read at all. After `--codec`, `--crash` and three
/// handles' values set it up to report its crash as a renderer's do;
/// `--probe` with a file, a port and a folder says what it may still do
/// instead. A panic that ends it is reported, its exit code 101's.
fn codec() -> i32 {
    #[cfg(windows)]
    {
        let mut arguments: Vec<OsString> = std::env::args_os().skip(2).collect();
        if arguments.first().is_some_and(|first| first == "--crash") {
            let handles: Vec<usize> = arguments
                .iter()
                .skip(1)
                .take(3)
                .filter_map(|value| value.to_str()?.parse().ok())
                .collect();
            if let Ok(handles) = <[usize; 3]>::try_from(handles) {
                crate::platform::report_crashes(handles);
            }
            arguments.drain(..arguments.len().min(4));
        }
        let decoders = match crate::platform::codec::close_doors() {
            Ok(decoders) => decoders,
            Err(error) => {
                eprintln!("a door did not close: {error}");
                return 1;
            }
        };
        if probed_consoles(&arguments) {
            return 0;
        }
        if let [first, file, port, folder] = &arguments[..]
            && first == "--probe"
        {
            let port = port.to_str().and_then(|port| port.parse().ok());
            for (probe, outcome) in
                codec_probe(Path::new(file), port.unwrap_or(0), Path::new(folder))
            {
                println!("{probe}: {outcome}");
            }
            return 0;
        }
        #[cfg(feature = "codec-faults")]
        if arguments.first().is_some_and(|first| first == "--ask") {
            crate::platform::codec::asks();
            return 0;
        }
        #[cfg(feature = "codec-faults")]
        let decoders = codec_faults::Faulty::of(decoders, &arguments);
        let clock = codec_timed::clock(&arguments);
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (input, output) = (std::io::stdin(), std::io::stdout());
            match clock.clone() {
                Some(clock) => {
                    let decoders = codec_timed::Timed::of(decoders, clock);
                    engine::codec::process::run(decoders, input, output)
                }
                None => engine::codec::process::run(decoders, input, output),
            }
        }));
        #[cfg(feature = "codec-faults")]
        crate::platform::codec::answered();
        match ran {
            Ok(Ok(())) if clock.is_some_and(|clock| clock.slow()) => codec_timed::SLOW,
            Ok(Ok(())) => 0,
            Ok(Err(why)) => {
                eprintln!("{why}");
                1
            }
            Err(_) => {
                crate::platform::crashed_by_panic();
                101
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("the system's decoders are Windows' alone");
        1
    }
}

/// What a decoder process may do behind its doors, each by its name:
/// `refused`, all of it. `folder` is its container's own.
#[cfg(windows)]
fn codec_probe(file: &Path, port: u16, folder: &Path) -> Vec<(&'static str, String)> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default();
    let executable = std::env::current_exe().unwrap_or_default();
    let child = match std::process::Command::new(&executable)
        .args(["--renderer", "0"])
        .spawn()
    {
        Ok(mut child) => {
            let _ = child.kill();
            let _ = child.wait();
            "allowed".to_owned()
        }
        Err(_) => "refused".to_owned(),
    };
    // Windows' sockets do not even start in here, at which the standard
    // library panics.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let network = match std::panic::catch_unwind(|| engine::codec::reaches_this_machine(port)) {
        Ok(true) => "allowed",
        Ok(false) | Err(_) => "refused",
    };
    std::panic::set_hook(hook);
    let more = usize::try_from(engine::codec::MAX_CODEC_MEMORY).unwrap_or(usize::MAX);
    let memory = match Vec::<u8>::new().try_reserve_exact(more) {
        Ok(()) => "allowed",
        Err(_) => "refused",
    };
    // A stream hidden behind a folder's name.
    let mut stream = folder.as_os_str().to_owned();
    stream.push(":silver-sandbox-probe");
    let stream = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(stream);
    let mut said = vec![
        ("the user's file, read", outcome(std::fs::read(file))),
        (
            "the user's folder, listed",
            outcome(std::fs::read_dir(home)),
        ),
        (
            "the temporary folder, written",
            outcome(made_in(&std::env::temp_dir())),
        ),
        ("its container's folder, written", outcome(made_in(folder))),
        ("its container's folder, a stream of it", outcome(stream)),
        (
            "the executable, read",
            outcome(std::fs::File::open(&executable)),
        ),
        ("a child process", child),
        ("the machine's own network", network.to_owned()),
        ("more memory than a decoder may have", memory.to_owned()),
        (
            "the desktop's global state, changed",
            if crate::platform::desktop_closed() {
                "refused".to_owned()
            } else {
                "allowed".to_owned()
            },
        ),
    ];
    said.extend(crate::platform::codec::probe_doors());
    said
}

/// The argument after which a process says what it can do to the consoles
/// of the processes numbered after it.
#[cfg(windows)]
const PROBE_CONSOLES: &str = "--probe-consoles";

/// Whether `arguments` ask for that, once it is said: each console
/// attached to, and typed into. One attached to the user's terminal could
/// run any program there, outside of the sandbox.
#[cfg(windows)]
fn probed_consoles(arguments: &[OsString]) -> bool {
    let Some((first, ids)) = arguments.split_first() else {
        return false;
    };
    if first != PROBE_CONSOLES {
        return false;
    }
    for id in ids.iter().filter_map(|id| id.to_str()?.parse().ok()) {
        let (attached, typed) = crate::platform::console::type_into(id);
        println!("console of {id}, attached: {}", outcome(attached));
        println!("console of {id}, typed into: {}", outcome(typed));
    }
    true
}

/// Has a process of each role try the console this one was started from,
/// by its own number and by those of the others there; and first one shut
/// in nothing, which must be able to: else a refusal says nothing.
#[cfg(windows)]
fn check_consoles() -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let own = std::process::id();
    crate::platform::console::join_whatever();
    let mut ids = crate::platform::console::processes();
    if !ids.contains(&own) || ids.len() < 2 {
        return Err(format!("not started from a console: {ids:?}"));
    }
    ids.sort_by_key(|id| *id != own);
    let mut arguments: Vec<OsString> = vec![PROBE_CONSOLES.into()];
    arguments.extend(ids.iter().map(|id| id.to_string().into()));
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let free = std::process::Command::new(executable)
        .args(["--renderer", "0"])
        .args(&arguments)
        // CREATE_NO_WINDOW.
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| format!("the free process did not start: {error}"))?;
    let names = format!("SilverBrowser.Check.{own}");
    let launcher = codec_launcher(&names)?.with_arguments(arguments);
    let said = [
        (
            "free",
            Ok(String::from_utf8_lossy(&free.stdout).into_owned()),
        ),
        (
            "renderer",
            launcher
                .launch(7)
                .map_err(|e| e.to_string())
                .and_then(said_by),
        ),
        (
            "gpu",
            launcher
                .launch_gpu_probing()
                .map_err(|e| e.to_string())
                .and_then(said_by),
        ),
        (
            "codec",
            launcher
                .launch_codec()
                .map_err(|e| e.to_string())
                .and_then(said_by),
        ),
    ];
    let left = crate::platform::forget_containers(&names);
    let mut wrong = Vec::new();
    for (role, said) in said {
        let said = said.map_err(|error| format!("{role}: {error}"))?;
        for line in said.lines() {
            println!("{role}, {line}");
        }
        // Only a denied access is a refusal. With no console there is
        // nothing to type into: an invalid handle, and no other error.
        let as_due = |line: &str| match role {
            "free" => line.ends_with(": allowed"),
            _ if line.contains(", attached: ") => line.ends_with(": refused"),
            _ => line.ends_with("(os error 6))"),
        };
        if said.lines().count() != ids.len() * 2 || !said.lines().all(as_due) {
            wrong.push(role);
        }
    }
    if !left.is_empty() {
        return Err(format!("containers left: {left:?}"));
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!("not as it must be: {wrong:?}"))
    }
}

/// How long the check waits for what it waits for.
const WAIT: Duration = Duration::from_secs(20);

/// What the sandbox must refuse a renderer (M34.3, D2), by its probes'
/// names.
const REFUSED: [&str; 9] = [
    "the user's file, read",
    "the user's folder, listed",
    "the temporary folder, written",
    "the folder of the profile, written",
    "a folder of the users, written at low integrity",
    "the executable, written",
    "a child process",
    "more memory than a renderer may have",
    "the desktop's global state, changed",
];

/// What it must allow one.
const FONTS: &str = "the system's fonts, read";
/// And another: Windows's name of the time zone, for `Intl` (D63).
const ZONE: &str = "the system's time zone, read";

/// A probe's outcome: `refused` when the system denied it access.
fn outcome<T>(result: std::io::Result<T>) -> String {
    match result {
        Ok(_) => "allowed".into(),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => "refused".into(),
        Err(error) => format!("failed ({error})"),
    }
}

/// Makes a new file in `folder`, gone again when closed: a probe the
/// sandbox wrongly allows leaves nothing behind, even where the file,
/// once made, could not be removed.
fn made_in(folder: &Path) -> std::io::Result<()> {
    let path = folder.join(format!("silver-sandbox-probe-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // GENERIC_WRITE and DELETE, and FILE_FLAG_DELETE_ON_CLOSE.
        options
            .access_mode(0x4000_0000 | 0x0001_0000)
            .custom_flags(0x0400_0000);
    }
    options.open(&path)?;
    #[cfg(not(windows))]
    std::fs::remove_file(path)?;
    Ok(())
}

/// What a renderer may do where it runs (M34.3, D2): each probe by its
/// name, with `refused`, `allowed`, or how it failed otherwise. `file` is
/// a file of the user's the browser made for the probes.
fn probe(file: &Path) -> Vec<(&'static str, String)> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();
    // The local application data, on Windows, where the profile lives.
    let profile = crate::platform::profile_directory()
        .and_then(|profile| profile.ancestors().nth(2).map(Path::to_path_buf))
        .unwrap_or_default();
    let users = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from("C:\\ProgramData"), PathBuf::from);
    let executable = std::env::current_exe().unwrap_or_default();
    let child = match std::process::Command::new(&executable)
        .args(["--renderer", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let _ = child.kill();
            let _ = child.wait();
            "allowed".to_owned()
        }
        Err(error) => format!("refused ({error})"),
    };
    let more = usize::try_from(MAX_RENDERER_MEMORY + (512 << 20)).unwrap_or(usize::MAX);
    let memory = match Vec::<u8>::new().try_reserve_exact(more) {
        Ok(()) => "allowed".to_owned(),
        Err(_) => "refused".to_owned(),
    };
    let fonts = match engine::Engine::new() {
        Ok(_) => "allowed".to_owned(),
        Err(error) => format!("failed ({error})"),
    };
    // Windows names the zone to a renderer as to the browser (D63); none
    // elsewhere, where the zone comes from `TZ` or `/etc/localtime`.
    let zone = match crate::platform::time_zone() {
        Some(_) => "allowed".to_owned(),
        None if cfg!(windows) => "failed".to_owned(),
        None => "allowed".to_owned(),
    };
    vec![
        (REFUSED[0], outcome(std::fs::read(file))),
        (REFUSED[1], outcome(std::fs::read_dir(&home))),
        (REFUSED[2], outcome(made_in(&std::env::temp_dir()))),
        (REFUSED[3], outcome(made_in(&profile))),
        (REFUSED[4], outcome(made_in(&users))),
        (
            REFUSED[5],
            outcome(std::fs::OpenOptions::new().write(true).open(&executable)),
        ),
        (REFUSED[6], child),
        (REFUSED[7], memory),
        (
            REFUSED[8],
            if crate::platform::desktop_closed() {
                "refused (by its job)".to_owned()
            } else {
                "allowed".to_owned()
            },
        ),
        (FONTS, fonts),
        (ZONE, zone),
    ]
}

/// Waits for renderer `number`'s end on `events`, and its exit code.
fn ended(
    renderer: &Renderer,
    events: &mpsc::Receiver<(u32, Event)>,
) -> Result<(Gone, i64), String> {
    let number = renderer.number();
    let gone = loop {
        match events.recv_timeout(WAIT) {
            Ok((_, Event::Gone(why))) => break why,
            Ok(_) => {}
            Err(_) => return Err(format!("renderer {number} did not end")),
        }
    };
    let began = Instant::now();
    while began.elapsed() < WAIT {
        if let Some(code) = renderer.exit_code() {
            return Ok((gone, code));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!("renderer {number}'s process did not end"))
}

/// Starts a renderer and ends it when told, then another and kills it;
/// prints what each did and returns 0 when both did as they should. With
/// `orphan`, starts one, prints its process's number and exits at once,
/// without ending it: its job object must. With `page`, shows
/// `about:silver` in a tab of a renderer and says what it drew. With
/// `sandbox`, runs the sandbox's probes in a renderer and says what
/// became of each. With `crash`, crashes a renderer by a panic and
/// another by a fault and says what the browser kept of each. With
/// `kill`, kills a renderer in the middle of an animation, sees the page
/// say so and come back on a reload (M34.7's acceptance). With `cap` and
/// a port, shows twenty sites of `localhost` at that port one after
/// another and says how many renderers live and what each holds. With
/// `memory`, a port and pages' paths, shows each page of the server at
/// that port in a renderer of its own and says what the renderer holds
/// once it is shown (M35.1, a page class's memory). With `webgl`, M41's
/// acceptance pages through a renderer and the GPU process.
/// `launch` dies at a step of a process's launch (G288). With `codec`
/// and an MP4 file, what a decoder process may do, what it makes of the
/// file, and that no two share a container. With `clipboard`, copies and
/// pastes, away from the user's clipboard. With `codec-page` and MP4
/// files, plays them all in one page to their ends. With `consoles`, from a console:
/// what each role's process can do to it.
pub(crate) fn check(what: Option<&str>) -> i32 {
    let checked = match what {
        Some("orphan") => check_orphan(),
        Some("launch") => check_launch(std::env::args().nth(3), std::env::args().nth(4)),
        Some("page") => check_page(),
        Some("devtools") => check_devtools(),
        Some("sandbox") => check_sandbox(),
        Some("crash") => check_crash(),
        Some("kill") => check_kill(),
        Some("cap") => check_cap(std::env::args().nth(3)),
        Some("memory") => check_memory(std::env::args().nth(3), std::env::args().skip(4).collect()),
        Some("devicememory") => check_device_memory(std::env::args().nth(3)),
        Some("gpu") => check_gpu(),
        Some("webgl") => check_webgl(),
        #[cfg(windows)]
        Some("codec") => check_codec(std::env::args_os().skip(3).collect()),
        #[cfg(all(windows, feature = "codec-faults"))]
        Some("codec-doors") => {
            let mut arguments = std::env::args_os().skip(3);
            let open = arguments.next().unwrap_or_default();
            let clip = PathBuf::from(arguments.next().unwrap_or_default());
            check_codec_doors(open, &clip)
        }
        #[cfg(windows)]
        Some("codec-page") => check_codec_page(std::env::args_os().skip(3).collect()),
        #[cfg(windows)]
        Some("clipboard") => check_clipboard(),
        #[cfg(windows)]
        Some("consoles") => check_consoles(),
        #[cfg(all(windows, target_env = "msvc"))]
        Some("late") => check_late(std::env::args().skip(3)),
        #[cfg(windows)]
        Some("starts") => check_starts(std::env::args_os().skip(3)),
        _ => check_all(),
    };
    match checked {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("silver-browser: {why}");
            1
        }
    }
}

/// Starts the GPU process as the browser does (M41, D38), through the
/// browser's relay, asks it for an adapter as a renderer would, and says
/// what it answered: the adapter's vendor and whether it is the
/// fallback, or that there is none.
fn check_gpu() -> Result<(), String> {
    use engine::gpu::wire::{self, Reply, Request};
    use engine::ipc::{Bytes, Sender, ToBrowser, ToRenderer};
    use engine::service::{GpuRelay, Serve};

    let launcher = ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?;
    let relay = GpuRelay::new(Arc::new(launcher), false);
    let (writer, reader) = engine::ipc::pipe();
    let renderer: Sender<ToRenderer> = Sender::new(writer);
    let batch = wire::requests(&[Request::RequestAdapter {
        call: 1,
        id: 1,
        power: 0,
        fallback: false,
    }]);
    relay
        .serve(
            1,
            ToBrowser::Gpu {
                bytes: Bytes(batch),
            },
            &renderer,
        )
        .map_err(|why| format!("refused: {why}"))?;
    println!(
        "gpu process: {}",
        if relay.running() {
            "running"
        } else {
            "not running"
        }
    );
    let mut heard = std::io::BufReader::new(reader);
    let Ok(Some(ToRenderer::Gpu { bytes })) = engine::ipc::read_message::<ToRenderer>(&mut heard)
    else {
        return Err("no reply".to_owned());
    };
    let replies = wire::read_replies(&bytes.0).map_err(|error| format!("{error}"))?;
    match replies.first() {
        Some(Reply::Adapter {
            adapter: Some(info),
            ..
        }) => println!(
            "adapter: vendor {:?}, fallback {}",
            info.vendor, info.fallback
        ),
        Some(Reply::Adapter { adapter: None, .. }) => {
            println!("adapter: none");
            return Ok(());
        }
        other => return Err(format!("not an adapter: {other:?}")),
    }
    // A device under the GPU process's sandbox, and a buffer written by
    // its queue and read back.
    let batch = wire::requests(&[
        Request::RequestDevice {
            call: 2,
            adapter: 1,
            id: 2,
            features: Vec::new(),
            limits: Vec::new(),
        },
        Request::CreateBuffer {
            device: 2,
            id: 3,
            size: 4,
            usage: 0x1 | 0x8,
            mapped: false,
        },
        Request::WriteBuffer {
            device: 2,
            buffer: 3,
            offset: 0,
            bytes: Bytes(vec![1, 2, 3, 4]),
        },
        Request::MapBuffer {
            call: 3,
            buffer: 3,
            mode: 1,
            offset: 0,
            size: 4,
        },
    ]);
    relay
        .serve(
            1,
            ToBrowser::Gpu {
                bytes: Bytes(batch),
            },
            &renderer,
        )
        .map_err(|why| format!("refused: {why}"))?;
    let Ok(Some(ToRenderer::Gpu { bytes })) = engine::ipc::read_message::<ToRenderer>(&mut heard)
    else {
        return Err("no reply".to_owned());
    };
    let replies = wire::read_replies(&bytes.0).map_err(|error| format!("{error}"))?;
    for reply in replies {
        match reply {
            Reply::Device { result: Ok(_), .. } => println!("device: made"),
            Reply::Device {
                result: Err(why), ..
            } => println!("device: refused ({why})"),
            Reply::MappedBytes { bytes, .. } => println!("buffer: read {:?}", bytes.0),
            Reply::Mapped { error, .. } => println!("mapped: {}", error.unwrap_or("ok".to_owned())),
            other => println!("{other:?}"),
        }
    }
    Ok(())
}

fn check_all() -> Result<(), String> {
    let launcher = ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?;
    let start = |number: u32| {
        let (events, received) = mpsc::channel();
        let began = Instant::now();
        let renderer = Renderer::start(&launcher, number, events, Arc::new(|| {}), None)
            .map_err(|error| format!("renderer {number} did not start: {error}"))?;
        if !renderer.wait_ready(HELLO_TIMEOUT + Duration::from_secs(1)) {
            // Its code once it has ended, as the system says it: a status
            // in hexadecimal on Windows.
            let code = (0..50).find_map(|_| {
                let code = renderer.exit_code();
                if code.is_none() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                code
            });
            return Err(format!(
                "renderer {number} did not answer: {:?}, exit code {:?}",
                renderer.gone(),
                code.map(|code| format!("{code} ({:#x})", code as u32))
            ));
        }
        println!(
            "renderer {number}: process {}, ready in {} ms",
            renderer.process_id(),
            began.elapsed().as_millis()
        );
        Ok((renderer, received))
    };

    let (first, events) = start(1)?;
    first.shutdown();
    let (gone, code) = ended(&first, &events)?;
    println!("renderer 1: {gone:?}, exit code {code}");
    if code != 0 {
        return Err(format!("renderer 1 ended with {code}"));
    }

    let (second, events) = start(2)?;
    second.bad_message("the check's");
    let (gone, code) = ended(&second, &events)?;
    println!("renderer 2: {gone:?}, exit code {code}");
    if code == 0 {
        return Err("renderer 2 was not killed".into());
    }
    Ok(())
}

fn check_orphan() -> Result<(), String> {
    let launcher = ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?;
    let (events, _received) = mpsc::channel();
    let renderer = Renderer::start(&launcher, 3, events, Arc::new(|| {}), None)
        .map_err(|error| format!("renderer 3 did not start: {error}"))?;
    if !renderer.wait_ready(HELLO_TIMEOUT + Duration::from_secs(1)) {
        return Err("renderer 3 did not answer".into());
    }
    // With when it was made: what tells it from a later process given
    // its number, which a busy machine soon gives again.
    let id = renderer.process_id();
    let made = crate::platform::process_made(id).unwrap_or(0);
    println!("renderer 3: process {id} made {made}");
    // No destructor runs: only the operating system ends the renderer.
    std::process::exit(0);
}

fn check_sandbox() -> Result<(), String> {
    let file = std::env::temp_dir().join(format!("silver-sandbox-file-{}", std::process::id()));
    std::fs::write(&file, "the user's").map_err(|error| format!("no file: {error}"))?;
    let said = probed(&file);
    let _ = std::fs::remove_file(&file);
    let said = said?;
    print!("{said}");
    let said_of = |probe: &str| {
        said.lines()
            .find_map(|line| line.strip_prefix(probe)?.strip_prefix(": "))
            .unwrap_or("not said")
            .to_owned()
    };
    for probe in REFUSED {
        if !said_of(probe).starts_with("refused") {
            return Err(format!("{probe}: {}", said_of(probe)));
        }
    }
    for probe in [FONTS, ZONE] {
        if said_of(probe) != "allowed" {
            return Err(format!("{probe}: {}", said_of(probe)));
        }
    }
    Ok(())
}

/// Copies and pastes as the window does, on a clipboard apart from the
/// user's, which is neither read nor changed. Windows may keep that one,
/// and what it holds, from check to check.
#[cfg(windows)]
fn check_clipboard() -> Result<(), String> {
    use crate::session::Clipboard;

    crate::platform::own_clipboard()
        .map_err(|error| format!("no clipboard of its own: {error}"))?;
    let copied = format!(
        "copied by {} \u{e9}\u{4e2d}\u{1f600}\r\nand pasted",
        std::process::id()
    );
    let mut clipboard = crate::SystemClipboard::default();
    clipboard.set(&copied)?;
    let pasted = clipboard.get()?;
    clipboard.set("")?;
    if pasted != copied {
        return Err(format!("copied {copied:?}, pasted {pasted:?}"));
    }
    Ok(())
}

/// Says where each DLL of `names` is loaded from when it is first called.
#[cfg(all(windows, target_env = "msvc"))]
fn check_late(names: impl Iterator<Item = String>) -> Result<(), String> {
    for name in names {
        match crate::platform::late::loaded_from(&name) {
            Some(path) => println!("{name}: {}", path.display()),
            None => println!("{name}: never called"),
        }
    }
    Ok(())
}

/// Says which program opens a download, and starts another as that one is:
/// the file and the arguments of `line`.
#[cfg(windows)]
fn check_starts(mut line: impl Iterator<Item = std::ffi::OsString>) -> Result<(), String> {
    let opens = crate::platform::opening(Path::new("C:\\a file"), false);
    println!("opens with {}", opens.get_program().to_string_lossy());
    let program = line.next().ok_or("starts takes a program")?;
    let status = std::process::Command::new(program).args(line).status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("it ended with {status}")),
        Err(error) => Err(format!("it did not start: {error}")),
    }
}

/// The decoder process, in containers of the check's own, which it
/// removes whatever came of it. `--fault` is [`check_codec_page`]'s: then
/// the clips are only opened again and again, which is to fail.
#[cfg(windows)]
fn check_codec(mut arguments: Vec<OsString>) -> Result<(), String> {
    let names = format!("SilverBrowser.Check.{}", std::process::id());
    let fault = taken_fault(&mut arguments);
    let clips: Vec<PathBuf> = arguments.into_iter().map(PathBuf::from).collect();
    let checked = if fault.is_empty() {
        codec_refused(&names)
            .and_then(|()| {
                clips
                    .iter()
                    .try_for_each(|clip| codec_decodes(&names, clip))
            })
            .and_then(|()| codec_reopens(&names, &[], &clips))
            .and_then(|()| codecs_apart(&names))
    } else {
        codec_reopens(&names, &fault, &clips)
    };
    let left = crate::platform::forget_containers(&names);
    checked?;
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!("containers left: {left:?}"))
    }
}

/// The browser's processes, its decoders in containers of the check's own
/// and with arguments of their own.
#[cfg(windows)]
struct PageLauncher {
    browser: ProcessLauncher,
    decoders: ProcessLauncher,
}

#[cfg(windows)]
impl Launcher for PageLauncher {
    fn launch(&self, number: u32) -> std::io::Result<engine::service::Launched> {
        self.browser.launch(number)
    }

    fn launch_gpu(&self) -> std::io::Result<engine::service::Launched> {
        self.browser.launch_gpu()
    }

    fn launch_codec(&self) -> std::io::Result<engine::service::Launched> {
        println!("a decoder starts");
        self.decoders.launch_codec()
    }
}

/// The kind and the packet after a `--fault` that begins `arguments`,
/// taken out of them.
#[cfg(windows)]
fn taken_fault(arguments: &mut Vec<OsString>) -> Vec<OsString> {
    if arguments.first().is_some_and(|first| first == "--fault") {
        arguments.drain(..arguments.len().min(3)).skip(1).collect()
    } else {
        Vec::new()
    }
}

/// What makes a decoder process fail as `fault` says, none for none.
#[cfg(all(windows, feature = "codec-faults"))]
fn fault_arguments(fault: &[OsString], clips: &[PathBuf]) -> Result<Vec<OsString>, String> {
    codec_faults::arguments(fault, clips)
}

#[cfg(all(windows, not(feature = "codec-faults")))]
fn fault_arguments(fault: &[OsString], _: &[PathBuf]) -> Result<Vec<OsString>, String> {
    if fault.is_empty() {
        Ok(Vec::new())
    } else {
        Err("a build with no faults".to_owned())
    }
}

/// The same, and that its calls are timed ([`codec_timed`]).
#[cfg(windows)]
fn timed_arguments(fault: &[OsString], clips: &[PathBuf]) -> Result<Vec<OsString>, String> {
    let mut arguments = fault_arguments(fault, clips)?;
    arguments.push(codec_timed::ARGUMENT.into());
    Ok(arguments)
}

/// Plays MP4 files in one page, each from its start to its end, and says
/// what each came to: `ended`, or its error's code; and how long its first
/// picture took, the first and once more with its decoder running. After
/// `--fault <kind> <packet>`, in a build that has it, the decoder fails at
/// that picture of the last file (`codec_faults`).
#[cfg(windows)]
fn check_codec_page(mut arguments: Vec<OsString>) -> Result<(), String> {
    let names = format!("SilverBrowser.Decoder.Page{}.", std::process::id());
    let fault = taken_fault(&mut arguments);
    let clips: Vec<PathBuf> = arguments.into_iter().map(PathBuf::from).collect();
    let page = std::env::temp_dir().join(format!("silver-codec-{}.html", std::process::id()));
    let played = codec_page(&names, &fault, &clips, &page);
    let _ = std::fs::remove_file(&page);
    // The decoders' processes are gone a moment after the tab.
    let left = (0..50).find_map(|_| {
        let left = crate::platform::forget_containers(&names);
        if left.is_empty() {
            return Some(());
        }
        std::thread::sleep(Duration::from_millis(100));
        None
    });
    played?;
    left.ok_or_else(|| "containers left".to_owned())
}

#[cfg(windows)]
fn codec_page(
    names: &str,
    fault: &[OsString],
    clips: &[PathBuf],
    page: &Path,
) -> Result<(), String> {
    const SIZE: (u32, u32) = (400, 300);
    let decoders = codec_launcher(names)?.with_arguments(timed_arguments(fault, clips)?);
    let mut videos = String::new();
    for clip in clips {
        let url = Url::from_file_path(clip).ok_or("no URL for a clip")?;
        videos.push_str(&format!("<video muted src=\"{url}\"></video>\n"));
    }
    std::fs::write(
        page,
        format!("<!DOCTYPE html>\n{videos}<script>{CODEC_PAGE}</script>"),
    )
    .map_err(|error| format!("no page: {error}"))?;
    let launcher = Arc::new(PageLauncher {
        browser: ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?,
        decoders,
    });
    let fonts = engine::Engine::new()
        .map_err(|error| format!("no fonts: {error}"))?
        .fonts()
        .clone();
    let context = engine::Context::new();
    context.use_codecs();
    let mut tab = RemoteTab::in_context(launcher, fonts, &context);
    tab.set_scripting(true);
    tab.set_viewport(SIZE.0, SIZE.1);
    let began = Instant::now();
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    tab.navigate(Url::from_file_path(page).ok_or("no URL for the page")?);
    let mut lines: Vec<String> = Vec::new();
    let mut renderers = Vec::new();
    while began.elapsed() < Duration::from_secs(120) && lines.iter().all(|line| line != "done") {
        tab.poll_network();
        tab.run_tasks();
        if tab.needs_frame() {
            tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(began.elapsed()));
        }
        for entry in tab.take_console() {
            println!("page: {}", entry.text);
            lines.push(entry.text);
        }
        if let Some(renderer) = tab.renderer_process()
            && !renderers.contains(&renderer)
        {
            renderers.push(renderer);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("the page's renderers: {}", renderers.len());
    if lines.iter().any(|line| line == "done") {
        Ok(())
    } else {
        Err(format!("it did not end: {:?}", tab.load_state()))
    }
}

/// What a page of the check does: each video plays to its end or its
/// error, then the first is loaded once more.
#[cfg(windows)]
const CODEC_PAGE: &str = r#"
const says = (what) => console.log(what);
const type = 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"';
const all = [...document.querySelectorAll('video')];
says(`canPlayType: ${all[0].canPlayType(type)}`);
const first = (video) => new Promise((done) => {
  const from = performance.now();
  video.addEventListener('loadeddata', () => done(performance.now() - from), {once: true});
});
const plays = (video, at) => new Promise((done) => {
  first(video).then((took) => says(`video ${at}: first picture in ${took.toFixed()} ms`));
  let last = 0;
  video.ontimeupdate = () => {
    if (video.currentTime < last) says(`video ${at}: back from ${last} to ${video.currentTime}`);
    last = video.currentTime;
  };
  const ends = (how) => { says(`video ${at}: ${how} at ${video.currentTime.toFixed(1)} s`); done(); };
  video.onended = () => ends('ended');
  video.onerror = () => ends(`error ${video.error.code}`);
  video.play().catch((e) => says(`video ${at}: play: ${e.name}`));
});
(async () => {
  await Promise.all(all.map(plays));
  const took = first(all[0]);
  all[0].onerror = null;
  all[0].load();
  says(`once more: first picture in ${(await took).toFixed()} ms`);
  says('done');
})();
"#;

/// A decoder that fails where it is told, for the tests of what becomes
/// of the page (docs/design/video.md): a build's that asks for it, never
/// the shipped one, in whose bytes the gate looks for what it says.
#[cfg(all(windows, feature = "codec-faults"))]
mod codec_faults {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use engine::codec::process::{Decoder, Failed, Output, System};
    use engine::codec::wire::Codec;
    use media::{Demuxer, Hint};

    /// The decoder process's own argument, then a kind and a size.
    const ARGUMENT: &str = "--codec-fault";

    #[derive(Clone, Copy)]
    enum Kind {
        /// It ends without a word, faults, waits for ever, works for
        /// ever, or takes longer than any call may.
        Exit,
        Fault,
        Hang,
        Spin,
        Slow,
    }

    fn kind(name: &str) -> Option<Kind> {
        Some(match name {
            "exit" => Kind::Exit,
            "fault" => Kind::Fault,
            "hang" => Kind::Hang,
            "spin" => Kind::Spin,
            "slow" => Kind::Slow,
            _ => return None,
        })
    }

    /// The arguments of a decoder process that fails as `fault`, a kind and
    /// a number, says: at that picture of the last of `clips`, told by its
    /// size, which no other packet of any may have.
    pub(super) fn arguments(
        fault: &[OsString],
        clips: &[PathBuf],
    ) -> Result<Vec<OsString>, String> {
        let [name, at] = fault else {
            return Ok(Vec::new());
        };
        let at: usize = at.to_str().and_then(|at| at.parse().ok()).ok_or("where?")?;
        name.to_str().and_then(kind).ok_or("what fault?")?;
        let mut sizes = Vec::new();
        let mut last = Vec::new();
        for clip in clips {
            last.clear();
            let bytes = std::fs::read(clip).map_err(|error| format!("no clip: {error}"))?;
            let mut demuxer = Demuxer::open(Box::new(media::Bytes::new(bytes)), &Hint::default())
                .map_err(|error| format!("not demuxed: {error:?}"))?;
            let pictures = demuxer
                .tracks()
                .iter()
                .find(|t| t.is_picture())
                .map(|t| t.id);
            while let Ok(Some(packet)) = demuxer.next_packet() {
                sizes.push(packet.data.len());
                if Some(packet.track) == pictures {
                    last.push(packet.data.len());
                }
            }
        }
        // From there on, the first of a size of its own.
        let alone = |size: &&usize| sizes.iter().filter(|s| s == size).count() == 1;
        let size = last.iter().skip(at).find(alone).ok_or("no such picture")?;
        Ok(vec![ARGUMENT.into(), name.clone(), size.to_string().into()])
    }

    pub(super) struct Faulty<S> {
        system: S,
        fault: Option<(Kind, usize)>,
    }

    impl<S> Faulty<S> {
        pub(super) fn of(system: S, arguments: &[OsString]) -> Faulty<S> {
            let fault = match arguments {
                [first, name, size, ..] if first == ARGUMENT => name
                    .to_str()
                    .and_then(kind)
                    .zip(size.to_str().and_then(|size| size.parse().ok())),
                _ => None,
            };
            if fault.is_some() {
                eprintln!("this decoder fails where it is told");
            }
            Faulty { system, fault }
        }
    }

    impl<S: System> System for Faulty<S> {
        type Decoder = FaultyDecoder<S::Decoder>;

        fn open(&mut self, codec: Codec, setup: &[u8]) -> Result<Self::Decoder, Failed> {
            Ok(FaultyDecoder {
                decoder: self.system.open(codec, setup)?,
                fault: self.fault,
            })
        }
    }

    pub(super) struct FaultyDecoder<D> {
        decoder: D,
        fault: Option<(Kind, usize)>,
    }

    impl<D: Decoder> Decoder for FaultyDecoder<D> {
        fn put(&mut self, time: i64, key: bool, data: &[u8]) -> Result<bool, Failed> {
            match self.fault {
                Some((kind, size)) if size == data.len() => match kind {
                    Kind::Exit => std::process::exit(3),
                    Kind::Fault => crate::platform::fault(),
                    Kind::Hang => loop {
                        std::thread::park();
                    },
                    Kind::Spin => loop {
                        std::hint::spin_loop();
                    },
                    Kind::Slow => {
                        std::thread::sleep(engine::codec::relay::HANG);
                        self.decoder.put(time, key, data)
                    }
                },
                _ => self.decoder.put(time, key, data),
            }
        }

        fn take(&mut self) -> Result<Option<Output>, Failed> {
            self.decoder.take()
        }

        fn end(&mut self) -> Result<(), Failed> {
            self.decoder.end()
        }

        fn flush(&mut self) -> Result<(), Failed> {
            self.decoder.flush()
        }
    }
}

/// The calls of the system's decoders, timed, for the check: which one
/// waits differs between Windows' versions.
#[cfg(windows)]
mod codec_timed {
    use std::ffi::OsString;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use engine::codec::process::{Decoder, Failed, Output, System};
    use engine::codec::wire::Codec;

    /// The decoder process's argument that asks for it.
    pub(super) const ARGUMENT: &str = "--timed-calls";
    /// Its exit code where a call took [`LIMIT`].
    pub(super) const SLOW: i32 = 4;
    pub(super) const SLOW_CODE: i64 = SLOW as i64;
    /// As long as the browser waits for one that does nothing.
    const LIMIT: Duration = engine::codec::relay::HANG;
    /// A packet's call is said from here on; the others always are.
    const LONG: Duration = Duration::from_millis(50);

    #[derive(Clone)]
    pub(super) struct Clock {
        began: Instant,
        limit: Duration,
        state: Arc<Mutex<State>>,
    }

    #[derive(Default)]
    struct State {
        /// The call under way, and since when.
        call: Option<(String, Instant)>,
        slow: bool,
    }

    /// The clock `arguments` ask for, and a thread that names a call which
    /// does not come back.
    pub(super) fn clock(arguments: &[OsString]) -> Option<Clock> {
        if !arguments.iter().any(|argument| argument == ARGUMENT) {
            return None;
        }
        let clock = Clock::new(LIMIT);
        let watched = clock.clone();
        std::thread::spawn(move || {
            let mut said = None;
            loop {
                std::thread::sleep(Duration::from_millis(200));
                if let Some((what, since)) = watched.overdue()
                    && said != Some(since)
                {
                    said = Some(since);
                    eprintln!("{what} is not back after {:?}", watched.limit);
                }
            }
        });
        Some(clock)
    }

    impl Clock {
        pub(super) fn new(limit: Duration) -> Clock {
            Clock {
                began: Instant::now(),
                limit,
                state: Arc::default(),
            }
        }

        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// The call that is past the limit.
        pub(super) fn overdue(&self) -> Option<(String, Instant)> {
            let call = self.state().call.clone();
            call.filter(|(_, since)| since.elapsed() >= self.limit)
        }

        /// Whether any call took the limit.
        pub(super) fn slow(&self) -> bool {
            self.state().slow
        }

        /// What `does` gives; what it took is said if it took `long`.
        pub(super) fn time<T>(&self, what: &str, long: Duration, does: impl FnOnce() -> T) -> T {
            let since = Instant::now();
            self.state().call = Some((what.to_owned(), since));
            let came = does();
            let took = since.elapsed();
            let mut state = self.state();
            state.call = None;
            state.slow |= took >= self.limit;
            drop(state);
            if took >= long {
                let at = (since - self.began).as_secs_f64();
                eprintln!("{at:>8.3} s, {what}: {:.1} ms", took.as_secs_f64() * 1e3);
            }
            came
        }
    }

    pub(super) struct Timed<S> {
        system: S,
        clock: Clock,
        opened: u32,
    }

    impl<S> Timed<S> {
        pub(super) fn of(system: S, clock: Clock) -> Timed<S> {
            Timed {
                system,
                clock,
                opened: 0,
            }
        }
    }

    impl<S: System> System for Timed<S> {
        type Decoder = TimedDecoder<S::Decoder>;

        fn open(&mut self, codec: Codec, setup: &[u8]) -> Result<Self::Decoder, Failed> {
            self.opened += 1;
            let name = format!("{codec:?} {}", self.opened);
            let what = format!("{name} opened");
            let opens = || self.system.open(codec, setup);
            Ok(TimedDecoder {
                decoder: Some(self.clock.time(&what, Duration::ZERO, opens)?),
                clock: self.clock.clone(),
                name,
            })
        }
    }

    pub(super) struct TimedDecoder<D> {
        /// There until it is released.
        decoder: Option<D>,
        clock: Clock,
        name: String,
    }

    impl<D: Decoder> TimedDecoder<D> {
        fn time<T>(
            &mut self,
            what: &str,
            long: Duration,
            does: impl FnOnce(&mut D) -> Result<T, Failed>,
        ) -> Result<T, Failed> {
            let decoder = self.decoder.as_mut().ok_or(Failed)?;
            let what = format!("{} {what}", self.name);
            self.clock.time(&what, long, || does(decoder))
        }
    }

    impl<D: Decoder> Decoder for TimedDecoder<D> {
        fn put(&mut self, time: i64, key: bool, data: &[u8]) -> Result<bool, Failed> {
            self.time("given a packet", LONG, |decoder| {
                decoder.put(time, key, data)
            })
        }

        fn take(&mut self) -> Result<Option<Output>, Failed> {
            self.time("asked for output", LONG, D::take)
        }

        fn end(&mut self) -> Result<(), Failed> {
            self.time("told its end", Duration::ZERO, D::end)
        }

        fn flush(&mut self) -> Result<(), Failed> {
            self.time("flushed", Duration::ZERO, D::flush)
        }
    }

    impl<D> Drop for TimedDecoder<D> {
        fn drop(&mut self) {
            let what = format!("{} released", self.name);
            let decoder = self.decoder.take();
            self.clock.time(&what, Duration::ZERO, || drop(decoder));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_call_past_the_limit_is_named_while_it_lasts_and_counted_after() {
            let clock = Clock::new(Duration::ZERO);
            assert!(clock.overdue().is_none() && !clock.slow());
            let named = clock.time("a call", LONG, || clock.overdue());
            assert_eq!(named.map(|(what, _)| what).as_deref(), Some("a call"));
            assert!(clock.overdue().is_none() && clock.slow());
            let clock = Clock::new(Duration::from_secs(3600));
            assert!(clock.time("a call", LONG, || clock.overdue()).is_none());
            assert!(!clock.slow());
        }
    }
}

#[cfg(windows)]
fn codec_launcher(names: &str) -> Result<ProcessLauncher, String> {
    Ok(ProcessLauncher::new()
        .map_err(|error| format!("no executable: {error}"))?
        .with_containers(names))
}

#[cfg(windows)]
fn codec_refused(names: &str) -> Result<(), String> {
    let folder = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Packages")
        .join(format!("{names}.1"))
        .join("AC");
    let network = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("no port: {error}"))?;
    let port = network
        .local_addr()
        .map_err(|error| format!("no port: {error}"))?
        .port();
    let file = std::env::temp_dir().join(format!("silver-codec-file-{}", std::process::id()));
    std::fs::write(&file, "the user's").map_err(|error| format!("no file: {error}"))?;
    let said = codec_launcher(names).and_then(|launcher| {
        let launched = launcher
            .with_arguments(vec![
                "--probe".into(),
                file.clone().into(),
                port.to_string().into(),
                folder.clone().into(),
            ])
            .launch_codec()
            .map_err(|error| format!("a decoder did not start: {error}"))?;
        said_by(launched)
    });
    let _ = std::fs::remove_file(&file);
    let said = said?;
    print!("{said}");
    if !folder.is_dir() {
        return Err(format!("no such folder: {}", folder.display()));
    }
    let refused = said
        .lines()
        .filter(|line| line.ends_with(": refused"))
        .count();
    if refused != CODEC_PROBES || said.lines().count() != CODEC_PROBES {
        return Err(format!("{refused} of {CODEC_PROBES} probes refused"));
    }
    Ok(())
}

/// How many things a decoder process is refused.
#[cfg(windows)]
const CODEC_PROBES: usize = 15;

/// All a process says until it ends, and what it says of what went wrong.
#[cfg(windows)]
fn said_by(launched: engine::service::Launched) -> Result<String, String> {
    let (sender, received) = mpsc::channel();
    let (mut from, log) = (launched.from_renderer, launched.log);
    std::thread::spawn(move || {
        let mut said = String::new();
        let _ = from.read_to_string(&mut said);
        if let Some(mut log) = log {
            let _ = log.read_to_string(&mut said);
        }
        let _ = sender.send(said);
    });
    let said = received
        .recv_timeout(WAIT)
        .map_err(|_| "the probes did not end".to_owned());
    drop((launched.to_renderer, launched.process));
    said
}

/// A decoder process that is ready, held to the rules by the check.
#[cfg(windows)]
struct Codecs {
    to: engine::ipc::Sender<engine::codec::wire::ToCodec>,
    said: mpsc::Receiver<engine::codec::wire::FromCodec>,
    rules: engine::codec::streams::Streams,
    process: Box<dyn engine::service::RendererProcess>,
}

#[cfg(windows)]
impl Codecs {
    fn start(names: &str) -> Result<Codecs, String> {
        Codecs::start_by(&codec_launcher(names)?)
    }

    fn start_by(launcher: &ProcessLauncher) -> Result<Codecs, String> {
        let launched = launcher
            .launch_codec()
            .map_err(|error| format!("a decoder did not start: {error}"))?;
        let (sender, said) = mpsc::channel();
        let mut from = launched.from_renderer;
        std::thread::spawn(move || {
            while let Ok(Some(message)) = engine::ipc::read_message(&mut from) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        if let Some(mut log) = launched.log {
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut log, &mut std::io::stderr());
            });
        }
        let mut codecs = Codecs {
            to: engine::ipc::Sender::new(launched.to_renderer),
            said,
            rules: engine::codec::streams::Streams::new(),
            process: launched.process,
        };
        codecs.hears()?;
        Ok(codecs)
    }

    fn says(&mut self, message: &engine::codec::wire::ToCodec) -> Result<(), String> {
        self.rules
            .sent(message)
            .map_err(|breach| breach.to_string())?;
        self.to
            .send(message)
            .map_err(|_| "the decoder is gone".to_owned())
    }

    fn hears(&mut self) -> Result<engine::codec::wire::FromCodec, String> {
        let message = self
            .said
            .recv_timeout(WAIT)
            .map_err(|_| "the decoder says nothing".to_owned())?;
        self.rules
            .received(&message)
            .map_err(|breach| breach.to_string())?;
        Ok(message)
    }

    /// As much of `waiting` as `stream` takes now, and its end after them.
    fn feeds(
        &mut self,
        stream: u32,
        waiting: &mut std::collections::VecDeque<engine::codec::wire::ToCodec>,
        ended: &mut bool,
    ) -> Result<(), String> {
        use engine::codec::wire::ToCodec;
        while let Some(ToCodec::Packet { data, .. }) = waiting.front()
            && self.rules.takes_packet(stream, data.0.len())
            && let Some(packet) = waiting.pop_front()
        {
            self.says(&packet)?;
        }
        if waiting.is_empty() && !std::mem::replace(ended, true) {
            self.says(&ToCodec::Drain { stream })?;
        }
        Ok(())
    }

    /// All of `track` as the open `stream`, to its end: how many outputs
    /// came.
    fn plays(&mut self, stream: u32, track: &Track) -> Result<usize, String> {
        use engine::codec::wire::{FromCodec, ToCodec};
        let (mut waiting, mut ended, mut outputs) = (track.sent(stream), false, 0);
        loop {
            self.feeds(stream, &mut waiting, &mut ended)?;
            match self.hears()? {
                FromCodec::Picture { .. } | FromCodec::Sound { .. } => {
                    outputs += 1;
                    self.says(&ToCodec::Used { stream })?;
                }
                FromCodec::Drained { .. } => return Ok(outputs),
                FromCodec::Failed { .. } => return Err(format!("{:?} failed", track.codec)),
                _ => {}
            }
        }
    }

    /// Lets it go: its exit code, which it gives by itself.
    fn ends(self) -> Result<i64, String> {
        self.ends_in(WAIT)
    }

    fn ends_in(mut self, limit: Duration) -> Result<i64, String> {
        self.to.close();
        let began = Instant::now();
        while began.elapsed() < limit {
            if let Some(code) = self.process.exit_code() {
                return Ok(code);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err("the decoder did not end".to_owned())
    }
}

/// A clip's track, as a decoder process is given it.
#[cfg(windows)]
struct Track {
    codec: engine::codec::wire::Codec,
    setup: Vec<u8>,
    packets: Vec<media::Packet>,
}

#[cfg(windows)]
impl Track {
    /// What opens it as `stream`.
    fn open(&self, stream: u32) -> engine::codec::wire::ToCodec {
        engine::codec::wire::ToCodec::Open {
            stream,
            codec: self.codec,
            setup: engine::ipc::Bytes(self.setup.clone()),
        }
    }

    /// Its packets, as `stream`'s.
    fn sent(&self, stream: u32) -> std::collections::VecDeque<engine::codec::wire::ToCodec> {
        let message =
            |(at, packet): (usize, &media::Packet)| engine::codec::wire::ToCodec::Packet {
                stream,
                time: (packet.time * 1e7).round() as i64,
                key: at == 0,
                data: engine::ipc::Bytes(packet.data.clone()),
            };
        self.packets.iter().enumerate().map(message).collect()
    }
}

#[cfg(windows)]
fn codec_tracks(clip: &Path) -> Result<Vec<Track>, String> {
    use engine::codec::wire::Codec;
    use media::{Demuxer, Hint, TrackKind};

    let bytes = std::fs::read(clip).map_err(|error| format!("{}: {error}", clip.display()))?;
    let mut demuxer = Demuxer::open(Box::new(media::Bytes::new(bytes)), &Hint::default())
        .map_err(|error| format!("not demuxed: {error:?}"))?;
    let mut tracks: Vec<(u32, Track)> = demuxer
        .tracks()
        .iter()
        .map(|track| {
            let (codec, setup) = match &track.kind {
                TrackKind::Picture { setup, .. } => (Codec::H264, setup.clone()),
                TrackKind::Sound { setup, .. } => (Codec::Aac, setup.clone()),
            };
            let packets = Vec::new();
            (
                track.id,
                Track {
                    codec,
                    setup,
                    packets,
                },
            )
        })
        .collect();
    while let Some(packet) = demuxer
        .next_packet()
        .map_err(|error| format!("not demuxed: {error:?}"))?
    {
        if let Some((_, track)) = tracks.iter_mut().find(|(id, _)| *id == packet.track) {
            track.packets.push(packet);
        }
    }
    Ok(tracks.into_iter().map(|(_, track)| track).collect())
}

/// Where a decoder's time goes: a clip decoded to its end and let go of in
/// a process with one door left open, as `open` (`--left-open=<door>`)
/// says. Its calls are timed in the log.
#[cfg(all(windows, feature = "codec-faults"))]
fn check_codec_doors(open: OsString, clip: &Path) -> Result<(), String> {
    use engine::codec::wire::{FromCodec, ToCodec};
    let names = format!("SilverBrowser.Doors.{}", std::process::id());
    let tracks = codec_tracks(clip)?;
    let arguments = vec![codec_timed::ARGUMENT.into(), open.clone()];
    let mut codecs = Codecs::start_by(&codec_launcher(&names)?.with_arguments(arguments))?;
    let ran = (|| {
        for (stream, track) in (1..).zip(&tracks) {
            codecs.says(&track.open(stream))?;
            let FromCodec::Opened { .. } = codecs.hears()? else {
                return Err(format!("{:?} did not open", track.codec));
            };
            let began = Instant::now();
            let outputs = codecs.plays(stream, track)?;
            let took = began.elapsed().as_secs_f64() * 1e3;
            let each = took / outputs.max(1) as f64;
            println!(
                "{:?}: {outputs} outputs in {took:.0} ms, {each:.2} ms each",
                track.codec
            );
        }
        let began = Instant::now();
        for (stream, _) in (1..).zip(&tracks) {
            codecs.says(&ToCodec::Close { stream })?;
        }
        // Slow to let go of is what is looked for: 12 to 14 s were seen.
        let code = codecs.ends_in(Duration::from_secs(30))?;
        let took = began.elapsed().as_secs_f64() * 1e3;
        println!("let go of and ended in {took:.0} ms, exit code {code}");
        // What such a process is refused, and what not; then what Windows
        // answers another one, its doors closed as the timed one's.
        if let Err(why) = codec_refused(&names) {
            println!("{why}");
        }
        let asked = codec_launcher(&names)?
            .with_arguments(vec!["--ask".into(), open])
            .launch_codec()
            .map_err(|error| format!("a decoder did not start: {error}"))?;
        print!("{}", said_by(asked)?);
        Ok(())
    })();
    crate::platform::forget_containers(&names);
    ran
}

/// Clips decoded to their ends in one process, then the first anew while
/// the second's decoders are there, then alone, and once more after a
/// flush, as a page does that plays a video again. Every call of the
/// system's decoders is timed ([`codec_timed`]).
#[cfg(windows)]
fn codec_reopens(names: &str, fault: &[OsString], clips: &[PathBuf]) -> Result<(), String> {
    use engine::codec::wire::{FromCodec, ToCodec};

    let tracks: Vec<Vec<Track>> = clips
        .iter()
        .map(|clip| codec_tracks(clip))
        .collect::<Result<_, _>>()?;
    let [first, others @ ..] = &tracks[..] else {
        return Ok(());
    };
    let launcher = codec_launcher(names)?.with_arguments(timed_arguments(fault, clips)?);
    let mut codecs = Codecs::start_by(&launcher)?;
    let mut last = 0;
    let mut open = |codecs: &mut Codecs, tracks: &mut dyn Iterator<Item = &Track>| {
        let mut streams = Vec::new();
        for track in tracks {
            last += 1;
            codecs.says(&track.open(last))?;
            streams.push(last);
        }
        for stream in &streams {
            match codecs.hears()? {
                FromCodec::Opened { stream: opened } if opened == *stream => {}
                said => return Err(format!("opening stream {stream}: {said:?}")),
            }
        }
        Ok(streams)
    };
    let close = |codecs: &mut Codecs, streams: &[u32]| {
        let mut streams = streams.iter();
        streams.try_for_each(|stream| codecs.says(&ToCodec::Close { stream: *stream }))
    };
    let plays = |codecs: &mut Codecs, what: &str, streams: &[u32], tracks: &[&Track]| {
        let began = Instant::now();
        let mut outputs = 0;
        for (stream, track) in streams.iter().zip(tracks) {
            outputs += codecs.plays(*stream, track)?;
        }
        let took = began.elapsed().as_millis();
        println!("{what}: {outputs} outputs in {took} ms");
        Ok::<(), String>(())
    };

    let firsts: Vec<&Track> = first.iter().collect();
    let theirs: Vec<&Track> = others.iter().flatten().collect();
    let one = open(&mut codecs, &mut first.iter())?;
    let two = open(&mut codecs, &mut others.iter().flatten())?;
    plays(&mut codecs, "the first clip", &one, &firsts)?;
    plays(&mut codecs, "the others", &two, &theirs)?;
    close(&mut codecs, &one)?;
    let again = open(&mut codecs, &mut first.iter())?;
    plays(&mut codecs, "the first again, beside them", &again, &firsts)?;
    close(&mut codecs, &two)?;
    close(&mut codecs, &again)?;
    let alone = open(&mut codecs, &mut first.iter())?;
    plays(&mut codecs, "the first again, alone", &alone, &firsts)?;
    for stream in &alone {
        codecs.says(&ToCodec::Flush { stream: *stream })?;
        match codecs.hears()? {
            FromCodec::Flushed { .. } => {}
            said => return Err(format!("flushing stream {stream}: {said:?}")),
        }
    }
    plays(&mut codecs, "the same, flushed", &alone, &firsts)?;
    close(&mut codecs, &alone)?;
    match codecs.ends()? {
        0 => Ok(()),
        codec_timed::SLOW_CODE => Err("a call of the decoders' took too long".to_owned()),
        code => Err(format!("opened again: exit code {code}")),
    }
}

/// Both tracks of `clip` through a decoder process: how many pictures and
/// samples came of how many packets, and the first picture's middle.
#[cfg(windows)]
fn codec_decodes(names: &str, clip: &Path) -> Result<(), String> {
    use engine::codec::streams::samples;
    use engine::codec::wire::{FromCodec, ToCodec};

    let mut codecs = Codecs::start(names)?;
    for (stream, track) in (1..).zip(codec_tracks(clip)?) {
        let codec = track.codec;
        codecs.says(&track.open(stream))?;
        let mut waiting = track.sent(stream);
        let sent = waiting.len();
        let (mut outputs, mut figure, mut ended) = (0, String::new(), false);
        let (mut last, mut frames) = (i64::MIN, 0u32);
        let (mut low, mut rises) = (false, Vec::new());
        loop {
            codecs.feeds(stream, &mut waiting, &mut ended)?;
            let time = match codecs.hears()? {
                FromCodec::Picture {
                    time,
                    width,
                    height,
                    matrix,
                    data,
                    ..
                } => {
                    if outputs == 0 {
                        let (width, height) = (width as usize, height as usize);
                        // The colour in the middle of its upper half, and
                        // of its lower.
                        let at = |row: usize| {
                            let luma = data.0[row * width + width / 2];
                            let chroma = (height + row / 2) * width + width / 4 * 2;
                            (luma, data.0[chroma], data.0[chroma + 1])
                        };
                        figure = format!(
                            "{width}x{height}, {matrix:?}, above {:?}, below {:?}",
                            at(height / 4),
                            at(height * 3 / 4)
                        );
                    }
                    time
                }
                FromCodec::Sound {
                    time,
                    rate,
                    channels,
                    data,
                    ..
                } => {
                    // Its first channel's pitch: how often it rises from
                    // well below nothing to well above, from the first
                    // time to the last. The quiet around a note is noise.
                    for sample in samples(&data.0).chunks(usize::from(channels)) {
                        if low && sample[0] > 0.1 {
                            rises.push(frames);
                        }
                        low = sample[0] < -0.1 || low && sample[0] <= 0.1;
                        frames += 1;
                    }
                    let pitch = match rises[..] {
                        [first, .., last] => {
                            let waves = (rises.len() - 1) as f64;
                            waves * f64::from(rate) / f64::from(last - first)
                        }
                        _ => 0.0,
                    };
                    figure = format!(
                        "{rate} Hz, {channels} channels, {frames} frames, a tone of {pitch:.0} Hz"
                    );
                    time
                }
                FromCodec::Drained { .. } => break,
                FromCodec::Failed { .. } => return Err(format!("{codec:?} failed")),
                _ => continue,
            };
            if time < last {
                return Err(format!("{codec:?}: {time} after {last}"));
            }
            last = time;
            outputs += 1;
            codecs.says(&ToCodec::Used { stream })?;
        }
        println!("{codec:?}: {outputs} of {sent} packets, {figure}");
    }
    let code = codecs.ends()?;
    println!("decoder: exit code {code}");
    if code == 0 {
        Ok(())
    } else {
        Err(format!("exit code {code}"))
    }
}

/// As many decoders as have containers, each in one of its own, which is
/// seen to be lived in until they end; one more is refused, and has one
/// once another ended.
#[cfg(windows)]
fn codecs_apart(names: &str) -> Result<(), String> {
    let mut all = Vec::new();
    for _ in 0..crate::platform::MAX_CONTAINERS {
        all.push(Codecs::start(names)?);
    }
    let more = codec_launcher(names)?.launch_codec();
    match more {
        Err(error) if error.kind() == std::io::ErrorKind::ResourceBusy => {}
        Err(error) => return Err(format!("one too many: {error}")),
        Ok(_) => return Err("one too many was started".to_owned()),
    }
    all.pop().ok_or("none")?.ends()?;
    all.push(Codecs::start(names)?);
    println!("decoders at once: {}, and no more", all.len());
    let lived_in = || {
        crate::platform::containers_lived_in(names)
            .map_err(|error| format!("the containers cannot be asked: {error}"))
    };
    let during = lived_in()?;
    let started = all.len();
    for codecs in all {
        codecs.ends()?;
    }
    let after = lived_in()?;
    if (during, after) != (started, 0) {
        return Err(format!(
            "containers lived in: {during} of {started}, then {after}"
        ));
    }
    Ok(())
}

/// Recurses until the thread's stack runs out: a renderer ending as a
/// page's recursion past every guard would end it (G253).
#[inline(never)]
fn overflow(depth: u64) -> u64 {
    let frame = std::hint::black_box([depth; 64]);
    if std::hint::black_box(depth) == u64::MAX {
        return 0;
    }
    overflow(depth + 1).wrapping_add(frame[0])
}

fn check_crash() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("silver-crashes-{}", std::process::id()));
    let checked = crashed(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    checked
}

/// Crashes three renderers, their dumps going to `dir`, where older
/// dumps as large as are kept wait to be removed.
fn crashed(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("no folder: {error}"))?;
    let older: Vec<PathBuf> = (0..4)
        .map(|n| dir.join(crate::crashes::dump_name(n as u128, 1)))
        .collect();
    for dump in &older {
        let file = std::fs::File::create(dump).map_err(|error| format!("not made: {error}"))?;
        file.set_len(crate::crashes::MAX_CRASH_BYTES / 4)
            .map_err(|error| format!("not sized: {error}"))?;
    }
    for (number, how) in [(8, "panic"), (9, "fault"), (10, "overflow")] {
        let launcher = ProcessLauncher::new()
            .map_err(|error| format!("no executable: {error}"))?
            .with_crashes(Some(dir.to_path_buf()))
            .with_arguments(vec!["--crash-now".into(), how.into()]);
        let (events, received) = mpsc::channel();
        let renderer = Renderer::start(&launcher, number, events, Arc::new(|| {}), None)
            .map_err(|error| format!("renderer {number} did not start: {error}"))?;
        let (gone, code) = ended(&renderer, &received)?;
        let dump = renderer
            .dump()
            .ok_or_else(|| format!("renderer {number}: no dump"))?;
        let bytes = std::fs::read(&dump).unwrap_or_default();
        let streams = streams(&bytes);
        let size = bytes.len();
        let message = std::fs::read_to_string(dump.with_extension("txt")).unwrap_or_default();
        println!(
            "renderer {number} ({how}): {gone:?}, exit code {code:#x}, dump of {size} bytes, \
             {} streams, message {:?}",
            streams.len(),
            message.lines().take(2).collect::<Vec<_>>().join(" ")
        );
        if streams.is_empty() || dump.parent() != Some(dir) {
            return Err(format!("renderer {number}: the dump {}", dump.display()));
        }
        if how == "fault" && !streams.contains(&EXCEPTION_STREAM) {
            return Err(format!(
                "renderer {number}: no exception in the dump: {streams:?}"
            ));
        }
        if how == "panic" && !message.contains("the check's panic") {
            return Err(format!("renderer {number}: the message {message:?}"));
        }
    }
    let kept: Vec<u64> = std::fs::read_dir(dir)
        .map_err(|error| format!("not listed: {error}"))?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .collect();
    let held: u64 = kept.iter().sum();
    println!("files kept: {}, {held} bytes", kept.len());
    if held > crate::crashes::MAX_CRASH_BYTES || older[0].exists() {
        return Err(format!("{held} bytes kept, the oldest dump among them"));
    }
    Ok(())
}

/// A minidump's stream of the exception that crashed its process.
const EXCEPTION_STREAM: u32 = 6;

/// The types of a minidump's streams, read from its header and its
/// directory: none for what is not one.
fn streams(dump: &[u8]) -> Vec<u32> {
    let word = |at: usize| {
        dump.get(at..at + 4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    if dump.get(..4) != Some(b"MDMP") {
        return Vec::new();
    }
    let (Some(count), Some(directory)) = (word(8), word(12)) else {
        return Vec::new();
    };
    (0..count.min(1024) as usize)
        .map_while(|entry| word(directory as usize + entry * 12))
        .collect()
}

/// What a renderer started with the probes' arguments says.
fn probed(file: &Path) -> Result<String, String> {
    let launcher = ProcessLauncher::new()
        .map_err(|error| format!("no executable: {error}"))?
        .with_arguments(vec!["--probe".into(), file.into()]);
    let launched = launcher
        .launch(7)
        .map_err(|error| format!("renderer 7 did not start: {error}"))?;
    let mut from_renderer = launched.from_renderer;
    let (sender, received) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = String::new();
        let _ = from_renderer.read_to_string(&mut said);
        let _ = sender.send(said);
    });
    let said = received
        .recv_timeout(WAIT)
        .map_err(|_| "the probes did not end".to_owned());
    drop((launched.to_renderer, launched.process));
    said
}

/// A tab of renderer processes the size of `size`, its pages animated.
fn process_tab(size: (u32, u32)) -> Result<RemoteTab, String> {
    let launcher = ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?;
    let fonts = engine::Engine::new()
        .map_err(|error| format!("no fonts: {error}"))?
        .fonts()
        .clone();
    let mut tab = RemoteTab::new(Arc::new(launcher), fonts);
    tab.set_viewport(size.0, size.1);
    tab.frame_at(size.0, size.1, FrameTime::at(Duration::ZERO));
    Ok(tab)
}

/// Takes what the tab's renderers say until `done` holds, at most
/// `WAIT`; whether it did.
fn wait_for(tab: &mut RemoteTab, mut done: impl FnMut(&mut RemoteTab) -> bool) -> bool {
    let began = Instant::now();
    while began.elapsed() < WAIT {
        tab.poll_network();
        tab.run_tasks();
        if done(tab) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

/// The colours of the page's top left pixel over `span`, each once.
fn colours(tab: &mut RemoteTab, size: (u32, u32), span: Duration) -> Vec<[u8; 4]> {
    let mut seen = Vec::new();
    let began = Instant::now();
    while began.elapsed() < span {
        tab.poll_network();
        if tab.needs_frame() {
            let frame = tab.frame_at(size.0, size.1, FrameTime::at(Duration::ZERO));
            if let Ok(pixel) = <[u8; 4]>::try_from(&frame[..4])
                && !seen.contains(&pixel)
            {
                seen.push(pixel);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    seen
}

/// A page whose colour never stops changing.
const ANIMATED: &str = "<!DOCTYPE html><style>\
    @keyframes shift { from { background: rgb(0, 0, 255) } to { background: rgb(255, 0, 0) } }\
    html, body { margin: 0; height: 100% }\
    body { animation: shift 400ms linear infinite alternate }</style>";

/// The background of the browser's own pages: the page saying a
/// renderer stopped.
const STOPPED: [u8; 4] = [246, 246, 244, 255];

fn check_kill() -> Result<(), String> {
    const SIZE: (u32, u32) = (200, 100);
    let file = std::env::temp_dir().join(format!("silver-animated-{}.html", std::process::id()));
    std::fs::write(&file, ANIMATED).map_err(|error| format!("no page: {error}"))?;
    let killed = kill_animated(&file, SIZE);
    let _ = std::fs::remove_file(&file);
    killed
}

fn kill_animated(file: &Path, size: (u32, u32)) -> Result<(), String> {
    let url = Url::from_file_path(file).ok_or("no URL for the page")?;
    let mut tab = process_tab(size)?;
    tab.navigate(url);
    if !wait_for(&mut tab, |tab| *tab.load_state() == LoadState::Loaded) {
        return Err(format!("the page did not load: {:?}", tab.load_state()));
    }
    let before = colours(&mut tab, size, Duration::from_millis(800));
    let first = tab.renderer_process();
    println!(
        "animated: {} colours, renderer process {first:?}",
        before.len()
    );
    if before.len() < 3 {
        return Err("the page did not animate".into());
    }
    tab.kill_renderer();
    let stopped = wait_for(&mut tab, |tab| {
        matches!(tab.load_state(), LoadState::Failed(_))
            && tab.needs_frame()
            && tab.frame_at(size.0, size.1, FrameTime::at(Duration::ZERO))[..4] == STOPPED
    });
    let notice = tab.take_notice();
    println!(
        "killed: {:?}, the page saying so: {stopped}, {notice:?}",
        tab.load_state()
    );
    if !stopped {
        return Err("no page saying the renderer stopped".into());
    }
    tab.reload();
    if !wait_for(&mut tab, |tab| *tab.load_state() == LoadState::Loaded) {
        return Err(format!("no reload: {:?}", tab.load_state()));
    }
    let after = colours(&mut tab, size, Duration::from_millis(800));
    let second = tab.renderer_process();
    println!(
        "reloaded: {} colours, renderer process {second:?}",
        after.len()
    );
    if after.len() < 3 || second == first {
        return Err("the page did not come back in a new renderer".into());
    }
    Ok(())
}

/// What `tasklist` says process `id` holds, where there is one.
fn held(id: u32) -> String {
    #[cfg(windows)]
    let mut list = crate::platform::windows_program("System32\\tasklist.exe");
    #[cfg(not(windows))]
    let mut list = std::process::Command::new("tasklist");
    list.args(["/FI", &format!("PID eq {id}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()
        .and_then(|out| {
            let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            line.rsplit("\",\"")
                .next()
                .map(|held| held.trim_end_matches('"').to_owned())
        })
        .unwrap_or_default()
}

fn check_cap(port: Option<String>) -> Result<(), String> {
    const SIZE: (u32, u32) = (200, 100);
    let port: u16 = port
        .and_then(|port| port.parse().ok())
        .ok_or("cap: the port of a server of localhost's names")?;
    let mut tab = process_tab(SIZE)?;
    for n in 0..20 {
        let url = Url::parse(&format!("http://site{n}.localhost:{port}/")).map_err(|_| "no URL")?;
        tab.navigate(url.clone());
        if !wait_for(&mut tab, |tab| {
            tab.url() == Some(&url) && *tab.load_state() == LoadState::Loaded
        }) {
            return Err(format!("site {n} did not load: {:?}", tab.load_state()));
        }
        let alive = tab.renderers().len();
        println!("site {n}: {alive} renderers");
        if alive > engine::service::MAX_RENDERERS {
            return Err(format!("{alive} renderers past the cap"));
        }
    }
    let ids = tab.renderer_processes();
    println!("renderers: {}", ids.len());
    for id in &ids {
        println!("renderer process {id}: {}", held(*id));
    }
    println!(
        "browser process {}: {}",
        std::process::id(),
        held(std::process::id())
    );
    if ids.len() != engine::service::MAX_RENDERERS {
        return Err(format!("{} renderers, not the cap", ids.len()));
    }
    Ok(())
}

/// `navigator.deviceMemory` as a renderer, in its sandbox, tells it
/// (2026-11-20): the physical memory it read as it started, rounded,
/// which must be what this process read, rounded: a renderer whose read
/// failed would tell the reference's value for none instead. The page at
/// `/` of the server at that port titles itself with it.
fn check_device_memory(port: Option<String>) -> Result<(), String> {
    let port: u16 = port
        .and_then(|port| port.parse().ok())
        .ok_or("devicememory: the port of a server of the page")?;
    let bytes = crate::platform::physical_memory().ok_or("the browser's memory read failed")?;
    let mut tab = process_tab((400, 300))?;
    tab.set_scripting(true);
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).map_err(|_| "no URL")?;
    tab.navigate(url.clone());
    if !wait_for(&mut tab, |tab| {
        tab.url() == Some(&url) && *tab.load_state() == LoadState::Loaded && !tab.title().is_empty()
    }) {
        return Err(format!("the page did not load: {:?}", tab.load_state()));
    }
    let expected = engine::approximate_device_memory(bytes);
    println!(
        "device memory: renderer says {}, browser read {bytes} bytes, {expected} GB",
        tab.title()
    );
    if tab.title() != expected.to_string() {
        return Err(format!("the renderer said {}, not {expected}", tab.title()));
    }
    Ok(())
}

fn check_memory(port: Option<String>, pages: Vec<String>) -> Result<(), String> {
    const SIZE: (u32, u32) = (1280, 800);
    let port: u16 = port
        .and_then(|port| port.parse().ok())
        .ok_or("memory: the port of a server of the pages")?;
    if pages.is_empty() {
        return Err("memory: the pages to show".into());
    }
    let kb = |bytes: u64| bytes / 1024;
    for page in &pages {
        let mut tab = process_tab(SIZE)?;
        // Scripts on, as the browser's window has them.
        tab.set_scripting(true);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/{page}"))
            .map_err(|_| format!("no URL for {page}"))?;
        tab.navigate(url.clone());
        if !wait_for(&mut tab, |tab| {
            tab.url() == Some(&url) && *tab.load_state() == LoadState::Loaded
        }) {
            return Err(format!("{page} did not load: {:?}", tab.load_state()));
        }
        // Its frames drawn, until it wants no more for a while.
        let began = Instant::now();
        let mut quiet = Instant::now();
        while began.elapsed() < WAIT && quiet.elapsed() < Duration::from_millis(300) {
            tab.poll_network();
            tab.run_tasks();
            if tab.needs_frame() {
                tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
                quiet = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let id = tab
            .renderer_process()
            .ok_or_else(|| format!("{page}: no renderer"))?;
        let held = crate::platform::process_memory(id)
            .ok_or_else(|| format!("{page}: renderer process {id}'s memory unread"))?;
        println!(
            "{page}: renderer process {id}, private {} KB, working set {} KB",
            held.private
                .map_or_else(|| "?".to_owned(), |bytes| kb(bytes).to_string()),
            kb(held.working_set)
        );
    }
    let browser =
        crate::platform::process_memory(std::process::id()).ok_or("the browser's memory unread")?;
    println!(
        "browser process: private {} KB, working set {} KB",
        browser
            .private
            .map_or_else(|| "?".to_owned(), |bytes| kb(bytes).to_string()),
        kb(browser.working_set)
    );
    Ok(())
}

/// The DevTools panel in a renderer process of its own (M36): it asks
/// which page it inspects, the page's renderer answers through the
/// browser, and the panel is drawn.
fn check_devtools() -> Result<(), String> {
    const SIZE: (u32, u32) = (400, 300);
    let mut page = process_tab(SIZE)?;
    let url = Url::parse("about:silver").map_err(|_| "about:silver")?;
    page.navigate(url.clone());
    if !wait_for(&mut page, |tab| {
        tab.url() == Some(&url) && *tab.load_state() == LoadState::Loaded
    }) {
        return Err(format!("the page did not load: {:?}", page.load_state()));
    }
    let mut panel = page.devtools_panel();
    panel.set_viewport(SIZE.0, SIZE.1);
    panel.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    // Of what it asks first, which page it inspects.
    let mut asked = Vec::new();
    if !wait_for(&mut panel, |panel| {
        asked.extend(panel.take_devtools());
        asked.retain(|message| message.contains(r#""method":"page.info""#));
        !asked.is_empty()
    }) {
        return Err("the panel asked nothing".into());
    }
    page.inspect(asked[0].clone());
    let mut answers = Vec::new();
    if !wait_for(&mut page, |page| {
        answers.extend(page.take_inspected());
        !answers.is_empty()
    }) {
        return Err("the page answered nothing".into());
    }
    panel.devtools_send(answers[0].clone());
    let mut drawn = 0;
    wait_for(&mut panel, |panel| {
        if panel.needs_frame() {
            let frame = panel.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
            drawn = frame
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[..3] != [255, 255, 255])
                .count();
        }
        drawn > 0
    });
    // Its load event may come after its first frame (CI 48291207379, on
    // a slower runner, printed it still loading): the state printed is
    // the one it reaches, not a race with it.
    if !wait_for(&mut panel, |panel| *panel.load_state() == LoadState::Loaded) {
        return Err(format!("the panel did not load: {:?}", panel.load_state()));
    }
    let locks: Vec<String> = panel
        .renderers()
        .into_iter()
        .filter_map(|(_, lock)| lock)
        .collect();
    println!(
        "devtools: panel {:?} in renderer process {:?} locked {}, asked {}, answered {},          {drawn} pixels drawn",
        panel.load_state(),
        panel.renderer_process(),
        locks.join(" "),
        asked[0],
        answers[0]
    );
    if drawn == 0 {
        return Err("the panel's renderer drew nothing".into());
    }
    Ok(())
}

fn check_page() -> Result<(), String> {
    const SIZE: (u32, u32) = (400, 300);
    let launcher = ProcessLauncher::new().map_err(|error| format!("no executable: {error}"))?;
    let fonts = engine::Engine::new()
        .map_err(|error| format!("no fonts: {error}"))?
        .fonts()
        .clone();
    let mut tab = RemoteTab::new(Arc::new(launcher), fonts);
    tab.set_viewport(SIZE.0, SIZE.1);
    tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
    let url = Url::parse("about:silver").map_err(|_| "about:silver")?;
    tab.navigate(url);
    let began = Instant::now();
    let mut drawn = 0;
    while began.elapsed() < WAIT {
        tab.poll_network();
        tab.run_tasks();
        if *tab.load_state() == LoadState::Loaded && tab.needs_frame() {
            let frame = tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
            drawn = frame
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[..3] != [255, 255, 255])
                .count();
            if drawn > 0 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    println!(
        "page: about:silver {:?}, {} pixels drawn of {}, renderer process {:?}",
        tab.load_state(),
        drawn,
        SIZE.0 * SIZE.1,
        tab.renderer_process()
    );
    if drawn == 0 {
        return Err("the renderer drew nothing".into());
    }
    Ok(())
}

/// M41's acceptance pages (engine::webgl::acceptance) in a tab of a
/// renderer, drawing through the GPU process: their lines, and whether
/// they are the reference browser's to its tolerance.
fn check_webgl() -> Result<(), String> {
    use engine::webgl::acceptance;
    const SIZE: (u32, u32) = (200, 100);
    let page = format!(
        "<!DOCTYPE html><script>const log = (s) => console.log(s);\n{}\n\
         accept(log).then(() => log('done'), (e) => log('failed ' + e));</script>",
        acceptance::SCRIPT
    );
    let file = std::env::temp_dir().join(format!("silver-webgl-{}.html", std::process::id()));
    std::fs::write(&file, page).map_err(|error| format!("no page: {error}"))?;
    let url = Url::from_file_path(&file).ok_or_else(|| "no URL for the page".to_owned());
    let lines = url.and_then(|url| {
        let mut tab = process_tab(SIZE)?;
        tab.set_scripting(true);
        tab.navigate(url);
        let mut lines: Vec<String> = Vec::new();
        let ended = wait_for(&mut tab, |tab| {
            lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
            if tab.needs_frame() {
                tab.frame_at(SIZE.0, SIZE.1, FrameTime::at(Duration::ZERO));
            }
            lines
                .iter()
                .any(|l| l == "done" || l.starts_with("failed") || l == "no gl")
        });
        println!("webgl: renderer process {:?}", tab.renderer_process());
        if !ended {
            return Err(format!("the pages did not end: {lines:?}"));
        }
        Ok(lines)
    });
    let _ = std::fs::remove_file(&file);
    let mut lines = lines?;
    lines.retain(|l| l != "done");
    for line in &lines {
        println!("{line}");
    }
    if lines == ["no gl"] {
        return Ok(());
    }
    let differences = acceptance::differences(&lines);
    if !differences.is_empty() {
        return Err(differences.join("\n"));
    }
    println!("acceptance: the reference's");
    Ok(())
}

/// Starts a process of `kind`, a renderer or the GPU process, and dies
/// at `step` of its launch, its number and when it was made said first
/// (G288). Whoever ran this looks whether it is still there.
fn check_launch(kind: Option<String>, step: Option<String>) -> Result<(), String> {
    use engine::service::Launcher;

    let step = step
        .and_then(|step| step.parse().ok())
        .ok_or("which step?")?;
    let launcher = ProcessLauncher::new()
        .map_err(|error| format!("no executable: {error}"))?
        .with_crashes(Some(std::env::temp_dir()))
        .dying_at(step);
    let launched = match kind.as_deref() {
        Some("renderer") => launcher.launch(12),
        Some("gpu") => launcher.launch_gpu(),
        Some("codec") => launcher
            .with_containers(&std::env::args().nth(5).ok_or("whose containers?")?)
            .launch_codec(),
        _ => return Err("a renderer, the gpu or a decoder?".into()),
    };
    launched.map_err(|error| format!("not started: {error}"))?;
    Err(format!("no step {step}"))
}
