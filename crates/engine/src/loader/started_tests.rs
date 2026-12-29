//! Who started a navigation: one a page starts is that page's wherever
//! its server then sends it, so that the site it ends at is told so and
//! gets no `SameSite=Strict` cookie; the user's own has them all. No
//! redirect leaves the web, whoever began it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use net::Url;
use net::test_server::{Reply, TestServer};

use super::tests::load_all;
use crate::testing::*;
use crate::{Engine, LoadError, LoadState, NetworkError};

/// Every site's pages. `/set` sets cookies. `/once` and the pages under it
/// are a page the first time, and from then on a redirect: to the bank's
/// `/landing`, or to what follows `/once/to/`. Each has a worker, so that
/// the back-forward cache keeps none and going back fetches it again.
fn sites() -> TestServer {
    let asked = Mutex::new(HashMap::<String, usize>::new());
    TestServer::plain(move |request| {
        let host = request.header("Host").unwrap_or_default();
        let port = host.rsplit(':').next().unwrap_or_default();
        let bank = format!("http://bank.localhost:{port}/landing");
        let path = request.target.as_str();
        let times = {
            let mut asked = asked.lock().unwrap();
            let times = asked.entry(path.to_owned()).or_default();
            *times += 1;
            *times
        };
        let page = |body: &str| {
            html(&format!(
                "<script>window.worker = new Worker(URL.createObjectURL(\
                 new Blob(['setInterval(() => {{}}, 1000)'])))</script>{body}"
            ))
        };
        match path {
            "/set" => Reply::with_fields(
                200,
                &[
                    ("Content-Type", "text/html"),
                    ("Cache-Control", "no-store"),
                    ("Set-Cookie", "lax=1; SameSite=Lax"),
                    ("Set-Cookie", "strict=1; SameSite=Strict"),
                ],
                b"<p>set</p>",
            ),
            "/framing" => page(&format!(
                "<iframe src=http://evil.localhost:{port}/once/reloads></iframe>"
            )),
            _ if path.starts_with("/once") && times > 1 => {
                let to = path.strip_prefix("/once/to/").unwrap_or(&bank);
                Reply::with_fields(302, &[("Location", to), ("Cache-Control", "no-store")], b"")
            }
            "/once/reloads" => {
                page("<script>onload = () => setTimeout(() => location.reload())</script>")
            }
            _ => page("<p>a page</p>"),
        }
    })
}

fn at(server: &TestServer, host: &str, path: &str) -> Url {
    Url::parse(&format!("http://{host}.localhost:{}{path}", server.port())).unwrap()
}

/// What the last request for `path` said: its cookies, where it came from
/// and whether the user's activation started it.
fn said(server: &TestServer, path: &str) -> [Option<String>; 3] {
    let request = server
        .requests()
        .into_iter()
        .rev()
        .find(|request| request.target == path)
        .unwrap_or_else(|| panic!("a request for {path}"));
    ["Cookie", "Sec-Fetch-Site", "Sec-Fetch-User"]
        .map(|name| request.header(name).map(str::to_owned))
}

fn some(values: [Option<&str>; 3]) -> [Option<String>; 3] {
    values.map(|value| value.map(str::to_owned))
}

/// A tab with the bank's cookies.
fn with_cookies(server: &TestServer) -> Tab {
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    load_all(&mut tab, at(server, "bank", "/set"));
    tab
}

/// Takes results and runs the tasks due, a script's way back and a timer
/// among them, until `done`.
#[track_caller]
fn until(tab: &mut Tab, mut done: impl FnMut(&Engine) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        tab.engine.poll_network();
        tab.engine.run_tasks();
        if done(&tab.engine) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "what is waited for comes in time"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Until the tab shows `url`, loaded.
#[track_caller]
fn shows(tab: &mut Tab, url: &Url) {
    until(tab, |engine| {
        engine.url() == Some(url) && engine.load_state() == &LoadState::Loaded
    });
}

#[track_caller]
fn landed(tab: &mut Tab, server: &TestServer) {
    shows(tab, &at(server, "bank", "/landing"));
}

#[test]
fn a_page_that_loads_itself_again_is_who_asked_wherever_its_server_sends_it() {
    for script in ["location.reload()", "history.go(0)", "history.back()"] {
        let server = sites();
        let mut tab = with_cookies(&server);
        load_all(&mut tab, at(&server, "evil", "/once"));
        if script == "history.back()" {
            load_all(&mut tab, at(&server, "evil", "/next"));
        }
        tab.engine.run_classic(script);
        landed(&mut tab, &server);
        assert_eq!(
            said(&server, "/landing"),
            some([Some("lax=1"), Some("cross-site"), None]),
            "{script}"
        );
        assert_eq!(
            said(&server, "/once"),
            some([None, Some("same-origin"), None]),
            "{script}: its own site, asked first"
        );
    }
}

#[test]
fn a_page_of_a_site_that_loads_itself_again_has_all_its_cookies() {
    let server = sites();
    let mut tab = with_cookies(&server);
    load_all(&mut tab, at(&server, "bank", "/once"));
    tab.engine.run_classic("location.reload()");
    landed(&mut tab, &server);
    assert_eq!(
        said(&server, "/landing"),
        some([Some("lax=1; strict=1"), Some("same-origin"), None])
    );
}

#[test]
fn a_site_that_goes_back_to_its_own_page_is_not_signed_out() {
    // An address typed, a link within the site, back by its script, the
    // page not kept: fetched again with all the site's cookies.
    let server = sites();
    let mut tab = with_cookies(&server);
    let first = at(&server, "bank", "/first");
    load_all(&mut tab, first.clone());
    tab.engine.run_classic("location.href = '/second'");
    let second = at(&server, "bank", "/second");
    shows(&mut tab, &second);
    tab.engine.run_classic("history.back()");
    shows(&mut tab, &first);
    let asked = server.requests();
    let asked = asked.iter().filter(|request| request.target == "/first");
    assert_eq!(asked.count(), 2, "the page was not kept");
    assert_eq!(
        said(&server, "/first")[0].as_deref(),
        Some("lax=1; strict=1")
    );
}

#[test]
fn the_users_own_reload_and_way_back_have_all_the_cookies() {
    for back in [false, true] {
        let server = sites();
        let mut tab = with_cookies(&server);
        load_all(&mut tab, at(&server, "bank", "/once"));
        if back {
            load_all(&mut tab, at(&server, "bank", "/next"));
            tab.engine.go_back();
        } else {
            tab.engine.reload();
        }
        landed(&mut tab, &server);
        assert_eq!(
            said(&server, "/landing"),
            some([Some("lax=1; strict=1"), Some("none"), Some("?1")]),
            "back: {back}"
        );
    }
}

#[test]
fn a_frame_that_reloads_itself_is_not_the_page_around_it() {
    // The frame's request without an origin was its container's: the
    // bank's own, in a page of the bank's.
    let server = sites();
    let mut tab = with_cookies(&server);
    tab.engine.navigate(at(&server, "bank", "/framing"));
    until(&mut tab, |_| {
        let asked = server.requests();
        asked.iter().any(|request| request.target == "/landing")
    });
    assert_eq!(
        said(&server, "/landing"),
        some([None, Some("cross-site"), None])
    );
}

#[test]
fn a_new_tab_is_the_page_s_that_opened_it() {
    // The engine alone; the tab's renderer is the service's tests'.
    for (host, cookies, site) in [
        ("evil", "lax=1", "cross-site"),
        ("bank", "lax=1; strict=1", "same-origin"),
    ] {
        let server = sites();
        let mut tab = with_cookies(&server);
        let landing = at(&server, "bank", "/landing");
        let opener = at(&server, host, "/").origin();
        tab.engine.navigate_opened(landing, opener);
        landed(&mut tab, &server);
        assert_eq!(
            said(&server, "/landing"),
            some([Some(cookies), Some(site), Some("?1")]),
            "{host}"
        );
    }
}

#[test]
fn no_reload_is_sent_out_of_the_web_whoever_asked() {
    for to in [
        "file:///C:/Windows/win.ini",
        "about:settings",
        "about:blank",
        "data:text/html,here",
    ] {
        for scripted in [true, false] {
            let server = sites();
            let mut tab = Tab::new();
            tab.engine.set_scripting(true);
            let page = at(&server, "evil", &format!("/once/to/{to}"));
            load_all(&mut tab, page.clone());
            if scripted {
                tab.engine.run_classic("location.reload()");
            } else {
                tab.engine.reload();
            }
            tab.wait_until(|engine| matches!(engine.load_state(), LoadState::Failed(_)));
            assert_eq!(
                tab.engine.load_state(),
                &LoadState::Failed(LoadError::Network(NetworkError::BadRedirect)),
                "{to}, by a script: {scripted}"
            );
            assert_eq!(tab.engine.url(), Some(&page), "{to}");
        }
    }
}
