//! What a page's scripts read as another takes its place: the last ones
//! of the page left (`pagehide`, `visibilitychange`, `unload`) and the
//! first ones of the page on its way, before it is shown. Each reads of
//! itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use net::test_server::{Reply, TestServer};

use super::tests::load_all;
use crate::testing::*;
use crate::zoom::{Zoom, Zooms, key_of};
use crate::{Button, Engine, FrameTime, LoadError, LoadState, Url};

/// A page that scrolls both ways, with a scroller in it, whose scripts
/// say where they are, on what and what they read there: as it is parsed,
/// and as it is left or shown.
const TELLS: &str = "<!DOCTYPE html>\
    <style>body { margin: 0; width: 3000px; height: 3000px }\
      #box { width: 50px; height: 50px; overflow: scroll }\
      #box div { width: 400px; height: 900px }</style>\
    <div id=box><div></div></div>\
    <script>\
    const tell = when => console.log(location.pathname, when, \
      'at', scrollX, scrollY, box.scrollTop, \
      'state', JSON.stringify(history.state), history.scrollRestoration, \
      'fonts', document.fonts.size, document.fonts.status, \
      'zoom', devicePixelRatio, 'used', navigator.userActivation.hasBeenActive);\
    tell('parsed');\
    addEventListener('pagehide', () => tell('pagehide'));\
    addEventListener('unload', () => tell('unload'));\
    addEventListener('pageshow', e => { if (e.persisted) tell('again') });\
    document.addEventListener('visibilitychange', () => tell(document.visibilityState));\
    </script>";

/// What keeps a page out of the back-forward cache.
const NOT_KEPT: &str =
    "<script>window.worker = new Worker('data:text/javascript,setInterval(() => {}, 50)')</script>";

/// A server of [`TELLS`] at every path, kept by the cache or not.
fn telling(kept: bool) -> TestServer {
    serve(move |path| match path {
        "/favicon.ico" => None,
        _ if kept => Some(html(TELLS)),
        _ => Some(html(&format!("{TELLS}{NOT_KEPT}"))),
    })
}

fn tab() -> Tab {
    let mut tab = Tab::new();
    tab.engine.set_scripting(true);
    tab
}

fn lines(tab: &mut Tab) -> Vec<String> {
    let console = tab.engine.take_console();
    console.into_iter().map(|entry| entry.text).collect()
}

/// A frame of 200 by 100 with every scroll at its end.
fn frame(tab: &mut Tab, seconds: u64) {
    let now = Duration::from_secs(seconds);
    let time = FrameTime {
        now,
        deadline: now + Duration::from_millis(16),
    };
    tab.engine.frame_at(200, 100, time);
}

/// The page shown scrolled to `(x, y)`, its scroller to `inner`, and its
/// entry's state `state`.
fn put(tab: &mut Tab, (x, y): (f32, f32), inner: u32, state: &str) {
    frame(tab, 0);
    tab.engine.evaluate_script(&format!(
        "scrollTo({x}, {y}); box.scrollTop = {inner}; history.replaceState('{state}', '')"
    ));
    frame(tab, 10);
}

/// Waits until `url` is shown and loaded.
fn arrive(tab: &mut Tab, url: &Url) {
    tab.wait_until(|engine| {
        incoming(engine).is_none()
            && engine.url() == Some(url)
            && engine.load_state() == &LoadState::Loaded
    });
}

/// `url` by the host's other name, which has a zoom of its own.
fn as_localhost(url: &Url) -> Url {
    Url::parse(&url.as_str().replace("127.0.0.1", "localhost")).expect("a URL")
}

#[test]
fn a_page_left_and_the_one_on_its_way_read_of_themselves() {
    // One page has it all: scrolled, a scroller in it scrolled, a state, a
    // scroll restoration mode, a font, a zoom of its host's and the user's
    // click. The other has none of it, then a place and a state of its own.
    // Kept or not when it is left.
    for kept in [true, false] {
        let (ours, theirs) = (telling(true), telling(kept));
        let (ours, theirs) = (ours.url("/ours"), as_localhost(&theirs.url("/theirs")));
        let mut zooms = Zooms::default();
        zooms.set(&key_of(&theirs), Zoom::of(200).expect("a step"));
        let mut tab = tab();
        tab.engine.share_zooms(Arc::new(Mutex::new(zooms)));
        load_all(&mut tab, theirs.clone());
        put(&mut tab, (90.0, 700.0), 120, "theirs");
        tab.engine.evaluate_script(
            "history.scrollRestoration = 'manual';\
             document.fonts.add(new FontFace('Theirs', 'local(none)'))",
        );
        tab.engine.pointer_move(150.0, 80.0);
        tab.engine.pointer_down(150.0, 80.0, Button::Primary, 1);
        tab.engine.pointer_up(150.0, 80.0, Button::Primary, 1);
        frame(&mut tab, 20);
        tab.engine.evaluate_script("tell('now')");
        let all = "at 90 700 120 state \"theirs\" manual fonts 1 loaded zoom 2 used true";
        assert_eq!(
            lines(&mut tab).last(),
            Some(&format!("/theirs now {all}")),
            "all is set"
        );

        // Ours on its way, read before it is shown.
        load_all(&mut tab, ours.clone());
        // The console gives first what a page left said.
        let mut said = vec![
            format!("/theirs pagehide {all}"),
            format!("/theirs hidden {all}"),
        ];
        if !kept {
            said.push(format!("/theirs unload {all}"));
        }
        said.push(
            "/ours parsed at 0 0 0 state null auto fonts 0 loaded zoom 1 used false".to_owned(),
        );
        assert_eq!(lines(&mut tab), said, "kept {kept}");

        // And as it is left, going back to theirs.
        put(&mut tab, (5.0, 30.0), 7, "ours");
        tab.engine.go_back();
        arrive(&mut tab, &theirs);
        let own = "at 5 30 7 state \"ours\" auto fonts 0 loaded zoom 1 used false";
        let mut said = vec![
            format!("/ours pagehide {own}"),
            format!("/ours hidden {own}"),
        ];
        if kept {
            // Theirs, shown again whole, reads of itself at once.
            said.push(format!("/theirs visible {all}"));
            said.push(format!("/theirs again {all}"));
        } else {
            // Made anew: its entry's state and mode, and nothing else.
            let anew = "at 0 0 0 state \"theirs\" manual fonts 0 loaded zoom 2 used false";
            said.push(format!("/theirs parsed {anew}"));
        }
        assert_eq!(lines(&mut tab), said, "kept {kept}");
    }
}

#[test]
fn a_page_left_reads_its_own_position_and_state_whatever_way_it_is_left() {
    type Leave = fn(&mut Tab, &Url);
    let ways: [(&str, &str, Leave); 5] = [
        ("an address", "/other", |tab, to| {
            tab.engine.navigate(to.clone())
        }),
        ("a link", "/other", |tab, to| {
            tab.engine.evaluate_script(&format!(
                "const a = document.createElement('a'); a.href = '{to}';\
                 document.body.append(a); a.click()"
            ));
        }),
        ("a reload", "/one", |tab, _| tab.engine.reload()),
        ("back", "/before", |tab, _| tab.engine.go_back()),
        ("forward", "/after", |tab, _| tab.engine.go_forward()),
    ];
    for kept in [true, false] {
        for (way, to, leave) in ways {
            let server = telling(kept);
            let mut tab = tab();
            load_all(&mut tab, server.url("/before"));
            put(&mut tab, (11.0, 70.0), 3, "before");
            load_all(&mut tab, server.url("/one"));
            put(&mut tab, (0.0, 0.0), 0, "first");
            load_all(&mut tab, server.url("/after"));
            put(&mut tab, (22.0, 90.0), 4, "after");
            tab.engine.go_back();
            arrive(&mut tab, &server.url("/one"));
            put(&mut tab, (44.0, 500.0), 8, "one");
            // Read of its entry at each call, where the state is not.
            tab.engine
                .evaluate_script("history.scrollRestoration = 'manual'");
            lines(&mut tab);
            leave(&mut tab, &server.url(to));
            // A reload is of the same address, and begins with its fetch.
            tab.wait_until(|engine| engine.navigation.is_none() && !engine.fetching());
            arrive(&mut tab, &server.url(to));
            let own = "at 44 500 8 state \"one\" manual fonts 0 loaded zoom 1 used false";
            let mut expected = vec![format!("/one pagehide {own}"), format!("/one hidden {own}")];
            if !kept || way == "a reload" {
                expected.push(format!("/one unload {own}"));
            }
            let said: Vec<String> = lines(&mut tab)
                .into_iter()
                .filter(|line| line.starts_with("/one ") && !line.starts_with("/one parsed"))
                .collect();
            assert_eq!(said, expected, "{way}, kept {kept}");
        }
    }
}

#[test]
fn a_page_first_asking_for_its_state_as_it_is_left_reads_its_own() {
    // A page keeps its state once it has read it: this one has not.
    let server = serve(|path| match path {
        "/first" => Some(html("<script>history.replaceState('first', '')</script>")),
        "/asks" => Some(html(
            "<script>addEventListener('pagehide', () => console.log('state', history.state))\
             </script>",
        )),
        _ => None,
    });
    let mut tab = tab();
    load_all(&mut tab, server.url("/first"));
    load_all(&mut tab, server.url("/asks"));
    tab.engine.go_back();
    arrive(&mut tab, &server.url("/first"));
    assert_eq!(lines(&mut tab), ["state null"]);
}

#[test]
fn a_frames_document_left_or_removed_reads_its_own_position() {
    for (way, script) in [
        ("another address", "f.src = '/other'"),
        ("its own script", "f.contentWindow.location = '/other'"),
        ("removed", "f.remove()"),
    ] {
        let server = serve(|path| match path {
            "/page" => Some(html(
                "<body style='margin: 0; height: 2000px'>\
                 <iframe id=f src=/framed width=100 height=80></iframe>",
            )),
            "/framed" | "/other" => Some(html(TELLS)),
            _ => None,
        });
        let mut tab = tab();
        load_all(&mut tab, server.url("/page"));
        let loaded = |engine: &Engine| {
            engine.load_state() == &LoadState::Loaded
                && !engine.fetching()
                && engine.frames_settled()
        };
        tab.wait_until(loaded);
        frame(&mut tab, 0);
        tab.engine.evaluate_script(
            "scrollTo(0, 33); f.contentWindow.scrollTo(12, 340);\
             f.contentWindow.history.replaceState('framed', '')",
        );
        frame(&mut tab, 10);
        lines(&mut tab);
        tab.engine.evaluate_script(script);
        let mut said = tab.run_until(|_| true);
        tab.wait_until(loaded);
        said.extend(lines(&mut tab));
        let said: Vec<String> = said
            .into_iter()
            .filter(|line| line.contains("/framed pagehide") || line.contains("/framed unload"))
            .collect();
        assert_eq!(said.len(), 2, "{way}: {said:?}");
        for line in said {
            assert!(
                line.contains(" at 12 340 0 state \"framed\" "),
                "{way}: {line}"
            );
        }
    }
}

#[test]
fn a_page_that_keeps_its_place_as_it_is_left_comes_back_to_it() {
    // As sites do it, their scroll restoration their own: a page the
    // cache does not keep, so loaded anew.
    let server = serve(|path| match path {
        "/list" => Some(html(&format!(
            "<!DOCTYPE html><body style='margin: 0; height: 3000px'>{NOT_KEPT}<script>\
             history.scrollRestoration = 'manual';\
             addEventListener('pagehide', () => sessionStorage.setItem('at', scrollY));\
             addEventListener('load', () => scrollTo(0, sessionStorage.getItem('at') || 0));\
             </script>"
        ))),
        "/item" => Some(html("<body style='margin: 0; height: 9000px'>")),
        _ => None,
    });
    let mut tab = tab();
    load_all(&mut tab, server.url("/list"));
    frame(&mut tab, 0);
    tab.engine.evaluate_script("scrollTo(0, 640)");
    frame(&mut tab, 10);
    load_all(&mut tab, server.url("/item"));
    frame(&mut tab, 20);
    tab.engine.evaluate_script("scrollTo(0, 80)");
    frame(&mut tab, 30);
    tab.engine.go_back();
    arrive(&mut tab, &server.url("/list"));
    frame(&mut tab, 40);
    assert_eq!(tab.engine.scroll_y(), 640.0);
}

#[test]
fn a_page_left_or_on_its_way_measures_in_its_own_faces() {
    // Both name one face, and only one page has it: whether a canvas's
    // text is in it, every glyph a square.
    const MEASURES: &str = "<canvas id=c></canvas><script>\
        const x = c.getContext('2d');\
        x.font = '50px Square, serif';\
        const tell = when => console.log(location.pathname, when, x.measureText('A').width === 50);\
        tell('parsed');\
        addEventListener('pagehide', () => tell('pagehide'));\
        addEventListener('pageshow', e => { if (e.persisted) tell('again') });\
        </script>";
    let server = serve(|path| match path {
        "/without" => Some(html(MEASURES)),
        "/with" => Some(html(&format!(
            "<style>@font-face {{ font-family: Square; src: url(a.ttf) }}</style>{MEASURES}\
             <script>document.fonts.load('50px Square').then(() => tell('loaded'))</script>"
        ))),
        "/a.ttf" => Some(Reply::ok(
            "font/ttf",
            include_bytes!("../../tests/wpt/fonts/Ahem.ttf"),
        )),
        _ => None,
    });
    let mut tab = tab();
    load_all(&mut tab, server.url("/with"));
    let said = tab.run_until(|lines| lines.len() == 2);
    assert_eq!(said, ["/with parsed false", "/with loaded true"]);
    load_all(&mut tab, server.url("/without"));
    assert_eq!(
        lines(&mut tab),
        ["/with pagehide true", "/without parsed false"]
    );
    tab.engine.go_back();
    arrive(&mut tab, &server.url("/with"));
    assert_eq!(
        lines(&mut tab),
        ["/without pagehide false", "/with again true"]
    );
}

#[test]
fn a_page_left_for_one_kept_reads_its_own_styles() {
    // The changes no frame has styled are its own too, though the count
    // of takes that says whose they are is the same for both.
    let server = serve(|path| match path {
        "/kept" => Some(html("<p id=p>one</p>")),
        "/left" => Some(html(
            "<style>.on { color: red }</style><p id=p>two</p><script>\
             addEventListener('pagehide', () => console.log(getComputedStyle(p).color));\
             </script>",
        )),
        _ => None,
    });
    let change = |engine: &mut Engine, name: &str, value: &str| {
        let p = by_id(engine, "p");
        engine.mutate(|document| document.set_attribute(p, name, value).unwrap());
    };
    let takes = |engine: &Engine| engine.shown.document.drains();
    let mut tab = tab();
    load_all(&mut tab, server.url("/kept"));
    for n in 0..100 {
        change(&mut tab.engine, "data-n", &n.to_string());
    }
    frame(&mut tab, 0);
    let kept = takes(&tab.engine);
    load_all(&mut tab, server.url("/left"));
    let mut n = 0;
    while takes(&tab.engine) + 1 < kept {
        change(&mut tab.engine, "data-n", &n.to_string());
        n += 1;
    }
    frame(&mut tab, 10);
    change(&mut tab.engine, "class", "on");
    assert_eq!(takes(&tab.engine), kept, "the counts are equal");
    tab.engine.go_back();
    arrive(&mut tab, &server.url("/kept"));
    assert_eq!(lines(&mut tab), ["rgb(255, 0, 0)"]);
    assert_eq!(takes(&tab.engine), kept, "and were as it was left");
}

#[test]
fn a_page_on_its_way_has_the_scripting_of_its_own_sandbox() {
    // The page shown runs no scripts, by its policy; the next one does,
    // and its first script and its styles say so before it is shown.
    let server = serve(|path| match path {
        "/still" => Some(Reply::with_fields(
            200,
            &[
                ("Content-Type", "text/html"),
                ("Content-Security-Policy", "sandbox allow-same-origin"),
            ],
            b"<p>still",
        )),
        "/next" => Some(html(
            "<head><script>console.log(matchMedia('(scripting: enabled)').matches)</script>",
        )),
        _ => None,
    });
    let mut tab = tab();
    load_all(&mut tab, server.url("/still"));
    lines(&mut tab);
    load_all(&mut tab, server.url("/next"));
    assert_eq!(lines(&mut tab), ["true"]);
}

#[test]
fn a_frame_of_a_page_left_keeps_what_it_stores_as_it_goes() {
    // Its storage is by the page it is in, which is still that one.
    let server = serve(|path| match path {
        "/page" | "/page?again" => Some(html("<iframe src=/framed></iframe>")),
        "/framed" => Some(html(
            "<script>console.log('stored', localStorage.at, sessionStorage.at);\
             addEventListener('pagehide', () => {\
               localStorage.at = sessionStorage.at = 'left'; console.log('in') })\
             </script>",
        )),
        "/next" => Some(html("<p>next")),
        _ => None,
    });
    let mut tab = tab();
    let mut show = |url: Url| {
        load_all(&mut tab, url);
        tab.wait_until(|engine| {
            engine.load_state() == &LoadState::Loaded && engine.frames_settled()
        });
        let framed = lines(&mut tab).into_iter();
        framed
            .map(|line| line.split_once("] ").expect("a frame's line").1.to_owned())
            .collect::<Vec<_>>()
    };
    let page = server.url("/page");
    assert_eq!(show(page.clone()), ["stored undefined undefined"]);
    // The next page is another host's: `localhost` against `127.0.0.1`.
    assert_eq!(show(as_localhost(&server.url("/next"))), ["in"]);
    let again = Url::parse(&format!("{page}?again")).expect("a URL");
    assert_eq!(show(again), ["stored left left"]);
}

#[test]
fn a_javascript_address_asked_for_as_a_page_is_left_runs_in_no_other() {
    // A frame of the page left, of its origin or another, asks for one at
    // the top as it goes; the next page is of either origin.
    let asks = [
        "top.location = SAYS",
        "top.location.replace(SAYS)",
        "held.href = SAYS",
        "a.click()",
        "form.submit()",
        "form.requestSubmit()",
    ];
    for (ask, kept, framed, next) in asks.iter().flat_map(|&ask| {
        [true, false].into_iter().flat_map(move |kept| {
            [(false, false), (false, true), (true, false), (true, true)]
                .map(|(framed, next)| (ask, kept, framed, next))
        })
    }) {
        let server = serve(move |path| match path {
            "/page" => Some(html(&format!(
                "<iframe id=f></iframe><script>f.src = {} + '/framed'</script>{}",
                match framed {
                    true => "'http://localhost:' + location.port",
                    false => "location.origin",
                },
                if kept { "" } else { NOT_KEPT },
            ))),
            "/framed" => Some(html(&format!(
                "<a id=a target=_top>a</a><form id=form target=_top></form><script>\
                 const SAYS = 'javascript:void console.log(\"ran at \" + location.pathname)';\
                 const held = top.location;\
                 a.href = form.action = SAYS;\
                 location = SAYS;\
                 addEventListener('pagehide', () => {{ console.log('asks'); {ask} }})</script>"
            ))),
            "/next" => Some(html("<title>next</title><script>1</script>")),
            _ => None,
        });
        let mut tab = tab();
        let loaded =
            |engine: &Engine| engine.load_state() == &LoadState::Loaded && engine.frames_settled();
        load_all(&mut tab, server.url("/page"));
        tab.wait_until(loaded);
        // It runs in the frame that asks for it at itself.
        let ran = format!(
            "[frame {}] ran at /framed",
            match framed {
                true => as_localhost(&server.url("/framed")),
                false => server.url("/framed"),
            }
        );
        assert_eq!(tab.run_until(|lines| !lines.is_empty()), [ran]);
        let to = server.url("/next");
        load_all(&mut tab, if next { as_localhost(&to) } else { to });
        let mut said = lines(&mut tab);
        // What it asked for would run in a task.
        for _ in 0..5 {
            tab.engine.run_tasks();
            tab.engine.poll_network();
            said.extend(lines(&mut tab));
        }
        let at = format!("{ask}, kept {kept}, framed {framed}, next {next}: {said:?}");
        assert!(said.iter().any(|line| line.ends_with("] asks")), "{at}");
        assert!(!said.iter().any(|line| line.contains("ran at")), "{at}");
        assert_eq!(
            tab.engine.url().map(Url::path_str).as_deref(),
            Some("/next")
        );
    }
}

#[test]
fn a_javascript_address_come_from_another_frame_runs_nowhere() {
    // None is ever sent; one that came all the same is no script here.
    let server = serve(|path| match path {
        "/page" => Some(html("<title>page</title><script>1</script>")),
        _ => None,
    });
    for replace in [true, false] {
        let mut tab = tab();
        load_all(&mut tab, server.url("/page"));
        let origin = tab.engine.shown.page.origin().clone();
        let says = Url::parse("javascript:console.log('ran')").expect("a URL");
        tab.engine
            .navigate_other(tab.engine.frame.id, says, replace, None, origin);
        tab.engine.poll_network();
        tab.engine.run_tasks();
        tab.wait_until(|engine| engine.navigation.is_none() && !engine.fetching());
        assert_eq!(lines(&mut tab), [""; 0]);
        let refused = LoadError::Network(net::NetworkError::BadScheme("javascript".to_owned()));
        assert_eq!(tab.engine.load_state(), &LoadState::Failed(refused));
    }
}

#[test]
fn a_page_shown_again_is_its_frames_parent_again() {
    let server = serve(|path| match path {
        "/page" => Some(html(
            "<title>page</title><iframe name=f src=/framed></iframe>",
        )),
        "/framed" => Some(html(
            "<script>addEventListener('pageshow', () => setTimeout(() => console.log(parent.document.title)))\
             </script>",
        )),
        "/next" => Some(html("<title>next</title><script>1</script>")),
        _ => None,
    });
    let mut tab = tab();
    let page = server.url("/page");
    let loaded =
        |engine: &Engine| engine.load_state() == &LoadState::Loaded && engine.frames_settled();
    load_all(&mut tab, page.clone());
    tab.wait_until(loaded);
    load_all(&mut tab, server.url("/next"));
    tab.engine.go_back();
    arrive(&mut tab, &page);
    let line = format!("[frame {}] page", server.url("/framed"));
    // A task of the frame's, run beside its parent's document.
    let said = tab.run_until(|lines| lines.len() == 2);
    assert_eq!(said, [line.clone(), line]);
}
