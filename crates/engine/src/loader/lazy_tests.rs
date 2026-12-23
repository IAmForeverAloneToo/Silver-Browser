//! An `img`'s `loading=lazy` (HTML's "will lazy load element steps", the
//! lead 2026-12-05): with scripting on, held until its box comes within
//! Chrome's distance of the viewport, `LAZY_IMAGE_MARGIN`; fetched at
//! once inside it; never while it has no box; brought in by scrolling;
//! fetched at once with scripting off. A held image does not hold up the
//! load.

use std::collections::BTreeSet;

use net::test_server::TestServer;

use crate::LoadState;
use crate::image_store::LAZY_IMAGE_MARGIN;
use crate::testing::*;

/// The page: 1280 by 800, each image 100 pixels square, one under the
/// other from the top.
const PAGE: &str = "<!doctype html><style>body { margin: 0 } \
    img { display: block; width: 100px; height: 100px }</style>\
    <img id=near loading=lazy src=near.png>\
    <img id=boxless loading=lazy style='display: none' src=boxless.png>\
    <div style='height: 1900px'></div>\
    <img id=within loading=LAZY src=within.png>\
    <div style='height: 1000px'></div>\
    <img id=far loading=lazy src=far.png>\
    <div style='height: 1800px'></div>\
    <img id=eager src=eager.png>";

fn fetched(server: &TestServer) -> BTreeSet<String> {
    server
        .requests()
        .into_iter()
        .map(|request| request.target)
        .filter(|target| target.ends_with(".png"))
        .map(|target| target.trim_start_matches('/').to_owned())
        .collect()
}

/// A frame of the page, as the window draws one: laid out, then the
/// rendering update's steps after it.
fn frame(tab: &mut Tab) {
    let now = tab.engine.clock_now();
    tab.engine.frame_at(1280, 800, crate::FrameTime::at(now));
}

fn loaded(scripting: bool) -> (Tab, TestServer) {
    let server = serve(|path| (path == "/page.html").then(|| html(PAGE)));
    let mut tab = Tab::new();
    tab.engine.set_scripting(scripting);
    tab.engine.set_viewport(1280, 800);
    tab.engine.navigate(server.url("/page.html"));
    tab.wait_until(|engine| engine.load_state() == &LoadState::Loaded);
    (tab, server)
}

#[test]
fn a_lazy_image_waits_until_its_box_nears_the_viewport() {
    // The distances the page is laid out against: `within` inside the
    // margin below the viewport, `far` past it.
    const { assert!(2000.0 < 800.0 + LAZY_IMAGE_MARGIN) };
    const { assert!(3000.0 > 800.0 + LAZY_IMAGE_MARGIN) };
    let (mut tab, server) = loaded(true);
    // Loaded with the lazy images held, the eager one fetched.
    assert_eq!(fetched(&server), BTreeSet::from(["eager.png".to_owned()]));
    // A frame lays the page out: the ones near enough are let go.
    frame(&mut tab);
    tab.settle();
    let near = BTreeSet::from(["eager.png", "near.png", "within.png"].map(str::to_owned));
    assert_eq!(fetched(&server), near);
    // Drawn again where nothing moved: none more.
    frame(&mut tab);
    tab.settle();
    assert_eq!(fetched(&server), near);
    // Scrolled so that `far` is within the margin below.
    tab.engine.set_scroll(2000.0);
    frame(&mut tab);
    tab.settle();
    let all = BTreeSet::from(["eager.png", "far.png", "near.png", "within.png"].map(str::to_owned));
    assert_eq!(fetched(&server), all);
    // One with no box is never fetched, nor once it is let go of its
    // `loading`: shown, it is near, and fetched.
    tab.engine.mutate(|document| {
        let boxless = document
            .subtree(document.root())
            .find(|&n| document.attr(n, "id") == Some("boxless"))
            .unwrap();
        document.set_attribute(boxless, "style", "").unwrap();
    });
    tab.engine.set_scroll(0.0);
    frame(&mut tab);
    tab.settle();
    assert!(fetched(&server).contains("boxless.png"));
}

/// The images fetched of a page whose lazy image a transform holds 5,000
/// pixels to the right, `sheet` and then `script` carrying it in over a
/// second: before it, and at 900 ms, still running, a frame each 100 ms.
fn fetched_as_carried_in(sheet: &str, script: &str) -> [BTreeSet<String>; 2] {
    let page = format!(
        "<!doctype html><style>body {{ margin: 0; overflow: hidden }} \
         #t {{ width: 100px; transform: translateX(5000px) }} \
         img {{ display: block; width: 100px; height: 100px }} {sheet}</style>\
         <div id=t><img loading=lazy src=slid.png></div>"
    );
    let server = serve(move |path| (path == "/page.html").then(|| html(&page)));
    let mut tab = Tab::new();
    let clock = tab.hand_clock();
    tab.engine.set_scripting(true);
    tab.engine.set_viewport(1280, 800);
    tab.engine.navigate(server.url("/page.html"));
    tab.wait_until(|engine| engine.load_state() == &LoadState::Loaded);
    frame(&mut tab);
    tab.settle();
    let before = fetched(&server);
    tab.engine.run_classic(script).expect("runs");
    for _ in 0..9 {
        clock.advance(100);
        frame(&mut tab);
        tab.engine.run_tasks();
    }
    tab.settle();
    [before, fetched(&server)]
}

#[test]
fn a_lazy_image_an_animated_transform_carries_near_is_fetched() {
    // G274: a carousel's or a panel's. An animated transform is written
    // into the layout there is, which is not made again.
    let slid = BTreeSet::from(["slid.png".to_owned()]);
    for (what, sheet, script) in [
        (
            "an animation",
            "@keyframes in { to { transform: none } } #t.in { animation: in 1s linear forwards }",
            "document.getElementById('t').className = 'in'",
        ),
        (
            "a transition",
            "#t { transition: transform 1s linear } #t.in { transform: none }",
            "document.getElementById('t').className = 'in'",
        ),
        (
            "a script's animation",
            "",
            "document.getElementById('t').animate([{ transform: 'none' }], \
             { duration: 1000, fill: 'forwards' })",
        ),
    ] {
        let [before, after] = fetched_as_carried_in(sheet, script);
        assert_eq!(before, BTreeSet::new(), "{what}: fetched from afar");
        assert_eq!(after, slid, "{what}: near, and not fetched");
    }
}

#[test]
fn with_scripting_off_a_lazy_image_is_fetched_at_once() {
    let (tab, server) = loaded(false);
    let every = [
        "boxless.png",
        "eager.png",
        "far.png",
        "near.png",
        "within.png",
    ];
    assert_eq!(fetched(&server), BTreeSet::from(every.map(str::to_owned)));
    // Each the element's own, not the preload scanner's alone.
    for name in every {
        let url = server.url(&format!("/{name}"));
        assert!(
            tab.engine.shown.images.get(url.as_str()).is_some(),
            "{name} is not the element's"
        );
    }
}
