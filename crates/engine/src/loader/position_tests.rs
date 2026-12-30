//! Where scrolls come to rest, on the display's pixels ([`crate::positions`]),
//! through a page: what a script reads back, the user's small moves, the
//! ends of a page and of a scroll container, and a scroll that moves
//! nothing, at scales a display or a zoom makes. The figures are the
//! reference browser's (2026-12-29).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use net::test_server::Reply;

use super::tests::load_all;
use crate::FrameTime;
use crate::positions::Along;
use crate::testing::*;

const SCALES: [f32; 6] = [0.9, 1.0, 1.1, 1.25, 1.5, 1.75];

/// A page 3000 by 5000 px with a box `#b` of 200 px that scrolls 900
/// each way, counting its `scroll` and `scrollend` events in `n`.
const PAGE: &str = "<!doctype html><style>body { margin: 0 }
      #room { width: 3000px; height: 5000px }
      #b { position: absolute; left: 0; top: 0; width: 200px; height: 200px; overflow: auto }
      #b div { width: 1100px; height: 1100px }
      #at { position: absolute; top: 700.3px; margin: 0 }</style>
    <div id=room></div><div id=b><div></div></div><p id=at>x</p>
    <script>
      const b = document.getElementById('b');
      const n = { page: 0, ends: 0, box: 0, boxends: 0 };
      addEventListener('scroll', () => n.page++);
      addEventListener('scrollend', () => n.ends++);
      b.addEventListener('scroll', () => n.box++);
      b.addEventListener('scrollend', () => n.boxends++);
      const to4 = v => Math.round(v * 1e4) / 1e4;
      const at = () => [scrollX, scrollY, b.scrollLeft, b.scrollTop].map(to4).join(' ');
      const counts = () => [n.page, n.ends, n.box, n.boxends].join(' ');
    </script>";

struct Page {
    tab: Tab,
    ms: Arc<AtomicU64>,
}

impl Page {
    fn new(body: &str, scale: f32) -> Page {
        let body = body.to_owned();
        let server = serve(move |path| match path {
            "/page.html" => Some(Reply::ok("text/html", body.as_bytes())),
            _ => None,
        });
        let mut tab = Tab::new();
        let ms = Arc::new(AtomicU64::new(0));
        let hand = Arc::clone(&ms);
        tab.engine.set_clock(Arc::new(move || {
            Duration::from_millis(hand.load(Ordering::Relaxed))
        }));
        tab.engine.set_scripting(true);
        tab.engine.set_scale_factor(scale);
        tab.engine.set_viewport(800, 600);
        load_all(&mut tab, server.url("/page.html"));
        drop(server);
        let mut page = Page { tab, ms };
        page.frames(3);
        page.tab.engine.take_console();
        page
    }

    /// `count` frames of 800 by 600 device pixels, their tasks run.
    fn frames(&mut self, count: u64) {
        for _ in 0..count {
            let at = self.ms.load(Ordering::Relaxed) + 16;
            self.ms.store(at, Ordering::Relaxed);
            self.tab.engine.run_tasks();
            let now = Duration::from_millis(at);
            let deadline = now + Duration::from_millis(16);
            self.tab
                .engine
                .frame_at(800, 600, FrameTime { now, deadline });
        }
    }

    /// What `script` gives, as text.
    fn eval(&mut self, script: &str) -> String {
        crate::differential::run_script(&mut self.tab.engine, &format!("console.log({script})"));
        let mut lines = self.tab.engine.take_console();
        assert_eq!(lines.len(), 1, "{script}: {lines:?}");
        lines.remove(0).text
    }

    fn run(&mut self, script: &str) {
        crate::differential::run_script(&mut self.tab.engine, script);
        let lines = self.tab.engine.take_console();
        assert!(lines.is_empty(), "{script}: {lines:?}");
    }
}

fn whole(at: f32, scale: f32) -> bool {
    let device = f64::from(at) * f64::from(scale);
    (device - device.round()).abs() < 2e-3
}

#[test]
fn a_script_reads_a_position_on_a_device_pixel_back() {
    for (scale, first, third) in [
        (1.0, "3", "9"),
        (1.1, "2.7273", "8.1818"),
        (1.25, "3.2", "9.6"),
        (1.5, "3.3333", "10"),
    ] {
        let mut page = Page::new(PAGE, scale);
        page.run("scrollTo(3, 3); b.scrollTop = 3; b.scrollLeft = 3;");
        assert_eq!(page.eval("at()"), [first; 4].join(" "), "at {scale}");
        page.run("for (const e of [window, b]) { e.scrollBy(3, 3); e.scrollBy(3, 3) }");
        assert_eq!(page.eval("at()"), [third; 4].join(" "), "at {scale}");
        // The frame that shows it leaves it there.
        page.frames(2);
        assert_eq!(page.eval("at()"), [third; 4].join(" "), "at {scale}");
        let top = page.eval("to4(b.getBoundingClientRect().top)");
        assert_eq!(top, format!("-{third}"), "at {scale}");
        // Into view, to the pixel nearest.
        page.run("document.getElementById('at').scrollIntoView()");
        let (at, wanted) = (page.tab.engine.scroll_y(), 700.3);
        page.frames(1);
        assert!(whole(page.tab.engine.scroll_y(), scale), "{at} at {scale}");
        assert!((page.tab.engine.scroll_y() - wanted).abs() <= 0.51 / scale);
    }
    let mut page = Page::new(PAGE, 1.0);
    for (to, reads) in [("3.3", "3"), ("2.5", "3"), ("0.2", "0")] {
        page.run(&format!("scrollTo(0, {to})"));
        assert_eq!(page.eval("scrollY"), reads);
    }
}

/// A scroll to a fragment is on a pixel before the frame that shows it: a
/// `hashchange` reads 700 where the part is at 700.3.
#[test]
fn a_page_reads_a_fragments_place_on_a_pixel_before_the_next_frame() {
    for scale in [1.0, 1.1, 1.25, 1.5] {
        let mut page = Page::new(PAGE, scale);
        page.run("var heard = []; onhashchange = () => heard.push(to4(scrollY));");
        page.run("location.hash = 'at'");
        for _ in 0..5 {
            page.tab.engine.run_tasks();
        }
        assert_eq!(page.eval("heard.join()"), "700", "at {scale}");
    }
}

/// A position that is restored is on a pixel of the scale as it is now,
/// for the page's `popstate` and in the first frame.
#[test]
fn a_position_restored_at_another_scale_is_on_its_pixels() {
    for scale in [1.1, 1.25, 1.5] {
        let mut page = Page::new(PAGE, 1.0);
        page.run("scrollTo(0, 1001); history.pushState(1, ''); scrollTo(0, 0);");
        page.frames(3);
        page.tab.engine.set_scale_factor(scale);
        page.frames(3);
        page.run("window.heard = []; onpopstate = () => heard.push(scrollY);");
        page.tab.engine.go_back();
        for _ in 0..5 {
            page.tab.engine.run_tasks();
        }
        let heard: f32 = page.eval("heard.join()").parse().expect("one number");
        assert!(whole(heard, scale), "{heard} in popstate at {scale}");
        for _ in 0..3 {
            page.frames(1);
            let at = page.tab.engine.scroll_y();
            assert!(whole(at, scale), "{at} at {scale}");
            assert!((at - 1001.0).abs() <= 0.51 / scale, "{at} at {scale}");
        }
    }
}

/// A script's `scrollBy()` of less than half a device pixel moves
/// nothing, however often; the user's small moves add up, one device
/// pixel at a time, each a `scroll`.
#[test]
fn the_users_small_moves_add_up_and_a_scripts_do_not() {
    for scale in SCALES {
        let mut page = Page::new(PAGE, scale);
        page.run("for (let i = 0; i < 10; i++) { scrollBy(0, 0.3); b.scrollTop += 0.3 }");
        // 0.3 px is more than half a device pixel at 1.75 alone.
        let ten = ["0 0 0 0", "0 5.7143 0 5.7143"][usize::from(scale == 1.75)];
        assert_eq!(page.eval("at()"), ten, "at {scale}");
        page.run("scrollTo(0, 0); b.scrollTop = 0;");
        page.frames(3);
        page.run("n.page = n.ends = n.box = n.boxends = 0;");
        // Over the box, then beside it; across, then down.
        for (x, y) in [(50.0, 50.0), (400.0, 300.0)] {
            for _ in 0..40 {
                page.tab.engine.wheel_across_precise(x, y, 0.3);
                page.frames(1);
                page.tab.engine.wheel_precise(x, y, 0.3);
                page.frames(1);
            }
            page.frames(2);
        }
        let engine = &page.tab.engine;
        let b = by_id(engine, "b");
        for at in [
            engine.scroll_x(),
            engine.scroll_y(),
            engine.element_scroll_x(b),
            engine.element_scroll(b),
        ] {
            assert!(whole(at, scale), "{at} at {scale}");
            assert!((at - 12.0).abs() <= 0.51 / scale, "{at} at {scale}");
        }
        // One event for each device pixel, across and down.
        let pixels = (12.0 * scale).round() as u32 * 2;
        let counts = page.eval("counts()");
        assert_eq!(counts, [(); 4].map(|()| pixels.to_string()).join(" "));
    }
}

#[test]
fn a_fingers_small_moves_add_up() {
    for scale in SCALES {
        let mut page = Page::new(PAGE, scale);
        page.tab.engine.touch_down(400.0, 300.0);
        for i in 1..=50 {
            page.tab.engine.touch_move(400.0, 300.0 - 0.2 * i as f32);
            page.frames(1);
        }
        page.tab.engine.touch_up(400.0, 290.0);
        page.frames(2);
        let at = page.tab.engine.scroll_y();
        assert!((at - 10.0).abs() <= 0.52 / scale, "{at} at {scale}");
    }
}

/// The ends of a page and of a box, down and across: on a device pixel,
/// within half a one, and where a list that goes on asks for more
/// (`scrollTop + clientHeight >= scrollHeight - 1`).
#[test]
fn a_list_that_goes_on_finds_its_end_at_every_scale() {
    for scale in SCALES {
        for more in [0.0, 0.3, 0.45, 0.5, 0.55, 0.9] {
            let body = PAGE
                .replace("3000px", &format!("{}px", 3000.0 + more))
                .replace("5000px", &format!("{}px", 5000.0 + more))
                .replace("1100px", &format!("{}px", 1100.0 + more))
                // The box's own size between pixels too.
                .replace("200px", &format!("{}px", 200.0 + more / 2.0));
            let mut page = Page::new(&body, scale);
            let asks = "[document.scrollingElement, b].map(e =>
                [e.scrollTop + e.clientHeight >= e.scrollHeight - 1,
                 e.scrollLeft + e.clientWidth >= e.scrollWidth - 1]).join()";
            assert_eq!(page.eval(asks), "false,false,false,false");
            let ends = |page: &mut Page| {
                let engine = &mut page.tab.engine;
                let b = by_id(engine, "b");
                let (width, height) = engine.viewport;
                for (at, end) in [
                    (engine.scroll_y(), 5000.0 + more - height),
                    (engine.scroll_x(), 3000.0 + more - width),
                    (engine.element_scroll(b), 900.0 + more / 2.0),
                    (engine.element_scroll_x(b), 900.0 + more / 2.0),
                ] {
                    assert!(whole(at, scale), "{at} at {scale}");
                    let past = at - end;
                    assert!(past.abs() <= 0.51 / scale.min(1.0), "{past} at {scale}");
                }
            };
            page.run("for (const e of [window, b]) e.scrollTo(1e6, 1e6)");
            assert_eq!(page.eval(asks), "true,true,true,true", "{more} at {scale}");
            page.frames(2);
            assert_eq!(page.eval(asks), "true,true,true,true", "{more} at {scale}");
            ends(&mut page);
            // By the wheel, a long way at once and past the end.
            page.run("for (const e of [window, b]) e.scrollTo(0, 0)");
            page.frames(2);
            for (x, y) in [(50.0, 50.0), (400.0, 300.0)] {
                for by in [700.0, 700.0, 7000.0] {
                    page.tab.engine.wheel_precise(x, y, by);
                    page.tab.engine.wheel_across_precise(x, y, by);
                }
                page.run("scrollTo(0, 0)");
                page.frames(1);
            }
            page.tab.engine.wheel_precise(400.0, 300.0, 9000.0);
            page.tab.engine.wheel_across_precise(400.0, 300.0, 9000.0);
            page.frames(2);
            assert_eq!(page.eval(asks), "true,true,true,true", "{more} at {scale}");
            ends(&mut page);
        }
    }
}

/// A scroll that ends on the device pixel it began on moved nothing: no
/// `scroll`, no `scrollend` and no frame, of a script's or the user's.
#[test]
fn a_scroll_to_the_same_device_pixel_is_none() {
    for scale in SCALES {
        let mut page = Page::new(PAGE, scale);
        page.run("scrollTo(0, 3); b.scrollTop = 3;");
        page.frames(3);
        assert_eq!(page.eval("counts()"), "1 1 1 1", "at {scale}");
        for script in [
            "scrollTo(0, 3); b.scrollTop = 3;",
            "scrollTo(0, scrollY + 0.1); b.scrollTop += 0.1;",
            "for (const e of [window, b]) e.scrollBy({ top: 0.1, behavior: 'smooth' });",
        ] {
            page.run(script);
            assert!(!page.tab.engine.needs_frame(), "{script} at {scale}");
            page.frames(3);
            assert_eq!(page.eval("counts()"), "1 1 1 1", "{script} at {scale}");
        }
        // Down and up again before a frame is nothing either.
        page.run("scrollBy(0, 40); scrollBy(0, -40);");
        page.frames(3);
        assert_eq!(page.eval("counts()"), "1 1 1 1", "at {scale}");
        // The user's: a wheel's move of a tenth of a pixel.
        for (x, y) in [(50.0, 50.0), (400.0, 300.0)] {
            page.tab.engine.wheel_precise(x, y, 0.1);
            page.frames(3);
            page.tab.engine.wheel(x, y, 0.1);
            page.frames(3);
        }
        assert_eq!(page.eval("counts()"), "1 1 1 1", "at {scale}");
    }
}

/// A smooth scroll shows whole device pixels on its way, and the promise
/// of it settles where it ends.
#[test]
fn a_smooth_scroll_goes_by_device_pixels_and_settles() {
    for scale in SCALES {
        let mut page = Page::new(PAGE, scale);
        page.run(
            "window.done = 0;
             scrollTo({ top: 333, left: 77, behavior: 'smooth' }).then(() => done++);
             b.scrollTo({ top: 333.4, behavior: 'smooth' }).then(() => done++);",
        );
        let b = by_id(&page.tab.engine, "b");
        let mut between = 0;
        for _ in 0..80 {
            page.frames(1);
            let engine = &page.tab.engine;
            for at in [
                engine.scroll_x(),
                engine.scroll_y(),
                engine.element_scroll(b),
            ] {
                assert!(whole(at, scale), "{at} at {scale}");
            }
            between += usize::from(engine.scroll_y() > 10.0 && engine.scroll_y() < 320.0);
        }
        assert!(between > 3, "it was not animated at {scale}");
        assert!((page.tab.engine.scroll_y() - 333.0).abs() <= 0.51 / scale);
        assert_eq!(page.eval("done"), "2", "at {scale}");
        assert_eq!(page.eval("counts().split(' ')[1]"), "1", "at {scale}");
    }
}

/// A smooth scroll of one device pixel is told of once it has moved,
/// also where a CSS pixel holds three.
#[test]
fn a_smooth_scroll_of_one_device_pixel_moves_before_it_settles() {
    for scale in [1.0, 2.0, 3.0f32] {
        let mut page = Page::new(PAGE, scale);
        page.run(&format!(
            "window.heard = [];
             scrollBy({{ top: 1 / {scale}, behavior: 'smooth' }})
               .then(() => heard.push(Math.round(scrollY * {scale})));
             b.scrollBy({{ top: 1 / {scale}, behavior: 'smooth' }})
               .then(() => heard.push(Math.round(b.scrollTop * {scale})));",
        ));
        page.frames(4);
        assert_eq!(page.eval("heard.join()"), "1,1", "at {scale}");
    }
}

/// Another scale has other pixels: the position goes to the nearest of
/// them and is the same place in the page.
#[test]
fn a_position_goes_to_the_pixels_of_a_new_scale() {
    let mut page = Page::new(PAGE, 1.0);
    page.run("scrollTo(333, 1001); b.scrollTop = 101;");
    page.frames(2);
    let b = by_id(&page.tab.engine, "b");
    for scale in SCALES {
        page.tab.engine.set_scale_factor(scale);
        page.frames(2);
        let engine = &page.tab.engine;
        for (at, was) in [
            (engine.scroll_x(), 333.0),
            (engine.scroll_y(), 1001.0),
            (engine.element_scroll(b), 101.0),
        ] {
            assert!(whole(at, scale), "{at} at {scale}");
            assert!((at - was).abs() < 2.5, "{at} at {scale}");
        }
        // It rests there: what it was going to is on the new pixels too.
        for place in [engine.shown.scroll, engine.shown.element_scroll[&b]] {
            assert!(!place.iter().any(Along::moving), "{place:?} at {scale}");
        }
    }
}
