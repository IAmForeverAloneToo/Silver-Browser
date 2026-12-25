//! Without a graphics driver Silver starts and shows its pages, which it
//! draws in software; they have no WebGL.
//! A driver that cannot be loaded is one Vulkan's loader is told of whose
//! DLL is not there, with no other to choose; `WGPU_BACKEND` and the
//! loader's own variable say so to every process.
//!
//! It shows a window, aside, as `idle_cpu` does and on the same terms:
//! `SILVER_WINDOWED_TESTS`.

#![forbid(unsafe_code)]
#![cfg(windows)]

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

/// `CREATE_NO_WINDOW`.
const NO_WINDOW: u32 = 0x0800_0000;

/// Its box moves so that frames go on being presented.
const PAGE: &[u8] = b"<!DOCTYPE html><style>body { margin: 0; height: 100vh; \
    background: rgb(200, 50, 50) } i { position: absolute; width: 9px; height: 9px; \
    background: blue }</style><i id=i></i><canvas id=c hidden></canvas><script>\
    let n = 0; const step = () => { i.style.left = (n++ % 50) + 'px'; \
    requestAnimationFrame(step) }; step(); \
    document.title = c.getContext('webgl') ? 'webgl' : 'none';</script>";

#[test]
fn without_a_driver_that_loads_a_page_is_drawn_in_software() {
    if std::env::var_os("SILVER_WINDOWED_TESTS").is_none() {
        eprintln!("left out: set SILVER_WINDOWED_TESTS to show a window");
        return;
    }
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("no-driver-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let driver = folder.join("driver.json");
    let missing = folder.join("not-there.dll").display().to_string();
    let manifest = format!(
        r#"{{"file_format_version": "1.0.0", "ICD": {{"library_path": "{}", "api_version": "1.3.0"}}}}"#,
        missing.replace('\\', "/")
    );
    std::fs::write(&driver, manifest).expect("a driver named");
    let server = TestServer::plain(|_| Reply::ok("text/html", PAGE));
    let journey = folder.join("journey.json");
    let steps = format!(
        r#"{{"id": "no-driver", "steps": [{{"open": "{}", "name": "open"}},
            {{"wait": "document.title == 'none'", "name": "said"}},
            {{"keep": true, "name": "before"}},
            {{"frames": [500], "against": "before", "tolerance": 1, "name": "shown"}}]}}"#,
        server.url("/").as_str()
    );
    std::fs::write(&journey, steps).expect("a journey");
    let mut child = Command::new(env!("CARGO_BIN_EXE_silver-browser"))
        .args(["--temporary-profile", "--enable-scripts", "--journey"])
        .arg(&journey)
        .arg("--journey-out")
        .arg(&folder)
        .env("WGPU_BACKEND", "vulkan")
        .env("VK_DRIVER_FILES", &driver)
        .creation_flags(NO_WINDOW)
        .stderr(Stdio::piped())
        .spawn()
        .expect("the browser started");
    let mut errors = child.stderr.take().expect("its errors");
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = errors.read_to_end(&mut said);
        String::from_utf8_lossy(&said).into_owned()
    });
    let began = Instant::now();
    let ended = loop {
        match child.try_wait().expect("asked") {
            Some(status) => break Some(status),
            None if began.elapsed() > Duration::from_secs(90) => break None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if ended.is_none() {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(NO_WINDOW)
            .output();
        let _ = child.wait();
    }
    let said = reader.join().expect("read");
    let shown = std::fs::read(folder.join("silver-shown-0-presented.png"));
    let record = std::fs::read_to_string(folder.join("silver.json")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(ended.is_some(), "it did not end: {said}");
    assert!(
        record.contains(r#""id":"no-driver","browser":"silver","ok":true"#),
        "{record}{said}"
    );
    let shown = images::decode(&shown.expect("a frame presented")).expect("a picture");
    let red = shown.frames[0]
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[..3] == [200, 50, 50])
        .count();
    let all = shown.width as usize * shown.height as usize;
    assert!(red * 10 > all * 9, "{red} of {all} pixels the page's");
}
