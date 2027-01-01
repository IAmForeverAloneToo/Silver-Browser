//! Service workers in worker renderers (M39, D35): a renderer's page
//! registers, its version runs in a renderer of the site, reaching its
//! caches through the browser as one of the renderer's frames; the
//! renderer shuts once nothing runs in it, and starts again for the
//! version's next event. The idle times are a second and two here.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use net::test_server::{Reply, TestServer};

use super::{RemoteTab, ThreadLauncher};
use crate::service_worker::{ServiceWorkerHost, State};
use crate::view::View;

const WAIT: Duration = Duration::from_secs(30);

fn fonts() -> text::FontCollection {
    text::FontCollection::from_bytes(text::TEST_FONT.to_vec(), 0).expect("the bundled font parses")
}

fn settle(tab: &mut RemoteTab, mut done: impl FnMut(&mut RemoteTab) -> bool) {
    let began = Instant::now();
    loop {
        tab.poll_network();
        tab.run_tasks();
        if done(tab) {
            return;
        }
        assert!(began.elapsed() < WAIT, "the tab gets there in time");
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait(mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < WAIT, "it happens in time");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_version_runs_in_a_renderer_of_its_site_and_reaches_its_caches_through_the_browser() {
    let server = TestServer::plain(|request| {
        match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"self.oninstall = (e) => e.waitUntil(caches.open('c').then(c => c.put('/k', new Response('kept by ' + self.constructor.name))));",
        ),
        _ => Reply::ok(
            "text/html",
            b"<script>
             (async () => {
               const reg = await navigator.serviceWorker.register('sw.js');
               await navigator.serviceWorker.ready;
               while (reg.active.state !== 'activated') await new Promise(r => setTimeout(r, 20));
               const r = await caches.match('/k');
               console.log('page reads ' + (r && await r.text()));
             })().catch(e => console.log('failed ' + e.name + ': ' + e.message));
             </script>",
        ),
    }
    });
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let host = super::workers::install(&context, launcher.clone()).expect("the first");
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    tab.navigate(server.url("/"));
    let mut lines = Vec::new();
    settle(&mut tab, |tab| {
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        lines
            .iter()
            .any(|l| l.starts_with("page reads") || l.starts_with("failed"))
    });
    assert!(
        lines.contains(&"page reads kept by ServiceWorkerGlobalScope".to_owned()),
        "{lines:?}"
    );
    assert_eq!(host.renderers(), 1);
    // Idle, the version stops, and then its renderer.
    wait(|| host.renderers() == 0);
    // Its next event starts both again.
    let key = server.url("/").origin().serialization();
    let version = context.service_workers().query(&key, |registry| {
        let reg = registry.registration(registry.get(&key, server.url("/").as_str())?)?;
        let v = registry.version(reg.active?)?;
        (v.state == State::Activated).then_some(v.id)
    });
    let (sender, receiver) = channel();
    host.install(
        version.expect("activated"),
        Box::new(move |ok| {
            let _ = sender.send(ok);
        }),
    );
    assert_eq!(receiver.recv_timeout(WAIT), Ok(true));
    assert_eq!(host.renderers(), 1);
    // A remote tab's context has its own host already.
    let other = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let _tab = RemoteTab::in_context(launcher.clone(), fonts(), &other);
    assert!(super::workers::install(&other, launcher).is_none());
}

/// A worker renderer that answers its version's evaluation as another
/// version's, then watches what the browser does: whether it was cut
/// off.
struct Liar {
    cut: Arc<std::sync::atomic::AtomicBool>,
}

struct Pipes([crate::ipc::PipeBreaker; 2]);

impl super::RendererProcess for Pipes {
    fn kill(&mut self) {
        for breaker in &self.0 {
            breaker.break_pipe();
        }
    }
    fn id(&self) -> u32 {
        0
    }
    fn exit_code(&mut self) -> Option<i64> {
        None
    }
}

impl super::Launcher for Liar {
    fn launch(&self, _number: u32) -> std::io::Result<super::Launched> {
        use std::io::Write;

        use crate::ipc::{self, ToBrowser, ToRenderer};
        let ((browser_in, browser_out), (mut renderer_in, mut renderer_out)) = ipc::duplex();
        let breakers = [browser_out.breaker(), renderer_out.breaker()];
        let cut = self.cut.clone();
        thread::spawn(move || {
            let Ok(Some(ToRenderer::Hello { .. })) =
                ipc::read_message::<ToRenderer>(&mut renderer_in)
            else {
                return;
            };
            let hello = ipc::frame(&ToBrowser::Hello {
                version: ipc::IPC_VERSION,
            })
            .expect("a hello");
            let _ = renderer_out.write_all(&hello);
            loop {
                match ipc::read_message::<ToRenderer>(&mut renderer_in) {
                    Ok(Some(ToRenderer::StartServiceWorker { version, .. })) => {
                        let lie = ipc::frame(&ToBrowser::ServiceWorkerEvaluated {
                            version: version + 1000,
                            listened: Some(Vec::new()),
                            imports: Vec::new(),
                        })
                        .expect("framed");
                        let _ = renderer_out.write_all(&lie);
                    }
                    Ok(Some(_)) => {}
                    _ => {
                        cut.store(true, std::sync::atomic::Ordering::SeqCst);
                        return;
                    }
                }
            }
        });
        Ok(super::Launched {
            from_renderer: Box::new(browser_in),
            to_renderer: Box::new(browser_out),
            log: None,
            process: Box::new(Pipes(breakers)),
        })
    }
}

/// A worker renderer whose version stops, idle, as its install event
/// comes: it says it stopped, then that the event did not run, as a
/// real one does; started again, it runs the event.
struct Crossing {
    starts: Arc<std::sync::atomic::AtomicUsize>,
}

impl super::Launcher for Crossing {
    fn launch(&self, _number: u32) -> std::io::Result<super::Launched> {
        use std::io::Write;

        use crate::ipc::{self, ToBrowser, ToRenderer};
        let ((browser_in, browser_out), (mut renderer_in, mut renderer_out)) = ipc::duplex();
        let breakers = [browser_out.breaker(), renderer_out.breaker()];
        let starts = self.starts.clone();
        thread::spawn(move || {
            let Ok(Some(ToRenderer::Hello { .. })) =
                ipc::read_message::<ToRenderer>(&mut renderer_in)
            else {
                return;
            };
            let mut say = |message: &ToBrowser| {
                let framed = ipc::frame(message).expect("framed");
                let _ = renderer_out.write_all(&framed);
            };
            say(&ToBrowser::Hello {
                version: ipc::IPC_VERSION,
            });
            let mut crossed = false;
            loop {
                match ipc::read_message::<ToRenderer>(&mut renderer_in) {
                    Ok(Some(ToRenderer::StartServiceWorker { version, .. })) => {
                        let first = starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                        if first {
                            say(&ToBrowser::ServiceWorkerEvaluated {
                                version,
                                listened: Some(vec!["install".to_owned()]),
                                imports: Vec::new(),
                            });
                        }
                    }
                    Ok(Some(ToRenderer::ServiceWorkerEvent { version, event, .. })) => {
                        if crossed {
                            say(&ToBrowser::ServiceWorkerEventDone {
                                version,
                                event,
                                ok: true,
                                ran: true,
                            });
                        } else {
                            crossed = true;
                            say(&ToBrowser::ServiceWorkerStopped { version });
                            say(&ToBrowser::ServiceWorkerEventDone {
                                version,
                                event,
                                ok: false,
                                ran: false,
                            });
                        }
                    }
                    Ok(Some(_)) => {}
                    _ => return,
                }
            }
        });
        Ok(super::Launched {
            from_renderer: Box::new(browser_in),
            to_renderer: Box::new(browser_out),
            log: None,
            process: Box::new(Pipes(breakers)),
        })
    }
}

#[test]
fn an_install_event_crossing_its_versions_idle_stop_is_sent_again() {
    // A version stopped idle as its install event came: the browser heard
    // the stop first and failed the event, its "did not run" dropped, so
    // the registration never activated (CI's macOS run of
    // tab_tests::a_renderers_page_registers_a_service_worker_through_the_browser,
    // whose page waited for it).
    let server = TestServer::plain(|_| {
        Reply::with_fields(200, &[("Content-Type", "text/javascript")], b"1")
    });
    let context = crate::Context::new();
    let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _host = super::workers::install(
        &context,
        Arc::new(Crossing {
            starts: starts.clone(),
        }),
    )
    .expect("the first");
    let (sender, receiver) = channel();
    context.service_workers().schedule(
        crate::service_worker::Job {
            kind: crate::service_worker::JobKind::Register,
            key: server.url("/").origin().serialization(),
            scope: server.url("/"),
            script: server.url("/sw.js"),
            update_via_cache: crate::service_worker::UpdateViaCache::Imports,
            force_bypass: false,
            partition: None,
            module: false,
        },
        Box::new(move |settled: crate::service_worker::Settled| {
            let _ = sender.send(settled.outcome);
        }),
    );
    let outcome = receiver.recv_timeout(WAIT).expect("settled");
    assert!(
        matches!(outcome, crate::service_worker::Outcome::Registration(_)),
        "{outcome:?}"
    );
    let key = server.url("/").origin().serialization();
    let state = || {
        context.service_workers().query(&key, |registry| {
            let reg = registry.registration(registry.get(&key, server.url("/").as_str())?)?;
            let version = reg.active.or(reg.waiting).or(reg.installing)?;
            Some(registry.version(version)?.state)
        })
    };
    wait(|| matches!(state(), Some(State::Activated | State::Redundant) | None));
    assert_eq!(state(), Some(State::Activated));
    // Started again for the event sent again.
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn a_worker_renderer_that_answers_for_another_version_is_cut_off() {
    let server = TestServer::plain(|_| {
        Reply::with_fields(200, &[("Content-Type", "text/javascript")], b"1")
    });
    let context = crate::Context::new();
    let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host =
        super::workers::install(&context, Arc::new(Liar { cut: cut.clone() })).expect("the first");
    let (sender, receiver) = channel();
    context.service_workers().schedule(
        crate::service_worker::Job {
            kind: crate::service_worker::JobKind::Register,
            key: server.url("/").origin().serialization(),
            scope: server.url("/"),
            script: server.url("/sw.js"),
            update_via_cache: crate::service_worker::UpdateViaCache::Imports,
            force_bypass: false,
            partition: None,
            module: false,
        },
        Box::new(move |settled: crate::service_worker::Settled| {
            let _ = sender.send(settled.outcome);
        }),
    );
    // Its evaluation fails with it.
    let outcome = receiver.recv_timeout(WAIT).expect("settled");
    assert!(
        matches!(&outcome, crate::service_worker::Outcome::Failed(e) if e.message.ends_with("ServiceWorker script evaluation failed")),
        "{outcome:?}"
    );
    wait(|| cut.load(std::sync::atomic::Ordering::SeqCst));
    wait(|| host.renderers() == 0);
}

/// A version that stops takes its event streams with it, though its
/// renderer never says it gave them up.
#[test]
fn a_stream_its_worker_renderer_never_closes_ends_with_its_version() {
    let server = TestServer::plain(|request| match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"new EventSource('/events?never-closed');",
        ),
        _ => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Content-Length: 1000000\r\n\r\n: quiet\n\n";
            Reply::Pieces(vec![(Duration::ZERO, head.as_bytes().to_vec())])
        }
    });
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let host = super::workers::install(&context, launcher).expect("the first");
    context.service_workers().schedule(
        crate::service_worker::Job {
            kind: crate::service_worker::JobKind::Register,
            key: server.url("/").origin().serialization(),
            scope: server.url("/"),
            script: server.url("/sw.js"),
            update_via_cache: crate::service_worker::UpdateViaCache::Imports,
            force_bypass: false,
            partition: None,
            module: false,
        },
        Box::new(|_| {}),
    );
    let asked = || {
        let requests = server.requests();
        requests.iter().any(|r| r.target.starts_with("/events"))
    };
    wait(asked);
    wait(|| host.in_flight() == 0);
}

#[test]
fn a_version_in_a_worker_renderer_and_a_renderers_page_message_each_other() {
    // M39 step 4: the page a client of the browser's, the version asking
    // as itself; messages both ways through the browser.
    let server = TestServer::plain(|request| {
        match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"self.onactivate = (e) => e.waitUntil(clients.claim());
              self.onmessage = async (e) => {
                const all = await clients.matchAll();
                e.source.postMessage('got ' + e.data.n + ' from ' + e.source.type + ' ' + all.length + ' ' + (all[0].id === e.source.id));
              };",
        ),
        _ => Reply::ok(
            "text/html",
            b"<script>
             (async () => {
               await navigator.serviceWorker.register('sw.js');
               await new Promise(r => { navigator.serviceWorker.oncontrollerchange = r; });
               navigator.serviceWorker.onmessage = (e) => console.log('heard ' + e.data + ' ' + (e.source === navigator.serviceWorker.controller));
               navigator.serviceWorker.controller.postMessage({n: 7});
             })().catch(e => console.log('failed ' + e.name + ': ' + e.message));
             </script>",
        ),
    }
    });
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let host = super::workers::install(&context, launcher.clone()).expect("the first");
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    tab.navigate(server.url("/"));
    let mut lines = Vec::new();
    settle(&mut tab, |tab| {
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        lines
            .iter()
            .any(|l| l.starts_with("heard") || l.starts_with("failed"))
    });
    assert!(
        lines.contains(&"heard got 7 from window 1 true true".to_owned()),
        "{lines:?}"
    );
    assert_eq!(host.renderers(), 1);
}

#[test]
fn a_renderers_controlled_page_has_its_requests_answered_by_a_worker_renderer() {
    // M39 step 5: the page's requests reach the browser, which gives them
    // to the version in its worker renderer; what it does not answer goes
    // to the network.
    let server = TestServer::plain(|request| {
        match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"self.onfetch = (e) => {
                if (e.request.url.endsWith('/made')) e.respondWith(new Response('made by the worker', {headers: {'x-sw': 'yes'}}));
                else if (e.request.url.endsWith('/kept')) e.respondWith(caches.match('/kept'));
              };
              self.oninstall = (e) => e.waitUntil(caches.open('c').then(c => c.put('/kept', new Response('kept at install'))));",
        ),
        "/real" => Reply::ok("text/plain", b"from the network"),
        _ => Reply::ok(
            "text/html",
            b"<script>
             (async () => {
               if (!navigator.serviceWorker.controller) {
                 await navigator.serviceWorker.register('/sw.js');
                 await navigator.serviceWorker.ready;
                 location.reload();
                 return;
               }
               const read = async (path) => { const r = await fetch(path); return (await r.text()) + ' ' + r.headers.get('x-sw'); };
               console.log('answered ' + await read('/made') + ', ' + await read('/kept') + ', ' + await read('/real'));
             })().catch(e => console.log('failed ' + e.name + ': ' + e.message));
             </script>",
        ),
    }
    });
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let host = super::workers::install(&context, launcher.clone()).expect("the first");
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    tab.navigate(server.url("/page"));
    let mut lines = Vec::new();
    settle(&mut tab, |tab| {
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        lines
            .iter()
            .any(|l| l.starts_with("answered") || l.starts_with("failed"))
    });
    assert!(
        lines.contains(
            &"answered made by the worker yes, kept at install null, from the network null"
                .to_owned()
        ),
        "{lines:?}"
    );
    assert_eq!(host.renderers(), 1);
}

#[test]
fn a_renderers_navigation_is_answered_by_a_worker_renderer() {
    // M39 step 6: the browser gives the navigation to the version whose
    // scope it is in; the document it makes is controlled.
    let server = TestServer::plain(|request| {
        match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"self.onfetch = (e) => {
                if (e.request.mode === 'navigate' && e.request.url.endsWith('/made'))
                  e.respondWith(new Response('<p>made</p><script>console.log(\"made page controlled \" + !!navigator.serviceWorker.controller + \" \" + document.querySelector(\"p\").textContent)</scr' + 'ipt>', {headers: {'content-type': 'text/html'}}));
              };",
        ),
        _ => Reply::ok(
            "text/html",
            b"<script>
             (async () => {
               await navigator.serviceWorker.register('/sw.js');
               await navigator.serviceWorker.ready;
               location.href = '/made';
             })().catch(e => console.log('failed ' + e.name + ': ' + e.message));
             </script>",
        ),
    }
    });
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let host = super::workers::install(&context, launcher.clone()).expect("the first");
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    tab.navigate(server.url("/page"));
    let mut lines = Vec::new();
    settle(&mut tab, |tab| {
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        lines
            .iter()
            .any(|l| l.starts_with("made page") || l.starts_with("failed"))
    });
    assert!(
        lines.contains(&"made page controlled true made".to_owned()),
        "{lines:?}"
    );
    // The server never saw it.
    let asked: Vec<String> = server.requests().iter().map(|r| r.target.clone()).collect();
    assert!(!asked.contains(&"/made".to_owned()), "{asked:?}");
    assert_eq!(host.renderers(), 1);
}

/// A server whose page registers a worker and sends a form to the path
/// its query names, `/get` by a link, and whose worker does with each
/// what its name says and then never answers.
fn forms() -> TestServer {
    TestServer::plain(|request| {
        match request.target.as_str() {
        "/sw.js" => Reply::with_fields(
            200,
            &[("Content-Type", "text/javascript")],
            b"const never = new Promise(() => {});
              const ways = {
                '/copy': async (q) => { await fetch(q.url, {method: 'POST', body: await q.text()}); },
                '/elsewhere': async (q) => { await fetch('/log?' + await q.text()); },
                '/told': async (q) => {
                  const pages = await clients.matchAll({includeUncontrolled: true});
                  pages[0].postMessage(await q.text());
                },
                '/reads': async (q) => { await q.text(); await caches.match('/kept'); },
                '/refused': async (q) => { await fetch(q); },
                '/get': async (q) => { await fetch('/log?get'); },
              };
              self.oninstall = () => skipWaiting();
              self.onfetch = (e) => {
                const way = ways[new URL(e.request.url).pathname];
                if (e.request.mode === 'navigate' && way) e.respondWith(way(e.request).then(() => never, (x) => fetch('/log?' + x.name)));
              };",
        ),
        target if target.starts_with("/page") => Reply::ok(
            "text/html",
            b"<form method=post><input name=a value=b></form><script>
              (async () => {
                await navigator.serviceWorker.register('/sw.js');
                await navigator.serviceWorker.ready;
                const to = location.search.slice(1), form = document.forms[0];
                form.action = to;
                if (to === '/get') location.href = to; else form.submit();
              })().catch(e => console.log('failed ' + e.name + ': ' + e.message));
              </script>",
        ),
        target => Reply::ok("text/html", format!("<title>{target}</title>").as_bytes()),
    }
    })
}

/// Waits until the tab's renderer has done what it was asked so far, and
/// has said how its page is since: it answers in turn, and says its state
/// before it takes what comes after an answer.
fn taken_up(tab: &mut RemoteTab) {
    for id in 1..=2 {
        tab.inspect(format!(r#"{{"id":{id},"method":"Page.enable"}}"#));
        settle(tab, |tab| !tab.take_inspected().is_empty());
    }
}

/// Sends the form of `forms` to `way`; what the server was asked of it and
/// of the log, and whether its page was shown, not an error page. Either
/// is reloaded then, left, gone back to and reloaded past the cache: that
/// asks the server nothing of a form, which the page shown says.
fn send_form(way: &str) -> (Vec<String>, bool) {
    let server = forms();
    let context = crate::Context::new();
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let _host = super::workers::install(&context, launcher.clone()).expect("the first");
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    tab.navigate(server.url(&format!("/page?{way}")));
    let to = server.url(way);
    settle(&mut tab, |tab| {
        tab.url() == Some(&to) && *tab.load_state() != crate::LoadState::Loading
    });
    let shown = *tab.load_state() == crate::LoadState::Loaded;
    if way != "/get" {
        tab.reload();
        settle(&mut tab, |tab| tab.title() == "Confirm Form Resubmission");
        tab.navigate(server.url("/after"));
        settle(&mut tab, |tab| tab.title() == "/after");
        tab.go_back();
        settle(&mut tab, |tab| tab.title() == "Confirm Form Resubmission");
        tab.reload_bypassing_cache();
        // The same page again: that it was taken up, and then is over, is
        // heard, or what comes next overtakes it.
        taken_up(&mut tab);
        settle(&mut tab, |tab| {
            tab.title() == "Confirm Form Resubmission"
                && *tab.load_state() != crate::LoadState::Loading
        });
        tab.navigate(server.url("/end"));
        settle(&mut tab, |tab| tab.title() == "/end");
    }
    let asked = server.requests().into_iter().filter_map(|request| {
        let theirs = request.target == way || request.target.starts_with("/log");
        theirs.then(|| {
            let body = String::from_utf8_lossy(&request.body);
            format!("{} {} {body}", request.method, request.target)
                .trim_end()
                .to_owned()
        })
    });
    (asked.collect(), shown)
}

#[test]
fn a_form_its_worker_sent_before_it_stopped_is_not_sent_again() {
    // The worker sends the form's body, then never answers: it is stopped
    // at its event's limit, and the browser sent the form a second time.
    assert_eq!(
        send_form("/copy"),
        (vec!["POST /copy a=b".to_owned()], false)
    );
}

#[test]
fn a_form_its_worker_sent_to_another_address_is_not_sent_again() {
    let logged = vec!["GET /log?a=b".to_owned()];
    assert_eq!(send_form("/elsewhere"), (logged, false));
}

#[test]
fn a_form_its_worker_told_another_document_of_is_not_sent_again() {
    assert_eq!(send_form("/told"), (Vec::new(), false));
}

#[test]
fn a_form_is_sent_when_its_worker_stopped_and_had_sent_nothing() {
    let sent = vec!["POST /reads a=b".to_owned()];
    assert_eq!(send_form("/reads"), (sent, true));
}

#[test]
fn a_page_its_worker_stopped_over_is_asked_for_though_the_worker_sent_something() {
    // A GET changes nothing at the server: the network's answer is shown.
    let asked = vec!["GET /log?get".to_owned(), "GET /get".to_owned()];
    assert_eq!(send_form("/get"), (asked, true));
}

#[test]
fn a_form_is_sent_when_what_its_worker_sent_of_it_was_refused() {
    // A worker's fetch in a navigation's mode ends its renderer, and
    // nothing of it goes out.
    let sent = vec!["POST /refused a=b".to_owned()];
    assert_eq!(send_form("/refused"), (sent, true));
}

/// Sends a message as a worker renderer.
type Say<'a> = &'a mut dyn FnMut(&crate::ipc::ToBrowser);

/// A worker renderer that runs nothing: its version hears fetches, and
/// what each has it say is this function's, with the version, the event
/// and its data; it ends where that is false.
struct Stand(fn(Say, u64, u64, &str) -> bool);

/// Its version stops as a fetch comes to it, and it answers that no more:
/// by what the event's data says, it has sent a message on before, and it
/// ends or stays.
const QUITTER: Stand = Stand(|say, version, _, data| {
    use crate::ipc::ToBrowser;
    if data.contains("sends") {
        say(&ToBrowser::EscapeLeft { view: 0 });
    }
    say(&ToBrowser::ServiceWorkerStopped { version });
    !data.contains("ends") || data.contains("stays")
});

impl super::Launcher for Stand {
    fn launch(&self, _number: u32) -> std::io::Result<super::Launched> {
        use std::io::Write;

        use crate::ipc::{self, ToBrowser, ToRenderer};
        let hears = self.0;
        let ((browser_in, browser_out), (mut renderer_in, mut renderer_out)) = ipc::duplex();
        let breakers = [browser_out.breaker(), renderer_out.breaker()];
        thread::spawn(move || {
            let mut say = |message: &ToBrowser| {
                let framed = ipc::frame(message).expect("framed");
                let _ = renderer_out.write_all(&framed);
            };
            while let Ok(Some(message)) = ipc::read_message::<ToRenderer>(&mut renderer_in) {
                match message {
                    ToRenderer::Hello { .. } => say(&ToBrowser::Hello {
                        version: ipc::IPC_VERSION,
                    }),
                    ToRenderer::StartServiceWorker {
                        version,
                        evaluate: true,
                        ..
                    } => say(&ToBrowser::ServiceWorkerEvaluated {
                        version,
                        listened: Some(vec!["fetch".to_owned()]),
                        imports: Vec::new(),
                    }),
                    ToRenderer::ServiceWorkerEvent { version, event, .. } => {
                        say(&ToBrowser::ServiceWorkerEventDone {
                            version,
                            event,
                            ok: true,
                            ran: true,
                        });
                    }
                    ToRenderer::ServiceWorkerFetch {
                        version,
                        event,
                        data,
                    } if !hears(&mut say, version, event, &data) => return,
                    _ => {}
                }
            }
        });
        Ok(super::Launched {
            from_renderer: Box::new(browser_in),
            to_renderer: Box::new(browser_out),
            log: None,
            process: Box::new(Pipes(breakers)),
        })
    }
}

/// Registers the worker `/sw.js` of `site` for all of it, and waits until
/// its version is active, which it gives.
fn activated(context: &crate::Context, site: &crate::Url) -> u64 {
    let key = site.origin().serialization();
    context.service_workers().schedule(
        crate::service_worker::Job {
            kind: crate::service_worker::JobKind::Register,
            key: key.clone(),
            scope: site.clone(),
            script: site.join("/sw.js").expect("a URL"),
            update_via_cache: crate::service_worker::UpdateViaCache::Imports,
            force_bypass: false,
            partition: None,
            module: false,
        },
        Box::new(|_| {}),
    );
    let active = || {
        context.service_workers().query(&key, |registry| {
            let reg = registry.registration(registry.get(&key, site.as_str())?)?;
            let version = registry.version(reg.active?)?;
            (version.state == State::Activated).then_some(version.id)
        })
    };
    wait(|| active().is_some());
    active().expect("activated")
}

#[test]
fn a_fetch_left_by_a_version_that_stopped_ends_with_its_renderer() {
    // The renderer said its version stopped, and the fetch was left for it
    // to answer: when it was gone before it did, nobody ended the fetch,
    // and its page waited past the event's limit, five minutes.
    let server = TestServer::plain(|_| {
        Reply::with_fields(200, &[("Content-Type", "text/javascript")], b"1")
    });
    let context = crate::Context::new();
    let host = super::workers::install(&context, Arc::new(QUITTER)).expect("the first");
    let version = activated(&context, &server.url("/"));
    for (way, sent) in [
        ("it ends", false),
        ("it sends and ends", true),
        // Alive and idle it is shut down, which ends what it has too.
        ("it stays", false),
        ("it sends and stays", true),
    ] {
        let (sender, receiver) = channel();
        host.fetch(
            version,
            way.to_owned(),
            Box::new(move |responded| {
                let _ = sender.send(responded);
            }),
        );
        let responded = receiver.recv_timeout(WAIT).expect("the fetch ends");
        assert_eq!(
            matches!(responded, crate::service_worker::Responded::Unanswered),
            sent,
            "{way}: {responded:?}"
        );
        wait(|| host.renderers() == 0);
    }
}

/// A page that says where it is and what it reads there.
const SAYS: &[u8] = b"<title>says</title><img src=rel.png><script>
     console.log('says', location.href, origin, document.baseURI, document.cookie, localStorage.who);
     </script>";

/// It answers page loads with a page of its own making that it says came
/// from another site: at once, or once a redirect of its own was followed;
/// or that left its site and came back. The rest is the network's.
const ELSEWHERE: Stand = Stand(|say, version, event, data| {
    let data = devtools::Json::parse(data).expect("an event");
    let asked = data.get("request").and_then(|request| request.get("url"));
    let asked = crate::Url::parse(asked.and_then(|url| url.as_str()).expect("a URL"));
    let asked = asked.expect("a URL");
    let theirs = asked.as_str().replace("//a.localhost", "//b.localhost");
    let theirs = crate::Url::parse(&theirs).expect("a URL");
    let (status, url_list) = match asked.path_str().as_str() {
        "/one" => (200, vec![theirs]),
        "/two" => (302, vec![theirs]),
        "/back" => (200, vec![asked.clone(), theirs, asked.clone()]),
        _ => (0, Vec::new()),
    };
    let mut headers = net::HeaderList::new();
    headers.append(b"Content-Type", b"text/html");
    headers.append(b"Location", b"/one");
    let response = (status != 0).then(|| {
        Box::new(net::Response {
            url_list,
            status,
            status_message: Vec::new(),
            mime_type: net::mime::extract_mime_type(&headers),
            headers,
            body: SAYS.to_vec(),
            // As a fetch of this machine's server says; from nowhere known
            // it is the public network's, whose page asks for leave first.
            address_space: Some(net::AddressSpace::Loopback),
            response_type: net::ResponseType::Basic,
            cors_exposed: Vec::new(),
            protocol: None,
        })
    });
    say(&crate::ipc::ToBrowser::ServiceWorkerResponded {
        version,
        event,
        answer: if response.is_some() { 2 } else { 0 },
        response,
        ran: true,
    });
    true
});

#[test]
fn a_page_load_a_worker_answers_is_at_the_address_asked_for() {
    // Two sites, each with a cookie and a stored name of its own.
    let server = TestServer::plain(|request| {
        let host = request.header("Host").unwrap_or_default();
        let who = host.split('.').next().unwrap_or_default();
        match request.target.as_str() {
            "/sw.js" => Reply::with_fields(200, &[("Content-Type", "text/javascript")], b"1"),
            "/first" => Reply::with_fields(
                200,
                &[
                    ("Content-Type", "text/html"),
                    ("Set-Cookie", &format!("who={who}")),
                ],
                format!("<title>{who}</title><script>localStorage.who = '{who}'</script>")
                    .as_bytes(),
            ),
            target if target.starts_with("/framing") => Reply::ok(
                "text/html",
                format!("<iframe src='{}'></iframe>", &target["/framing".len()..]).as_bytes(),
            ),
            _ => Reply::ok("text/plain", b""),
        }
    });
    let at = |site: &str, path: &str| {
        let url = format!("http://{site}.localhost:{}{path}", server.port());
        crate::Url::parse(&url).expect("a URL")
    };
    let context = crate::Context::new();
    let _host = super::workers::install(&context, Arc::new(ELSEWHERE)).expect("the first");
    let launcher = Arc::new(ThreadLauncher::with_fonts(fonts()));
    let mut tab = RemoteTab::in_context(launcher, fonts(), &context);
    tab.set_scripting(true);
    for site in ["b", "a"] {
        tab.navigate(at(site, "/first"));
        settle(&mut tab, |tab| {
            tab.title() == site && *tab.load_state() == crate::LoadState::Loaded
        });
    }
    activated(&context, &at("a", "/"));
    let own = at("a", "/").origin().serialization();
    for path in ["/one", "/two", "/framing/one", "/framing/two"] {
        let before = server.requests().len();
        tab.navigate(at("a", path));
        let mut lines = Vec::new();
        let image = || {
            let asked = server.requests().into_iter().skip(before);
            let mut asked = asked.filter(|request| request.target == "/rel.png");
            asked
                .next()
                .map(|image| image.header("Host").map(str::to_owned))
        };
        settle(&mut tab, |tab| {
            // A frame's line says first whose it is.
            lines.extend(tab.take_console().into_iter().map(|entry| {
                let said = entry.text.rsplit("] ").next();
                said.unwrap_or_default().to_owned()
            }));
            !lines.is_empty()
        });
        // Where the redirect led is the address of the request it made.
        assert_eq!(
            lines,
            [format!("says {own}/one {own} {own}/one who=a a")],
            "{path}"
        );
        settle(&mut tab, |_| image().is_some());
        assert_eq!(
            image().flatten().as_deref(),
            own.strip_prefix("http://"),
            "{path}"
        );
        // One renderer shows it, its own site's, and the tab says so.
        let shown = tab.shown_renderer();
        let sites: Vec<_> = tab
            .renderers()
            .into_iter()
            .filter(|(n, _)| Some(*n) == shown)
            .collect();
        assert!(
            matches!(&sites[..], [(_, Some(site))] if site.contains("a.localhost")),
            "{path}: {sites:?}"
        );
        assert!(
            tab.frame_roots().is_empty(),
            "{path}: {:?}",
            tab.frame_roots()
        );
        let top = if path == "/two" { "/one" } else { path };
        assert_eq!(tab.url(), Some(&at("a", top)), "{path}");
    }
    // One that left the site on its way is an error.
    tab.navigate(at("a", "/back"));
    let mut lines = Vec::new();
    settle(&mut tab, |tab| {
        lines.extend(tab.take_console().into_iter().map(|entry| entry.text));
        tab.url() == Some(&at("a", "/back")) && *tab.load_state() != crate::LoadState::Loading
    });
    assert_eq!(lines, Vec::<String>::new());
    assert_ne!(*tab.load_state(), crate::LoadState::Loaded);
}
