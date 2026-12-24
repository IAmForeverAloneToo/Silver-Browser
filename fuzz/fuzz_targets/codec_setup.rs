//! What a page says of its H.264 and AAC, read into what the system's
//! decoders are given (`engine::codec::setup`): any bytes as a setup and
//! as packets. Nothing panics; what follows a setup changes nothing it
//! said; a packet is its units each after a start code, the same whether
//! it is read whole or in two; and nothing grows past a start code a
//! unit.

#![no_main]
#![forbid(unsafe_code)]

use engine::codec::setup::{Aac, Avc};
use engine::codec::streams::{MAX_RATE, MIN_RATE};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&[at, cut], data)) = data.split_first_chunk::<2>() else {
        return;
    };
    let (setup, packet) = data.split_at(usize::from(at).min(data.len()));
    let less = &setup[..usize::from(cut).min(setup.len())];

    if let Some(aac) = Aac::read(setup) {
        assert!((MIN_RATE..=MAX_RATE).contains(&aac.rate));
        assert!((1..=6).contains(&aac.channels));
    }
    if let Some(aac) = Aac::read(less) {
        assert_eq!(Aac::read(setup), Some(aac));
    }
    if let Some(avc) = Avc::read(less) {
        assert_eq!(Avc::read(setup).as_ref(), Some(&avc));
    }

    let Some(avc) = Avc::read(setup) else {
        return;
    };
    let plain = avc.packet(packet, false);
    let key = avc.packet(packet, true);
    assert_eq!(plain.is_some(), key.is_some());
    let (Some(plain), Some(key)) = (plain, key) else {
        return;
    };
    assert!(plain.starts_with(&[0, 0, 0, 1]) && key.starts_with(&[0, 0, 0, 1]));
    let sets = key.strip_suffix(&plain[..]).expect("the sets go first");
    // A set takes at least three bytes there, and two more here.
    assert!(sets.len() <= setup.len() * 5 / 3);
    // A unit takes at least two bytes there, and three more here.
    assert!(plain.len() <= packet.len() * 5 / 2);
    // A length's bytes, as the setup says; no unit is longer than what is
    // left, or the packet had been refused.
    let bytes = usize::from(setup[4] & 3) + 1;
    let length = packet[..bytes]
        .iter()
        .fold(0, |length, byte| length << 8 | usize::from(*byte));
    let (first, rest) = packet.split_at(bytes + length);
    let mut parts = avc.packet(first, false).unwrap_or_default();
    parts.extend(avc.packet(rest, false).unwrap_or_default());
    assert_eq!(parts, plain);
});
