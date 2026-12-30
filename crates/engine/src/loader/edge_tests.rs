//! A window that is no whole number of CSS pixels, at a display's scale or
//! a page's zoom: what a page is told of its size, what is laid out by it,
//! its last row and column, and a frame's. The figures are the reference
//! browser's (2026-12-29).

use std::time::Duration;

use net::test_server::Reply;

use super::tests::load_all;
use crate::FrameTime;
use crate::testing::*;

const TO4: &str = "const to4 = v => Math.round(v * 1e4) / 1e4;
     const sized = (...a) => a.map(to4).join(' ');";

/// Boxes that take the window's size, each its own way.
const PAGE: &str = "<!doctype html><style>body { margin: 0 } div { position: absolute }
      #units { width: 100vw; height: 100vh }
      #sides { left: 0; right: 0; height: 10px }
      #fixed { position: fixed; inset: 0 }
      #corner { position: fixed; right: 0; bottom: 0; width: 10px; height: 10px }
      #middle { left: 0; right: 0; margin: 0 auto; width: 100px; height: 10px }
      #dynamic { width: 10px; height: 100dvh }</style>
    <div id=units></div><div id=sides></div><div id=fixed></div><div id=corner></div>
    <div id=middle></div><div id=dynamic></div>";

struct Page {
    tab: Tab,
    size: (u32, u32),
    ms: u64,
}

impl Page {
    /// `body` at `scale` in a window of `size` device pixels.
    fn new(body: &str, scale: f32, size: (u32, u32)) -> Page {
        let body = format!("{body}<script>{TO4}</script>");
        let server = serve(move |path| match path {
            "/page.html" => Some(Reply::ok("text/html", body.as_bytes())),
            _ => None,
        });
        let mut tab = Tab::new();
        tab.engine.set_scripting(true);
        tab.engine.set_scale_factor(scale);
        load_all(&mut tab, server.url("/page.html"));
        drop(server);
        let mut page = Page { tab, size, ms: 0 };
        page.frames(3);
        page.tab.engine.take_console();
        page
    }

    fn frames(&mut self, count: u32) -> Vec<u8> {
        let mut pixels = Vec::new();
        for _ in 0..count {
            self.ms += 16;
            self.tab.engine.run_tasks();
            let time = FrameTime::at(Duration::from_millis(self.ms));
            pixels = self
                .tab
                .engine
                .frame_at(self.size.0, self.size.1, time)
                .to_vec();
        }
        pixels
    }

    /// What `script` gives, as text.
    fn eval(&mut self, script: &str) -> String {
        crate::differential::run_script(&mut self.tab.engine, &format!("console.log({script})"));
        let mut lines = self.tab.engine.take_console();
        assert_eq!(lines.len(), 1, "{script}: {lines:?}");
        lines.remove(0).text
    }
}

/// The scale, the window in device pixels, `innerWidth` and `innerHeight`,
/// and the size they are rounded from.
type Row = (f32, (u32, u32), (f64, f64), (f64, f64));

const ROWS: [Row; 6] = [
    (1.25, (1234, 762), (987.0, 610.0), (987.2, 609.6)),
    (1.25, (1230, 758), (984.0, 606.0), (984.0, 606.4)),
    (1.5, (1475, 908), (983.0, 605.0), (983.3333, 605.3333)),
    (1.1, (985, 607), (895.0, 552.0), (895.4545, 551.8182)),
    (0.9, (985, 607), (1094.0, 674.0), (1094.4445, 674.4445)),
    (1.0, (985, 607), (985.0, 607.0), (985.0, 607.0)),
];

fn numbers(text: &str) -> Vec<f64> {
    text.split(' ')
        .map(|n| n.parse().unwrap_or_else(|_| panic!("{text}")))
        .collect()
}

/// Within what an f32 of a thousand says, and the reference browser's 64ths.
#[track_caller]
fn near(found: &str, wanted: &[f64], what: &str) {
    let found = numbers(found);
    assert_eq!(found.len(), wanted.len(), "{what}");
    let close = found.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 0.001);
    assert!(close, "{what}: {found:?}, not {wanted:?}");
}

#[test]
fn a_page_is_told_whole_pixels_and_laid_out_by_the_exact_size() {
    for (scale, size, (iw, ih), (w, h)) in ROWS {
        let mut page = Page::new(PAGE, scale, size);
        let what = |of: &str| format!("{of} at {scale}, {size:?}");
        let root = "document.documentElement";
        for whole in [
            "sized(innerWidth, innerHeight)".to_owned(),
            format!("sized({root}.clientWidth, {root}.clientHeight)"),
            format!("sized({root}.scrollWidth, {root}.scrollHeight)"),
        ] {
            assert_eq!(page.eval(&whole), format!("{iw} {ih}"), "{}", what(&whole));
        }
        let exact = page.eval("sized(visualViewport.width, visualViewport.height)");
        near(&exact, &[w, h], &what("visualViewport"));
        for (id, wanted) in [
            ("units", [0.0, 0.0, w, h]),
            ("sides", [0.0, 0.0, w, 10.0]),
            ("fixed", [0.0, 0.0, w, h]),
            ("corner", [w - 10.0, h - 10.0, 10.0, 10.0]),
            ("middle", [(w - 100.0) / 2.0, 0.0, 100.0, 10.0]),
            ("dynamic", [0.0, 0.0, 10.0, h]),
        ] {
            let rect = page.eval(&format!(
                "(r => sized(r.left, r.top, r.width, r.height))\
                 (document.getElementById('{id}').getBoundingClientRect())"
            ));
            near(&rect, &wanted, &what(id));
        }
    }
}

/// Media queries go by the exact size: one for `innerWidth` px answers no
/// where that was rounded.
#[test]
fn a_media_query_turns_at_the_exact_size() {
    for (scale, size, (iw, ih), (w, h)) in ROWS {
        let mut page = Page::new(PAGE, scale, size);
        for (side, exact, whole) in [("width", w, iw), ("height", h, ih)] {
            let mut asked = |query: String| page.eval(&format!("matchMedia('({query})').matches"));
            let what = format!("{side} at {scale}, {size:?}");
            assert_eq!(
                asked(format!("min-{side}: {}px", exact - 0.02)),
                "true",
                "{what}"
            );
            assert_eq!(
                asked(format!("min-{side}: {}px", exact + 0.02)),
                "false",
                "{what}"
            );
            let same = exact == whole;
            assert_eq!(
                asked(format!("{side}: {whole}px")),
                same.to_string(),
                "{what}"
            );
            let below = (exact <= whole).to_string();
            assert_eq!(asked(format!("max-{side}: {whole}px")), below, "{what}");
        }
    }
}

/// The end is the content's, short of the exact size, on a device pixel;
/// and what is as wide as the window is no wider.
#[test]
fn a_page_scrolls_by_the_exact_size_and_no_wider_than_it() {
    for (scale, size, (iw, _), (w, h)) in ROWS {
        let body = "<!doctype html><body style='margin: 0'>
            <div id=d style='width: 2000px; height: 3000px'></div>";
        let mut page = Page::new(body, scale, size);
        page.eval("scrollTo(1e6, 1e6)");
        let ends = numbers(&page.eval("sized(scrollX, scrollY)"));
        let half = 0.51 / f64::from(scale);
        assert!(
            (ends[0] - (2000.0 - w)).abs() <= half,
            "{ends:?} at {scale}"
        );
        assert!(
            (ends[1] - (3000.0 - h)).abs() <= half,
            "{ends:?} at {scale}"
        );
        let root = "document.documentElement";
        let reach = format!("sized({root}.scrollWidth, {root}.scrollHeight)");
        assert_eq!(page.eval(&reach), "2000 3000", "at {scale}");
        for wide in ["100%", "100vw"] {
            page.eval(&format!(
                "document.getElementById('d').style.width = '{wide}'"
            ));
            let found = page.eval(&format!(
                "sized({root}.scrollWidth, {root}.clientWidth, (scrollTo(1e6, 0), scrollX))"
            ));
            assert_eq!(found, format!("{iw} {iw} 0"), "{wide} at {scale}");
            page.frames(1);
            page.tab.engine.set_scrollbar_across(true);
            assert!(
                page.tab.engine.scrollbar_across().is_none(),
                "{wide} at {scale}"
            );
        }
    }
}

/// A window's change of a device pixel is a `resize` though `innerWidth`
/// is what it was; no change is none.
#[test]
fn a_resize_is_told_when_the_fraction_alone_changes() {
    let mut page = Page::new(PAGE, 1.25, (985, 607));
    page.eval(
        "(window.said = [], addEventListener('resize', () => said.push('resize')),
          visualViewport.addEventListener('resize', () => said.push('visual')),
          matchMedia('(min-width: 790px)').onchange = e => said.push(e.matches))",
    );
    let mut wide = |width: u32| {
        page.size.0 = width;
        page.frames(2);
        page.eval("[innerWidth, to4(visualViewport.width), ...said.splice(0)].join(' ')")
    };
    assert_eq!(wide(987), "790 789.6 resize visual");
    assert_eq!(wide(988), "790 790.4 resize visual true");
    assert_eq!(wide(988), "790 790.4");
    assert_eq!(wide(989), "791 791.2 resize visual");
}

/// A box as large as the window fills its last row and column, at every
/// scale and size.
/// Some of these come out a hair short of the window as the
/// viewport's size is worked out, as 101 at 1.1 and 62 at 1.75 do: a
/// box's edges go to the nearest pixel.
#[test]
fn a_box_as_large_as_the_window_reaches_its_last_pixels() {
    let mut bare = Vec::new();
    for body in [
        "<body style='margin: 0; overflow: hidden'><div style='height: 100vh; background: #111'>",
        "<body><div style='position: fixed; inset: 0; background: #111'>",
    ] {
        for scale in [0.9f32, 1.0, 1.1, 1.25, 1.5, 1.75] {
            for size in [(100, 60), (101, 61), (102, 62), (103, 63), (104, 64)] {
                let body = format!("<!doctype html>{body}</div>");
                let pixels = Page::new(&body, scale, size).frames(1);
                assert_eq!(pixels.len(), (size.0 * size.1 * 4) as usize);
                let light = pixels.chunks(4).position(|p| p != [0x11, 0x11, 0x11, 0xff]);
                if let Some(i) = light {
                    let place = (i as u32 % size.0, i as u32 / size.0);
                    bare.push((size, scale, place, pixels[i * 4..][..4].to_vec()));
                }
            }
        }
    }
    assert!(bare.is_empty(), "{bare:?}");
}

/// A frame is its element's box on whole device pixels: that is its size,
/// and only a change of it a `resize`.
#[test]
fn a_frame_is_as_large_as_its_box_on_device_pixels() {
    let body = "<!doctype html><body style='margin: 0'>
        <iframe id=f style='border: 0; display: block; width: 300.4px; height: 150.6px'
          srcdoc=\"<style>body { margin: 0 }</style><div id=d style='width: 100vw; height: 100vh'>\
        </div><script>var said = 0; onresize = () => said++;</script>\"></iframe>";
    for (scale, whole, (w, h)) in [
        (1.25, "301 150", (300.8, 150.4)),
        (1.5, "301 151", (300.6667, 150.6667)),
        (1.1, "300 151", (300.0, 150.9091)),
        (0.9, "300 151", (300.0, 151.1111)),
        (1.0, "300 151", (300.0, 151.0)),
    ] {
        let mut page = Page::new(body, scale, (985, 607));
        let inner = "(w => sized(w.innerWidth, w.innerHeight))(f.contentWindow)";
        assert_eq!(page.eval(inner), whole, "at {scale}");
        let units = page.eval(
            "(r => sized(r.width, r.height))\
             (f.contentDocument.getElementById('d').getBoundingClientRect())",
        );
        near(&units, &[w, h], &format!("100vw in a frame at {scale}"));
        page.eval("f.contentWindow.said = 0");
        page.frames(3);
        // Less than half a device pixel more, then a whole one.
        for (more, said) in [(0.01, "0"), (1.0 / scale + 0.01, "1")] {
            page.eval(&format!("f.style.width = '{}px'", 300.4 + more));
            page.frames(3);
            assert_eq!(page.eval("f.contentWindow.said"), said, "{more} at {scale}");
        }
    }
}

/// The edges of fills, clips and borders are on the display's pixels, and
/// none is soft: each line's black pixels, first and last, as the
/// reference browser draws them. A border is a whole number of pixels
/// wide, rounded down.
#[test]
fn a_boxs_edges_are_on_the_displays_pixels() {
    let body = "<!doctype html><style>
        body { margin: 0; overflow: hidden }
        div { position: absolute; width: 33px; height: 20px; left: 10px }
        .fill { background: #000 }</style>
        <div class=fill></div><div class=fill style='left: 51px; width: 30.4px'></div>
        <div style='top: 110px; left: 10.3px; overflow: hidden'>
          <div class=fill style='left: 0; width: 100px'></div></div>
        <div style='top: 30px; border: 1px solid #000'></div>
        <div style='top: 70px; border: 3px solid #000'></div>
        <div style='top: 150px; outline: 3px solid #000'></div>";
    // The two fills, the clip, and how wide a border of 1 and of 3 px is.
    type Lines = (f32, [(u32, u32); 2], (u32, u32), [u32; 2]);
    let rows: [Lines; 6] = [
        (0.9, [(9, 38), (46, 72)], (9, 38), [1, 2]),
        (1.0, [(10, 42), (51, 80)], (10, 42), [1, 3]),
        (1.1, [(11, 46), (56, 89)], (11, 47), [1, 3]),
        (1.25, [(13, 53), (64, 101)], (13, 53), [1, 3]),
        (1.5, [(15, 64), (77, 121)], (15, 64), [1, 4]),
        (1.75, [(18, 74), (89, 141)], (18, 75), [1, 5]),
    ];
    for (scale, fills, clip, borders) in rows {
        let size = (200, 340);
        let pixels = Page::new(body, scale, size).frames(1);
        let dark = |y: f32| {
            let row = (y * scale).round() as usize * size.0 as usize;
            let mut runs: Vec<(u32, u32)> = Vec::new();
            for x in 0..size.0 {
                match pixels[(row + x as usize) * 4] {
                    0xff => {}
                    0 => match runs.last_mut() {
                        Some(run) if run.1 + 1 == x => run.1 = x,
                        _ => runs.push((x, x)),
                    },
                    soft => panic!("{soft} at {x}, {y} px at {scale}"),
                }
            }
            runs
        };
        assert_eq!(dark(10.0), fills, "the fills at {scale}");
        assert_eq!(dark(120.0), [clip], "the clip at {scale}");
        for (y, wide) in [(41.0, borders[0]), (84.0, borders[1]), (160.0, borders[1])] {
            let found: Vec<u32> = dark(y).iter().map(|(a, b)| b - a + 1).collect();
            assert_eq!(found, [wide; 2], "the border at {y} px at {scale}");
        }
    }
}
