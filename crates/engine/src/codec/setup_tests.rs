//! The setups of real files, and broken ones.

use super::setup::{Aac, Avc};

/// An `avcC` with lengths of `length` bytes, one set of each kind.
fn avcc(length: u8) -> Vec<u8> {
    let mut setup = vec![1, 100, 0, 31, 0xFC | (length - 1), 0xE1];
    setup.extend([0, 3, 0x67, 1, 2]);
    setup.extend([1, 0, 2, 0x68, 3]);
    setup
}

#[test]
fn a_packets_lengths_become_start_codes() {
    let sets = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3];
    for length in [1usize, 2, 4] {
        let avc = Avc::read(&avcc(length as u8)).expect("an avcC");
        let mut data = Vec::new();
        for unit in [&[0x65u8, 9][..], &[], &[0x41]] {
            let size = (unit.len() as u32).to_be_bytes();
            data.extend_from_slice(&size[4 - length..]);
            data.extend_from_slice(unit);
        }
        let units = [0, 0, 0, 1, 0x65, 9, 0, 0, 0, 1, 0x41];
        assert_eq!(avc.packet(&data, false).as_deref(), Some(&units[..]));
        let key = [&sets[..], &units[..]].concat();
        assert_eq!(avc.packet(&data, true), Some(key));
        // Cut anywhere but between two units it is broken.
        for cut in 1..data.len() {
            let whole = [length, length + 2, 2 * length + 2].contains(&cut);
            let read = avc.packet(&data[..cut], true);
            assert_eq!(read.is_some(), whole && cut > length, "{length} {cut}");
        }
        assert_eq!(avc.packet(&[], true), None);
    }
}

#[test]
fn a_broken_avcc_is_none() {
    let good = avcc(4);
    for cut in 0..good.len() {
        assert_eq!(Avc::read(&good[..cut]), None, "{cut}");
    }
    // What follows the sets is let be.
    let more = [&good[..], &[0xFD, 0xF8, 0xF8, 0]].concat();
    assert_eq!(Avc::read(&more), Avc::read(&good));
    for (at, byte) in [(0, 0), (4, 0xFE), (5, 0xE0), (7, 0), (11, 0)] {
        let mut bad = good.clone();
        bad[at] = byte;
        assert_eq!(Avc::read(&bad), None, "{at}");
    }
}

#[test]
fn an_audio_config_says_its_rate_and_channels() {
    let said = |setup: &[u8]| Aac::read(setup).map(|aac| (aac.rate, aac.channels));
    // LC at 44.1 and 48 kHz in stereo, 48 kHz in 5.1.
    assert_eq!(said(&[0x12, 0x10]), Some((44_100, 2)));
    assert_eq!(said(&[0x11, 0x90]), Some((48_000, 2)));
    assert_eq!(said(&[0x11, 0xB0]), Some((48_000, 6)));
    // SBR over LC at 24 kHz, said to be 48; PS over a mono one.
    assert_eq!(said(&[0x2B, 0x11, 0x88, 0x00]), Some((24_000, 2)));
    assert_eq!(said(&[0xEB, 0x09, 0x88, 0x00]), Some((24_000, 1)));
    // A rate written out: 44,100 in 24 bits.
    assert_eq!(said(&[0x17, 0x80, 0x56, 0x22, 0x10]), Some((44_100, 2)));
    // Main profile, no channel layout, 7.1, 96 kHz, and one cut short.
    for bad in [
        &[0x0A, 0x10][..],
        &[0x12, 0x00],
        &[0x12, 0x38],
        &[0x10, 0x10],
        &[0x12],
        &[],
    ] {
        assert_eq!(said(bad), None, "{bad:x?}");
    }
}
