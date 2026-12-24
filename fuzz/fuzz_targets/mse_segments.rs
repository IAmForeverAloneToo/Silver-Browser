//! Media Source Extensions' segments (`media::segments`) from arbitrary
//! bytes. The first byte picks the format, the second how the rest is
//! cut. Cut or whole, a stream must give the same pieces and the same
//! end; its frames' bytes are at most what was appended.

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use media::segments::{Container, Piece, SegmentReader};

fuzz_target!(|data: &[u8]| {
    let [format, cut, bytes @ ..] = data else {
        return;
    };
    let container = if format & 1 == 0 {
        Container::Mp4
    } else {
        Container::WebM
    };
    let mut whole = Vec::new();
    let mut reader = SegmentReader::new(container);
    let end = reader.append(bytes, &mut whole);
    let mut given = 0;
    for piece in &whole {
        if let Piece::Frame(frame) = piece {
            given += frame.data.len();
            assert!(frame.duration >= 0);
        }
    }
    assert!(given <= bytes.len());

    let mut pieces = Vec::new();
    let mut cut_reader = SegmentReader::new(container);
    let mut cut_end = Ok(());
    // Sizes that change, so that each part of a header is cut somewhere.
    let (mut rest, mut len) = (bytes, usize::from(*cut) + 1);
    while !rest.is_empty() && cut_end.is_ok() {
        let (piece, after) = rest.split_at(len.min(rest.len()));
        cut_end = cut_reader.append(piece, &mut pieces);
        rest = after;
        len = len * 5 % 263 + 1;
    }
    assert_eq!(whole, pieces);
    assert_eq!(end, cut_end);
    if end.is_ok() {
        assert_eq!(reader.in_media_segment(), cut_reader.in_media_segment());
    }

    // After a reset it reads on, as from the start of a segment.
    reader.reset();
    assert!(!reader.in_media_segment());
    let _ = reader.append(bytes, &mut Vec::new());
});
