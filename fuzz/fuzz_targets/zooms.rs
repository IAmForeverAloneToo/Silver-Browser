//! The hosts' zooms (G281): any bytes read as the profile's record of
//! them, and any sequence of changes made of the list. Nothing panics;
//! the list keeps its bound, holds no 100 % and no key past its longest;
//! what was set last is what is read; and the list reads back from its
//! record the same.

#![no_main]
#![forbid(unsafe_code)]

use engine::zoom::{MAX_KEY_BYTES, MAX_ZOOMS, Zoom, ZoomChange, Zooms, key_of};
use libfuzzer_sys::fuzz_target;
use net::Url;

fuzz_target!(|data: &[u8]| {
    let mut zooms = Zooms::from_bytes(data);
    assert!(zooms.len() <= MAX_ZOOMS);
    assert_eq!(Zooms::from_bytes(&zooms.to_bytes()), zooms);
    for line in data.split(|&byte| byte == b'\n').take(64) {
        let Some((&op, name)) = line.split_first() else {
            continue;
        };
        let name = String::from_utf8_lossy(name);
        let key = match Url::parse(&name) {
            Ok(url) => {
                let key = key_of(&url);
                assert!(key.len() <= MAX_KEY_BYTES);
                key
            }
            Err(_) => name.into_owned(),
        };
        let before = zooms.get(&key);
        let zoom = before.changed(match op % 3 {
            0 => ZoomChange::In,
            1 => ZoomChange::Out,
            _ => ZoomChange::Reset,
        });
        assert_eq!(Zoom::of(zoom.percent()), Some(zoom));
        zooms.set(&key, zoom);
        let kept = !key.is_empty() && key.len() <= MAX_KEY_BYTES;
        assert_eq!(zooms.get(&key), if kept { zoom } else { Zoom::ACTUAL });
        assert!(zooms.len() <= MAX_ZOOMS);
    }
    assert_eq!(Zooms::from_bytes(&zooms.to_bytes()), zooms);
});
