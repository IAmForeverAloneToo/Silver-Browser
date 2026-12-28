//! Element state in the engine's documents (M26.4,
//! `docs/design/events.md`): hover from the pointer, with scripts on or
//! off, kept as the page moves under it; `:target` from the URL's
//! fragment; and the cursor over the page.

use dom::{ElementState, NodeId};

use super::script_tests::scripted;
use crate::testing::*;
use crate::{Cursor, Preferences};

/// The element with ID `id`.
fn by_id(tab: &Tab, id: &str) -> NodeId {
    let document = tab.engine.document();
    document
        .subtree(document.root())
        .find(|&node| document.attr(node, "id") == Some(id))
        .unwrap_or_else(|| panic!("#{id}"))
}

/// The IDs of the hovered elements, in tree order.
fn hovered(tab: &Tab) -> Vec<String> {
    let document = tab.engine.document();
    document
        .subtree(document.root())
        .filter(|&node| document.state(node).contains(ElementState::HOVER))
        .map(|node| document.attr(node, "id").unwrap_or("-").to_owned())
        .collect()
}

/// The computed `color` of element `id`, as `rgb(...)`.
fn color(tab: &mut Tab, id: &str) -> String {
    let node = by_id(tab, id);
    let style = tab
        .engine
        .cached_styles()
        .get(node)
        .expect("styled")
        .clone();
    style::serialize::computed_value(&style, "color").expect("a colour")
}

const PAGE: &str = "<style>body { margin: 0 } div { height: 50px } \
                    #a:hover { color: #f00 } #b:hover span { color: #00f }</style>\
                    <div id=a>a</div><div id=b><span id=s>b</span></div>";

#[test]
fn the_pointer_hovers_the_element_under_it_and_its_ancestors() {
    for scripts in [true, false] {
        let (mut tab, _) = scripted(PAGE, scripts);
        tab.engine.frame(200, 200);
        tab.engine.pointer_move(10.0, 10.0);
        assert_eq!(hovered(&tab), ["-", "-", "a"], "scripts {scripts}");
        assert_eq!(color(&mut tab, "a"), "rgb(255, 0, 0)");
        assert!(tab.engine.needs_frame());
        tab.engine.pointer_move(2.0, 60.0);
        assert_eq!(hovered(&tab), ["-", "-", "b", "s"]);
        assert_eq!(color(&mut tab, "a"), "rgb(0, 0, 0)");
        assert_eq!(color(&mut tab, "s"), "rgb(0, 0, 255)");
        tab.engine.pointer_leave();
        assert!(hovered(&tab).is_empty());
        assert_eq!(color(&mut tab, "s"), "rgb(0, 0, 0)");
    }
}

#[test]
fn hover_follows_the_page_moving_under_a_still_pointer() {
    let (mut tab, _) = scripted(
        "<style>body { margin: 0 } div { height: 50px }</style>\
         <div id=a>a</div><div id=b>b</div>\
         <script>setTimeout(function () { \
           document.getElementById('a').remove(); }, 0);</script>",
        true,
    );
    tab.engine.frame(200, 200);
    tab.engine.pointer_move(10.0, 10.0);
    assert_eq!(hovered(&tab), ["-", "-", "a"]);
    // The element under the pointer goes; the next frame finds what is
    // there now, and nothing gone stays hovered.
    std::thread::sleep(std::time::Duration::from_millis(2));
    tab.engine.run_tasks();
    let now = std::time::Duration::from_secs(1);
    tab.engine.frame_at(
        200,
        200,
        crate::FrameTime {
            now,
            deadline: now + std::time::Duration::from_millis(16),
        },
    );
    assert_eq!(hovered(&tab), ["-", "-", "b"]);
}

#[test]
fn the_urls_fragment_indicates_the_target() {
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<style>:target { color: #0f0 }</style><p id=one>1</p><p id=two>2</p>",
        )),
        _ => None,
    });
    let mut tab = Tab::new();
    super::tests::load_all(&mut tab, server.url("/page.html#one"));
    assert_eq!(color(&mut tab, "one"), "rgb(0, 255, 0)");
    tab.engine.navigate(server.url("/page.html#two"));
    assert_eq!(color(&mut tab, "one"), "rgb(0, 0, 0)");
    assert_eq!(color(&mut tab, "two"), "rgb(0, 255, 0)");
    tab.engine.go_back();
    assert_eq!(color(&mut tab, "one"), "rgb(0, 255, 0)");
}

#[test]
fn a_scroll_to_a_box_that_sticks_goes_to_where_it_is_drawn() {
    // Each heading sticks to both edges of the viewport, so that all of
    // them are in view wherever the page is. As the reference browser was
    // measured to scroll to them (December 2026).
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<style>body { margin: 0 } section { height: 600px } \
             h2 { position: sticky; top: 0; bottom: 0; height: 40px; margin: 0 }</style>\
             <h2>1</h2><section></section><h2 id=two tabindex=0>2</h2><section></section>\
             <h2 id=three>3</h2><section></section>\
             <div style='position: sticky; bottom: 0' tabindex=0 id=box>write</div>",
        )),
        "/inner.html" => Some(html(
            "<style>body, h2 { margin: 0 } section { height: 600px } \
             div { height: 300px; overflow: auto } \
             h2 { position: sticky; top: 0; bottom: 0; height: 40px }</style>\
             <div id=in><h2>1</h2><section></section><h2 id=two tabindex=0>2</h2><section>\
             </section><h2>3</h2><section></section></div>",
        )),
        _ => None,
    });
    let mut tab = Tab::new();
    tab.engine.set_preferences(Preferences {
        reduced_motion: true,
        ..Preferences::default()
    });
    super::tests::load_all(&mut tab, server.url("/page.html"));
    let mut at = |what: &dyn Fn(&mut Tab)| {
        what(&mut tab);
        tab.engine.frame(200, 400);
        tab.engine.scroll_y()
    };
    let run = |source: &'static str| {
        move |tab: &mut Tab| {
            tab.engine.run_classic(source);
        }
    };
    assert_eq!(at(&|_| ()), 0.0);
    // By a link: it is drawn at the bottom, 360 pixels down.
    let three = server.url("/page.html#three");
    assert_eq!(at(&|tab| tab.engine.navigate(three.clone())), 360.0);
    // By a script: one held by no edge, then one held at the top.
    let two = "document.getElementById('two').scrollIntoView()";
    assert_eq!(at(&run(two)), 640.0);
    assert_eq!(at(&run("scrollTo(0, 1500)")), 1500.0);
    assert_eq!(at(&run(two)), 1500.0);
    // The focus moves nothing for a box in view.
    assert_eq!(at(&run("document.getElementById('two').focus()")), 1500.0);
    // Its place among the others is the one it is drawn at too.
    let by_offset = "scrollTo(0, 0); scrollTo(0, document.getElementById('two').offsetTop)";
    assert_eq!(at(&run(by_offset)), 360.0);
    // By an inset in percent, of the viewport's height, from no scroll.
    let by_part = "document.getElementById('two').style.cssText = 'top: 25%; bottom: 50%'; \
                   scrollTo(0, 0); scrollTo(0, document.getElementById('two').offsetTop)";
    assert_eq!(at(&run(by_part)), 160.0);
    // A box to write in, held at the bottom, far from its place.
    assert_eq!(at(&run("scrollTo(0, 100)")), 100.0);
    assert_eq!(at(&run("document.getElementById('box').focus()")), 100.0);
    let focused = tab.engine.document().focused();
    assert_eq!(focused, Some(by_id(&tab, "box")));

    // A scroll container in the page holds them the same way.
    super::tests::load_all(&mut tab, server.url("/inner.html"));
    tab.engine.frame(200, 400);
    tab.engine.take_console();
    tab.engine.run_classic(
        "var s = document.getElementById('in'), two = document.getElementById('two'); \
         function say() { console.log(s.scrollTop); } \
         two.scrollIntoView(); say(); \
         s.scrollTop = 1400; two.scrollIntoView(); say(); \
         s.scrollTop = 0; two.focus(); say();",
    );
    let lines = tab.engine.take_console();
    let said: Vec<&str> = lines.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(said, ["260", "1400", "0"]);
}

#[test]
fn the_cursor_is_the_elements_or_the_browsers_choice() {
    let (mut tab, _) = scripted(
        "<style>body { margin: 0 } div, a, input, textarea { display: block; height: 20px; box-sizing: border-box; margin: 0 } \
         #m { cursor: move } #u { cursor: url(x.png), help }</style>\
         <div id=m>m</div><div id=u>u</div><a href=/x>link</a>\
         <input><textarea></textarea><div>plain</div><input type=checkbox>",
        false,
    );
    tab.engine.frame(200, 400);
    let at = |tab: &mut Tab, y: f32| tab.engine.cursor_at(5.0, y);
    assert_eq!(at(&mut tab, 5.0), Cursor::Move);
    assert_eq!(at(&mut tab, 25.0), Cursor::Help);
    assert_eq!(at(&mut tab, 45.0), Cursor::Pointer);
    assert_eq!(at(&mut tab, 65.0), Cursor::Text);
    assert_eq!(at(&mut tab, 85.0), Cursor::Text);
    assert_eq!(at(&mut tab, 105.0), Cursor::Default);
    // A checkbox has no text to edit.
    assert_eq!(at(&mut tab, 125.0), Cursor::Default);
    assert_eq!(at(&mut tab, 300.0), Cursor::Default);
}

#[test]
fn a_traversal_within_a_document_still_loading_moves_the_target() {
    // The image keeps the document loading through the traversal.
    let server = serve(|path| match path {
        "/page.html" => Some(html(
            "<style>:target { color: #0f0 }</style><p id=one>1</p><p id=two>2</p>\
             <img src=/slow.gif>",
        )),
        "/slow.gif" => Some(net::test_server::Reply::Pieces(vec![
            (
                std::time::Duration::ZERO,
                b"HTTP/1.1 200 OK\r\nContent-Type: image/gif\r\nContent-Length: 10\r\n\r\n"
                    .to_vec(),
            ),
            (std::time::Duration::from_secs(5), b"GIF89a....".to_vec()),
        ])),
        _ => None,
    });
    let mut tab = Tab::new();
    let one = server.url("/page.html#one");
    tab.engine.navigate(one.clone());
    tab.wait_until(|engine| {
        engine.url() == Some(&one)
            && engine
                .document()
                .subtree(engine.document().root())
                .any(|node| engine.document().attr(node, "id") == Some("two"))
    });
    tab.engine.navigate(server.url("/page.html#two"));
    assert_eq!(color(&mut tab, "two"), "rgb(0, 255, 0)");
    tab.engine.go_back();
    assert_ne!(tab.engine.load_state(), &crate::LoadState::Loaded);
    assert_eq!(color(&mut tab, "one"), "rgb(0, 255, 0)");
    assert_eq!(color(&mut tab, "two"), "rgb(0, 0, 0)");
}
