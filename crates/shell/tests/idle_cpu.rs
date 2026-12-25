//! The browser left alone uses next to no CPU (the beta's daily use): a
//! window showing a page with nothing running, or a page whose only
//! work is a clock's text changed once a second, settled, then measured
//! over three windows of ten seconds each. Every process of the
//! browser's (the browser's, its renderers', its GPU process's) is to
//! use less than 2% of a core in its quietest window: a process that
//! burns does so in all three, where one window alone was found at
//! 0.0203 by the machine's other work (2026-11-18).
//!
//! A real window, behind the others and never the active one
//! (`--window-aside`), which the maintainer's gate shows and a CI runner
//! may not: it runs when `SILVER_WINDOWED_TESTS` is set, and says it was
//! left out otherwise. The process times are read through PowerShell,
//! as nothing in the standard library gives another process's.

#![forbid(unsafe_code)]
#![cfg(windows)]

use std::process::Command;
use std::thread;
use std::time::Duration;

use net::test_server::{Reply, TestServer};

mod tree;
use tree::Process;

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// How long a page is given to load and settle before it is measured.
const SETTLE: Duration = Duration::from_secs(6);

/// How long each window it is measured over lasts, and how many. The
/// browser showing a clock that ticks each second takes its frame in
/// about 0.0175 of a core, window to window 0.011 to 0.023 over ten
/// seconds (24 windows, 2026-12-08): the quietest of three of those
/// crossed 0.02 by luck alone, in one gate of three. Over twenty seconds
/// a window varies half as much, and the quietest of five crosses it
/// about once in fifty thousand runs, a real rise as surely as before.
const MEASURED: Duration = Duration::from_secs(20);
const WINDOWS: usize = 5;

/// The most of a core a process may use meanwhile.
const MOST: f64 = 0.02;

fn windowed() -> bool {
    std::env::var_os("SILVER_WINDOWED_TESTS").is_some()
}

/// What `process` is to the browser, with its number and its program.
fn role(process: &Process) -> String {
    let mut words = process.command.split_whitespace();
    let what = match words.find(|word| ["--renderer", "--gpu"].contains(word)) {
        Some("--gpu") => "gpu".to_owned(),
        Some(_) => format!("renderer {}", words.next().unwrap_or_default()),
        None => "browser".to_owned(),
    };
    format!("{what} ({}, {})", process.name, process.id)
}

/// The share of a core each process of the browser showing `url` used
/// in the quietest of [`WINDOWS`] windows of [`MEASURED`], once
/// settled, by its role.
fn idle_shares(url: &str) -> Vec<(String, f64)> {
    let mut child = Command::new(BROWSER)
        .args(["--temporary-profile", "--window-aside", "--enable-scripts"])
        .args(["--software", url])
        .spawn()
        .expect("the browser started");
    thread::sleep(SETTLE);
    assert!(
        child.try_wait().ok().flatten().is_none(),
        "the browser ended before it was measured"
    );
    let mut samples = vec![tree::of(child.id())];
    for _ in 0..WINDOWS {
        thread::sleep(MEASURED);
        samples.push(tree::of(child.id()));
    }
    tree::end(&mut child);
    let last = samples.last().expect("sampled");
    last.iter()
        .map(|process| {
            let at = |sample: &[Process]| {
                sample
                    .iter()
                    .find(|other| (other.id, other.made) == (process.id, process.made))
                    .map_or(0.0, |other| other.cpu)
            };
            let quietest = samples
                .windows(2)
                .map(|w| (at(&w[1]) - at(&w[0])) / MEASURED.as_millis() as f64)
                .fold(f64::INFINITY, f64::min);
            (role(process), quietest)
        })
        .collect()
}

fn server() -> TestServer {
    TestServer::plain(|request| match request.target.as_str() {
        "/static.html" => Reply::ok(
            "text/html",
            b"<!DOCTYPE html><title>static</title><style>body { font: 16px serif }</style>\
              <h1>Nothing runs here</h1><p>A page left alone.</p>",
        ),
        "/clock.html" => Reply::ok(
            "text/html",
            b"<!DOCTYPE html><title>clock</title><p id=t>0</p><script>\
              var n = 0, t = document.getElementById('t');\
              setInterval(function () { t.textContent = String(++n); }, 1000);\
              </script>",
        ),
        _ => Reply::with_fields(404, &[("Content-Type", "text/plain")], b"no"),
    })
}

/// One browser measured at a time: another's work is not this one's.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn assert_idle(path: &str) {
    if !windowed() {
        eprintln!("left out: set SILVER_WINDOWED_TESTS to show a window");
        return;
    }
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let server = server();
    let shares = idle_shares(server.url(path).as_str());
    eprintln!("{path}: {shares:?}");
    // Seven of one page: others' are this test's fault, not the browser's.
    assert!(shares.len() <= 12, "too many processes: {shares:?}");
    assert!(
        shares.iter().any(|(role, _)| role.starts_with("renderer")),
        "no renderer measured: {shares:?}"
    );
    for (role, share) in &shares {
        assert!(
            *share < MOST,
            "{path}: the {role} used {share:.3} of a core: {shares:?}"
        );
    }
}

#[test]
fn a_process_older_than_its_parent_is_not_its_child() {
    // Number 10 ended and was given again: 11 was the first one's child,
    // and 12 is the child of 11, though younger than the second.
    let all: Vec<Process> = [
        (4, 0, 0),
        (12, 11, 60),
        (21, 20, 70),
        (11, 10, 20),
        (10, 4, 50),
        (20, 10, 50),
        (22, 10, 90),
        (30, 4, 80),
    ]
    .into_iter()
    .map(|(id, parent, made)| Process {
        id,
        parent,
        made,
        cpu: 0.0,
        name: String::new(),
        command: String::new(),
    })
    .collect();
    let ours: Vec<u32> = tree::under(&all, 10).iter().map(|p| p.id).collect();
    assert_eq!(ours, [21, 10, 20, 22]);
    assert_eq!(tree::under(&all, 13), []);
}

#[test]
fn a_window_with_a_static_page_left_alone_uses_next_to_no_cpu() {
    assert_idle("/static.html");
}

#[test]
fn a_window_with_a_clock_ticking_each_second_uses_next_to_no_cpu() {
    assert_idle("/clock.html");
}
