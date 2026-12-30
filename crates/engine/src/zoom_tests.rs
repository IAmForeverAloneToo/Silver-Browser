//! The zooms of the hosts' pages (G281): the steps, whose a zoom is, the
//! list and its bound, and its record in the profile beside the settings.

use net::Url;
use profile::{Memory, Profile};

use crate::Context;
use crate::zoom::{MAX_KEY_BYTES, MAX_ZOOMS, Zoom, ZoomChange, Zooms, key_of};

fn url(text: &str) -> Url {
    Url::parse(text).expect("a URL")
}

fn zoom(percent: u16) -> Zoom {
    Zoom::of(percent).expect("a step")
}

#[test]
fn a_zoom_goes_by_steps_and_stops_at_the_first_and_the_last() {
    let walk = |change| {
        let mut seen = vec![100];
        let mut at = Zoom::ACTUAL;
        while at.changed(change) != at {
            at = at.changed(change);
            seen.push(at.percent());
            assert!(seen.len() < 100);
        }
        seen
    };
    let up = walk(ZoomChange::In);
    let down = walk(ZoomChange::Out);
    assert!(up.is_sorted() && down.iter().rev().is_sorted());
    assert_eq!((up[1], up.last()), (110, Some(&500)));
    assert_eq!((down[1], down.last()), (90, Some(&25)));
    for percent in up.iter().chain(&down).copied() {
        let at = zoom(percent);
        assert_eq!(at.changed(ZoomChange::Reset), Zoom::ACTUAL);
        // A step and the one back is where it was, but at the ends.
        if at.changed(ZoomChange::In) != at {
            assert_eq!(at.changed(ZoomChange::In).changed(ZoomChange::Out), at);
        }
        assert!((at.factor() * 100.0 - f32::from(percent)).abs() < 0.5);
    }
    assert_eq!(Zoom::ACTUAL.factor(), 1.0);
    assert_eq!(zoom(33).factor(), 1.0 / 3.0);
    assert_eq!(zoom(67).factor(), 2.0 / 3.0);
    for percent in [0, 1, 99, 101, 501, u16::MAX] {
        assert_eq!(Zoom::of(percent), None);
    }
}

#[test]
fn a_zoom_is_its_hosts_whatever_the_scheme_the_port_and_the_page() {
    let key = key_of(&url("https://example.com/a?b#c"));
    assert_eq!(key, "example.com");
    for same in ["http://example.com/", "https://EXAMPLE.com:8443/other"] {
        assert_eq!(key_of(&url(same)), key);
    }
    for other in ["https://www.example.com/", "https://example.org/"] {
        assert_ne!(key_of(&url(other)), key);
    }
    assert_eq!(key_of(&url("http://[::1]:80/")), "[::1]");
    // A page of no host: its own, but for the query and the fragment.
    let file = key_of(&url("file:///D:/notes/a.html?x=1#there"));
    assert_eq!(file, "file:///D:/notes/a.html");
    assert_eq!(key_of(&url("file:///D:/notes/a.html?#")), file);
    assert_ne!(key_of(&url("file:///D:/notes/b.html")), file);
    assert_eq!(key_of(&url("about:silver")), "about:silver");
    // What a page is made of is not kept.
    assert_eq!(key_of(&url("data:text/html,<p>private")), "data:");
    let long = format!("file:///{}", "a".repeat(MAX_KEY_BYTES));
    assert_eq!(key_of(&url(&long)), "file:");
}

#[test]
fn a_host_or_a_scheme_past_the_longest_key_has_no_zoom() {
    let longest = "a".repeat(MAX_KEY_BYTES);
    for scheme in ["http", "https"] {
        let at = |host: &str| key_of(&url(&format!("{scheme}://{host}/page")));
        assert_eq!(at(&longest), longest);
        // Not the scheme's, which all such hosts would share.
        assert_eq!(at(&format!("{longest}a")), "");
    }
    assert_eq!(key_of(&url(&format!("{longest}:page"))), "");
}

#[test]
fn the_list_forgets_the_zoom_changed_longest_ago_and_keeps_no_100() {
    let mut zooms = Zooms::default();
    for index in 0..MAX_ZOOMS {
        zooms.set(&format!("h{index}.test"), zoom(110));
    }
    // Changed again, the first is the last to go.
    zooms.set("h0.test", zoom(125));
    zooms.set("new.test", zoom(90));
    assert_eq!(zooms.len(), MAX_ZOOMS);
    assert_eq!(zooms.get("h0.test"), zoom(125));
    assert_eq!(zooms.get("h1.test"), Zoom::ACTUAL);
    assert_eq!(zooms.get("h2.test"), zoom(110));
    assert_eq!(zooms.get("new.test"), zoom(90));
    zooms.set("new.test", Zoom::ACTUAL);
    assert_eq!(zooms.len(), MAX_ZOOMS - 1);
    zooms.set(&"a".repeat(MAX_KEY_BYTES + 1), zoom(110));
    zooms.set("", zoom(110));
    assert_eq!(zooms.len(), MAX_ZOOMS - 1);
}

#[test]
fn a_record_reads_back_and_what_is_not_understood_is_left_out() {
    let mut zooms = Zooms::default();
    zooms.set("b.test", zoom(150));
    zooms.set("file:///D:/a \"quoted\" \u{1}.html", zoom(67));
    zooms.set("a.test", zoom(33));
    assert_eq!(Zooms::from_bytes(&zooms.to_bytes()), zooms);
    let read = Zooms::from_bytes(
        br#"[["a.test",110],["b.test",111],["c.test","110"],["d.test"],
            [5,110],["e.test",-1],["f.test",1e300],7,null,["g.test",100],
            ["a.test",125],["h.test",50,1]]"#,
    );
    assert_eq!(read.len(), 1);
    assert_eq!(read.get("a.test"), zoom(125), "the later of two");
    for bytes in [&b""[..], b"{}", b"\xff\xfe", b"[[\"a.test\",110]"] {
        assert!(Zooms::from_bytes(bytes).is_empty());
    }
    // The longest list there can be is read whole, and one past the
    // bound its last entries alone.
    let mut full = Zooms::default();
    for index in 0..MAX_ZOOMS {
        let name = format!("{index:04}{}", "\u{1}".repeat(MAX_KEY_BYTES - 4));
        full.set(&name, zoom(110));
    }
    assert_eq!(Zooms::from_bytes(&full.to_bytes()), full);
    let many: Vec<String> = (0..MAX_ZOOMS + 5)
        .map(|index| format!("[\"h{index}.test\",110]"))
        .collect();
    let read = Zooms::from_bytes(format!("[{}]", many.join(",")).as_bytes());
    assert_eq!(read.len(), MAX_ZOOMS);
    assert_eq!(read.get("h4.test"), Zoom::ACTUAL);
    assert_eq!(read.get("h5.test"), zoom(110));
}

#[test]
fn the_zooms_are_kept_in_the_profile_beside_the_settings() {
    let memory = Memory::new();
    let open = || {
        let context = Context::new();
        context
            .set_profile(Profile::in_memory(&memory).unwrap())
            .unwrap();
        context
    };
    let close = |context: Context| {
        context
            .flush_profile(std::time::Duration::from_secs(10))
            .unwrap();
    };
    let (page, other) = (url("https://a.test/x"), url("https://b.test/"));
    // A zoom alone, with no settings written before it.
    let context = open();
    let before = context.zoom_changes();
    assert!(context.change_zoom(&page, ZoomChange::In));
    assert!(context.zoom_changes() > before);
    let changes = context.zoom_changes();
    assert!(!context.change_zoom(&other, ZoomChange::Reset));
    assert_eq!(context.zoom_changes(), changes, "nothing changed");
    close(context);
    // Then the settings alone, which leave it there.
    let context = open();
    assert_eq!(context.zoom_of(&page), zoom(110));
    assert_eq!(context.zoom_of(&other), Zoom::ACTUAL);
    assert_eq!(context.settings(), Default::default());
    context.update_settings(|settings| settings.gpu = !settings.gpu);
    let settings = context.settings();
    close(context);
    // Then a zoom again, which leaves the settings.
    let context = open();
    assert_eq!(context.zoom_of(&page), zoom(110));
    assert_eq!(context.settings(), settings);
    context.change_zoom(&page, ZoomChange::In);
    close(context);
    let context = open();
    assert_eq!(context.zoom_of(&page), zoom(125));
    assert_eq!(context.settings(), settings);
}

#[test]
fn a_context_of_no_profile_keeps_its_zooms_to_itself() {
    let page = url("https://a.test/");
    let context = Context::new();
    context.change_zoom(&page, ZoomChange::Out);
    assert_eq!(context.zoom_of(&page), zoom(90));
    assert_eq!(context.clone().zoom_of(&page), zoom(90));
    assert_eq!(Context::new().zoom_of(&page), Zoom::ACTUAL);
}
