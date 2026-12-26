//! Sound of pages whose renderers are processes of the browser's
//! executable, each with a mixer of its own, as in the browser: heard on,
//! and its clock running, when a renderer is used again after a page with
//! sound was left, or after another's sound (G286, M40). An output that
//! plays nothing hears it.

#![forbid(unsafe_code)]

use std::io;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use engine::audio_output::ClockSink;
use engine::service::{Launched, Launcher, RemoteTab, RendererProcess};
use engine::{AudioOutput, AudioSink, Button, Context, FrameTime, LoadState, Url, View};
use net::test_server::{Reply, TestServer};

/// `CREATE_NO_WINDOW`.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

const WAIT: Duration = Duration::from_secs(30);

struct Processes;

struct Process(Child);

impl RendererProcess for Process {
    fn kill(&mut self) {
        let _ = self.0.kill();
    }

    fn id(&self) -> u32 {
        self.0.id()
    }

    fn exit_code(&mut self) -> Option<i64> {
        let status = self.0.try_wait().ok()??;
        Some(status.code().map_or(-1, i64::from))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Launcher for Processes {
    fn launch(&self, number: u32) -> io::Result<Launched> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_silver-browser"));
        command
            .args(["--renderer", &number.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        command.creation_flags(NO_WINDOW);
        let mut child = command.spawn()?;
        let none = || io::Error::other("no pipe");
        Ok(Launched {
            from_renderer: Box::new(child.stdout.take().ok_or_else(none)?),
            to_renderer: Box::new(child.stdin.take().ok_or_else(none)?),
            log: None,
            process: Box::new(Process(child)),
        })
    }
}

/// When sound that is no silence last came, from any renderer.
#[derive(Clone, Default)]
struct Ear(Arc<Mutex<Option<Instant>>>);

struct Heard {
    clock: ClockSink,
    ear: Ear,
}

impl AudioSink for Heard {
    fn write(&self, samples: &[f32]) {
        if samples.iter().any(|s| s.abs() > 0.01) {
            *self.ear.0.lock().expect("a lock") = Some(Instant::now());
        }
        self.clock.write(samples);
    }

    fn played(&self) -> u64 {
        self.clock.played()
    }
}

impl AudioOutput for Ear {
    fn source(&self) -> Arc<dyn AudioSink> {
        Arc::new(Heard {
            clock: ClockSink::new(),
            ear: self.clone(),
        })
    }

    fn idle(&self) -> Duration {
        Duration::from_secs(1)
    }
}

/// A second of a tone, 48 kHz mono.
fn tone() -> Vec<u8> {
    let mut wav = b"RIFF\x24\x77\x01\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\0\x77\x01\0".to_vec();
    for i in 0..48_000 {
        let sample = (i as f32 * 0.0576).sin() * 8000.0;
        wav.extend((sample as i16).to_le_bytes());
    }
    wav
}

/// `/play?NAME` plays a tone from its first click on, `/once?NAME` one
/// second of it at each; both say how far they are. `/frame?NAME` holds
/// `b.localhost`'s `/play?NAME`, `/busy?NAME` one that is busy a while as it
/// is left, `/frames` the `/once` of two sites. `/swap?NAME` has
/// `/busy`'s frame, NAME1, and takes it out at a click beside it: NAME2
/// comes in its place before it is done being busy, and so on.
fn server() -> TestServer {
    let tone = tone();
    TestServer::plain(move |request| {
        let host = request.header("Host").unwrap_or_default();
        let port = host.rsplit(':').next().unwrap_or_default();
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        let (name, busy) = match query.strip_suffix("&busy") {
            Some(name) => (
                name,
                "onpagehide = () => { const t = performance.now(); \
                 while (performance.now() < t + 300); };",
            ),
            None => (query, ""),
        };
        let frame = |site: &str, left: u32, page: &str| {
            format!(
                "<iframe src='http://{site}.localhost:{port}{page}' style='position: absolute; \
                 border: 0; top: 0; left: {left}px; width: 100px; height: 100px'></iframe>"
            )
        };
        let says = format!(
            "setInterval(() => console.log(`{name} ${{m && !m.paused && m.currentTime > 0 ? m.currentTime.toFixed(3) : 'no'}}`), 50);"
        );
        let body = match path {
            "/tone.wav" => return Reply::ok("audio/wav", &tone),
            "/play" => format!(
                "<body style='height: 100px'><script>const m = new Audio('/tone.wav'); m.loop = true; \
                 onmousedown = () => m.play().catch(e => console.log('{name} ' + e)); {says}{busy}</script>"
            ),
            "/once" => format!(
                "<body style='height: 100px'><script>let m = null; onmousedown = () => {{ \
                 m = new Audio('/tone.wav'); m.play().catch(e => console.log('{name} ' + e)); \
                 m.onended = () => {{ m.removeAttribute('src'); m.load(); m = null; }}; }}; {says}</script>"
            ),
            "/frame" => frame("b", 0, &format!("/play?{name}")),
            "/busy" => frame("b", 0, &format!("/play?{name}&busy")),
            "/swap" => {
                let player = frame("b", 0, "/play?NAME&busy");
                format!(
                    "<body style='height: 100px'><script>let n = 0; \
                     const put = () => document.body.insertAdjacentHTML('beforeend', \
                     `{player}`.replace('NAME', '{name}' + ++n)); put(); \
                     onmousedown = () => {{ document.querySelector('iframe').remove(); \
                     setTimeout(put, 200); }};</script>"
                )
            }
            "/frames" => frame("b", 0, "/once?left") + &frame("c", 150, "/once?right"),
            _ => String::new(),
        };
        let title = if path == "/once" { "" } else { name };
        let page = format!("<title>{title}</title><link rel=icon href='data:,'>{body}");
        Reply::ok("text/html", page.as_bytes())
    })
}

struct Browser {
    tab: RemoteTab,
    ear: Ear,
    began: Instant,
}

impl Browser {
    fn new() -> Browser {
        let fonts = text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("a font");
        let (context, ear) = (Context::new(), Ear::default());
        context.set_audio_output(Arc::new(ear.clone()));
        let mut tab = RemoteTab::in_context(Arc::new(Processes), fonts, &context);
        tab.set_viewport(320, 240);
        tab.set_scripting(true);
        let began = Instant::now();
        tab.set_clock(Arc::new(move || began.elapsed()));
        Browser { tab, ear, began }
    }

    /// Runs for as long as `long`, or until a line of the console is `done`;
    /// whether one was.
    fn run(&mut self, long: Duration, mut done: impl FnMut(&str) -> bool) -> bool {
        let until = Instant::now() + long;
        while Instant::now() < until {
            self.tab.poll_network();
            self.tab.run_tasks();
            self.tab
                .frame_at(320, 240, FrameTime::at(self.began.elapsed()));
            if self.tab.take_console().iter().any(|line| done(&line.text)) {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Waits until the page or frame `name` of the page shown runs.
    fn shows(&mut self, name: &str) {
        let no = format!("{name} no");
        assert!(
            self.run(WAIT, |line| line.ends_with(&no)),
            "{name} is shown"
        );
        while *self.tab.load_state() != LoadState::Loaded {
            self.run(Duration::from_millis(20), |_| false);
        }
        self.run(Duration::from_millis(300), |_| false);
    }

    fn go(&mut self, server: &TestServer, path: &str) {
        let url = format!("http://a.localhost:{}{path}", server.port());
        self.tab.navigate(Url::parse(&url).expect("a URL"));
    }

    fn click(&mut self, x: f32) {
        self.tab.pointer_move(x, 50.0);
        self.tab.pointer_down(x, 50.0, Button::Primary, 1);
        self.tab.pointer_up(x, 50.0, Button::Primary, 1);
    }

    /// Clicks on `name`, at `x`: whether its sound runs on for half a
    /// second within ten, and is heard.
    fn plays(&mut self, name: &str, x: f32) -> &'static str {
        self.click(x);
        let clicked = Instant::now();
        let tag = format!("{name} ");
        let mut first = None;
        let ran = self.run(Duration::from_secs(10), |line| {
            let at = (line.rsplit_once(&tag)).and_then(|(_, at)| at.parse::<f32>().ok());
            at.is_some_and(|at| at - *first.get_or_insert(at) >= 0.5)
        });
        let heard = self
            .ear
            .0
            .lock()
            .expect("a lock")
            .is_some_and(|at| at > clicked);
        match (ran, heard) {
            (true, true) => "plays",
            (true, false) => "runs unheard",
            (false, true) => "heard, but stands",
            (false, false) => "stands unheard",
        }
    }
}

#[test]
fn a_page_after_one_with_sound_is_heard_and_so_is_the_first_after_back() {
    let server = server();
    let mut all = Vec::new();
    for page in ["/play", "/frame", "/busy"] {
        let mut browser = Browser::new();
        browser.go(&server, &format!("{page}?one"));
        browser.shows("one");
        all.push((page, "one", browser.plays("one", 50.0)));
        browser.go(&server, &format!("{page}?two"));
        browser.shows("two");
        all.push((page, "two", browser.plays("two", 50.0)));
        browser.tab.go_back();
        browser.shows("one");
        all.push((page, "one again", browser.plays("one", 50.0)));
    }
    assert!(all.iter().all(|(_, _, how)| *how == "plays"), "{all:#?}");
}

#[test]
fn the_tenth_page_with_sound_is_heard_as_the_first() {
    // What little is lost as a page is left adds up.
    let server = server();
    let mut browser = Browser::new();
    let mut all = Vec::new();
    for name in ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"] {
        browser.go(&server, &format!("/frame?{name}"));
        browser.shows(name);
        all.push((name, browser.plays(name, 50.0)));
    }
    assert!(all.iter().all(|(_, how)| *how == "plays"), "{all:#?}");
}

#[test]
fn players_put_in_one_place_after_the_other_are_all_heard() {
    // A page left stands still for Back; a frame taken out goes, and what
    // its renderer writes until it has another is unheard, but played:
    // some 6 ms each time, and the mixer is never more than 30 ms ahead.
    let server = server();
    let mut browser = Browser::new();
    browser.go(&server, "/swap?p");
    let mut all = Vec::new();
    for name in ["p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8", "p9"] {
        browser.shows(name);
        all.push((name, browser.plays(name, 50.0)));
        browser.click(200.0);
    }
    assert!(all.iter().all(|(_, how)| *how == "plays"), "{all:#?}");
}

#[test]
fn players_of_two_sites_used_in_turn_are_both_heard() {
    let server = server();
    let mut browser = Browser::new();
    browser.go(&server, "/frames");
    browser.shows("left");
    browser.shows("right");
    let mut all = Vec::new();
    for (name, x) in [("left", 50.0), ("right", 200.0)].repeat(2) {
        all.push((name, browser.plays(name, x)));
        // Its second of sound over, and past what its source is kept for.
        browser.run(Duration::from_millis(2500), |_| false);
    }
    assert!(all.iter().all(|(_, how)| *how == "plays"), "{all:#?}");
}
