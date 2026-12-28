use super::streams::*;
use super::wire::*;
use crate::ipc::{Bytes, MAX_MESSAGE, decode_all, encode};

fn open(stream: u32, codec: Codec) -> ToCodec {
    ToCodec::Open {
        stream,
        codec,
        setup: Bytes(vec![1]),
    }
}

fn packet(stream: u32) -> ToCodec {
    ToCodec::Packet {
        stream,
        time: 0,
        key: true,
        data: Bytes(vec![0; 4]),
    }
}

fn picture(stream: u32, width: u32, height: u32, bytes: usize) -> FromCodec {
    FromCodec::Picture {
        stream,
        time: 0,
        width,
        height,
        matrix: Matrix::Bt709,
        full_range: false,
        data: Bytes(vec![0; bytes]),
    }
}

fn small(stream: u32) -> FromCodec {
    picture(stream, 48, 48, 48 * 48 * 3 / 2)
}

fn sound(stream: u32, rate: u32, channels: u16, bytes: usize) -> FromCodec {
    FromCodec::Sound {
        stream,
        time: 0,
        rate,
        channels,
        data: Bytes(vec![0; bytes]),
    }
}

const READY: FromCodec = FromCodec::Ready {
    version: CODEC_VERSION,
};

/// A ready process with a stream of pictures, 1, and one of sound, 2.
fn both() -> Streams {
    let mut streams = Streams::new();
    assert_eq!(streams.received(&READY), Ok(Verdict::Good));
    for (stream, codec) in [(1, Codec::H264), (2, Codec::Aac)] {
        assert_eq!(streams.sent(&open(stream, codec)), Ok(Verdict::Good));
        assert_eq!(
            streams.received(&FromCodec::Opened { stream }),
            Ok(Verdict::Good)
        );
    }
    streams
}

fn broke(result: Result<Verdict, Breach>) -> &'static str {
    match result {
        Err(Breach(rule)) => rule,
        Ok(verdict) => panic!("{verdict:?}, not a breach"),
    }
}

#[test]
fn a_stream_is_opened_fed_used_and_ended() {
    let mut streams = both();
    assert!(!streams.owed());
    assert!(streams.takes_packet(1, 4));
    assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
    assert!(streams.owed());
    for message in [FromCodec::Taken { stream: 1 }, small(1)] {
        assert_eq!(streams.received(&message), Ok(Verdict::Good));
    }
    assert!(!streams.owed());
    assert_eq!(
        streams.sent(&ToCodec::Used { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(
        streams.sent(&ToCodec::Drain { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert!(streams.owed() && !streams.takes_packet(1, 4));
    assert_eq!(
        streams.received(&FromCodec::Drained { stream: 1 }),
        Ok(Verdict::Good)
    );
    // Ended, and played on from another place.
    assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
    assert_eq!(
        streams.received(&sound(2, 48_000, 2, 1_024 * 8)),
        Ok(Verdict::Good)
    );
    assert_eq!(
        streams.sent(&ToCodec::Close { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(streams.len(), 1);
}

#[test]
fn what_a_flush_or_a_close_overtakes_is_late_and_no_breach() {
    let mut streams = both();
    assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
    assert_eq!(
        streams.sent(&ToCodec::Flush { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert!(!streams.takes_packet(1, 4));
    assert_eq!(
        streams.received(&FromCodec::Taken { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(streams.received(&small(1)), Ok(Verdict::Late));
    assert_eq!(
        streams.received(&FromCodec::Flushed { stream: 1 }),
        Ok(Verdict::Good)
    );
    // The late picture is not waited for.
    assert_eq!(
        broke(streams.sent(&ToCodec::Used { stream: 1 })),
        "a picture used that never came"
    );
    // An end that a flush overtakes.
    assert_eq!(
        streams.sent(&ToCodec::Drain { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(
        streams.sent(&ToCodec::Flush { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(
        streams.received(&FromCodec::Drained { stream: 1 }),
        Ok(Verdict::Late)
    );
    assert_eq!(
        streams.received(&FromCodec::Flushed { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert!(streams.takes_packet(1, 4));
    // Closed at one end, and failed at the other.
    assert_eq!(
        streams.sent(&ToCodec::Close { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(streams.received(&small(1)), Ok(Verdict::Late));
    assert_eq!(
        streams.received(&FromCodec::Failed { stream: 2 }),
        Ok(Verdict::Good)
    );
    assert_eq!(streams.sent(&packet(2)), Ok(Verdict::Late));
    assert!(streams.is_empty());
}

#[test]
fn a_renderer_out_of_place_is_a_breach() {
    let mut streams = both();
    let long = |stream, bytes| ToCodec::Packet {
        stream,
        time: 0,
        key: false,
        data: Bytes(vec![0; bytes]),
    };
    let setup = |stream, bytes| ToCodec::Open {
        stream,
        codec: Codec::H264,
        setup: Bytes(vec![0; bytes]),
    };
    for (message, rule) in [
        (packet(3), "a stream never opened"),
        (open(2, Codec::H264), "a stream's number used again"),
        (setup(3, 0), "a setup of a wrong size"),
        (setup(3, MAX_SETUP_BYTES + 1), "a setup of a wrong size"),
        (long(1, 0), "a packet of a wrong size"),
        (long(1, MAX_PACKET_BYTES + 1), "a packet of a wrong size"),
        (
            ToCodec::Used { stream: 1 },
            "a picture used that never came",
        ),
    ] {
        assert_eq!(broke(streams.sent(&message)), rule);
    }
    assert_eq!(
        streams.sent(&long(1, MAX_PACKET_BYTES)),
        Ok(Verdict::Good),
        "the longest packet"
    );
    for _ in 1..MAX_UNTAKEN {
        assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
    }
    assert!(!streams.takes_packet(1, 4));
    assert_eq!(broke(streams.sent(&packet(1))), "too many packets");
    assert_eq!(
        streams.sent(&ToCodec::Drain { stream: 1 }),
        Ok(Verdict::Good)
    );
    let early = "an end before the flush or the end was answered";
    assert_eq!(broke(streams.sent(&ToCodec::Drain { stream: 1 })), early);
    assert_eq!(
        streams.sent(&ToCodec::Flush { stream: 2 }),
        Ok(Verdict::Good)
    );
    for (message, rule) in [
        (
            packet(1),
            "a packet before the flush or the end was answered",
        ),
        (
            packet(2),
            "a packet before the flush or the end was answered",
        ),
        (ToCodec::Drain { stream: 2 }, early),
        (ToCodec::Flush { stream: 2 }, "a flush in a flush"),
        (ToCodec::Used { stream: 2 }, "a picture used after a flush"),
    ] {
        assert_eq!(broke(streams.sent(&message)), rule);
    }
    for stream in 3..=MAX_STREAMS as u32 {
        assert_eq!(streams.sent(&open(stream, Codec::Aac)), Ok(Verdict::Good));
    }
    assert_eq!(
        broke(streams.sent(&open(99, Codec::Aac))),
        "too many streams"
    );
}

#[test]
fn a_decoder_out_of_place_is_a_breach() {
    let mut streams = Streams::new();
    assert_eq!(
        broke(streams.received(&FromCodec::Opened { stream: 1 })),
        "a message before it was ready"
    );
    assert_eq!(
        broke(streams.received(&FromCodec::Ready {
            version: CODEC_VERSION + 1
        })),
        "another version"
    );
    let mut streams = both();
    assert_eq!(streams.sent(&open(3, Codec::H264)), Ok(Verdict::Good));
    for (message, rule) in [
        (READY, "ready twice"),
        (FromCodec::Opened { stream: 1 }, "a stream opened twice"),
        (small(3), "a message of a stream not opened yet"),
        (small(4), "a stream never opened"),
        (
            FromCodec::Taken { stream: 1 },
            "a packet taken that was never sent",
        ),
        (small(2), "a picture of sound, or sound of pictures"),
        (
            sound(1, 48_000, 2, 8),
            "a picture of sound, or sound of pictures",
        ),
        (FromCodec::Flushed { stream: 1 }, "a flush no one asked for"),
        (
            FromCodec::Drained { stream: 1 },
            "an end no one asked for, or before its packets",
        ),
    ] {
        assert_eq!(broke(streams.received(&message)), rule);
    }
    // An end said while a packet is out.
    assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
    assert_eq!(
        streams.sent(&ToCodec::Drain { stream: 1 }),
        Ok(Verdict::Good)
    );
    assert_eq!(
        broke(streams.received(&FromCodec::Drained { stream: 1 })),
        "an end no one asked for, or before its packets"
    );
    for _ in 0..MAX_PICTURES {
        assert_eq!(streams.received(&small(1)), Ok(Verdict::Good));
    }
    // It waits for the renderer now, and is not one that hangs.
    let owed_by_third = streams.owed();
    assert!(owed_by_third, "stream 3 is yet to open");
    assert_eq!(
        streams.received(&FromCodec::Opened { stream: 3 }),
        Ok(Verdict::Good)
    );
    assert!(!streams.owed());
    assert_eq!(broke(streams.received(&small(1))), "too much ahead");
    for _ in 0..MAX_SOUNDS {
        assert_eq!(streams.received(&sound(2, 44_100, 1, 4)), Ok(Verdict::Good));
    }
    assert_eq!(
        broke(streams.received(&sound(2, 44_100, 1, 4))),
        "too much ahead"
    );
}

#[test]
fn a_picture_and_a_block_of_sound_are_what_they_say() {
    let size = "a picture of a size no decoder gives";
    let bytes = "a picture's bytes, not as many as its size";
    for (message, rule) in [
        (picture(1, 47, 48, 47 * 48 + 48 * 24), size),
        (picture(1, 48, 47, 48 * 47 + 48 * 24), size),
        (picture(1, MAX_WIDTH + 1, 48, 0), size),
        (picture(1, 48, MAX_HEIGHT + 1, 0), size),
        (picture(1, u32::MAX, u32::MAX, 0), size),
        (picture(1, 48, 48, 48 * 48 * 3 / 2 - 1), bytes),
        (picture(1, 48, 48, 48 * 48 * 3 / 2 + 1), bytes),
        (sound(2, 7_999, 1, 4), "sound no decoder gives"),
        (sound(2, 48_001, 1, 4), "sound no decoder gives"),
        (sound(2, 48_000, 0, 4), "sound no decoder gives"),
        (sound(2, 48_000, 7, 28), "sound no decoder gives"),
        (sound(2, 48_000, 2, 0), "a block of sound of a wrong size"),
        (sound(2, 48_000, 2, 12), "a block of sound of a wrong size"),
        (
            sound(2, 48_000, 1, (MAX_BLOCK + 1) * 4),
            "a block of sound of a wrong size",
        ),
    ] {
        assert_eq!(broke(both().received(&message)), rule, "{rule}");
    }
    // Odd sides have the chroma of the even ones above them; the
    // largest, and the largest block, are taken.
    let (w, h) = (MAX_WIDTH as usize, MAX_HEIGHT as usize);
    for message in [
        picture(1, 49, 51, 49 * 51 + 50 * 26),
        picture(1, MAX_WIDTH, MAX_HEIGHT, w * h / 2 * 3),
        sound(2, 8_000, 6, MAX_BLOCK * 24),
    ] {
        assert_eq!(both().received(&message), Ok(Verdict::Good));
        assert!(encode(&message).len() <= MAX_MESSAGE);
    }
}

#[test]
fn a_sample_that_is_no_number_is_silent() {
    let of = |values: &[f32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };
    let given = of(&[0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0]);
    assert_eq!(samples(&given), [0.5, 0.0, 0.0, 0.0, -1.0]);
}

#[test]
fn every_message_decodes_as_it_was_and_has_a_tag_of_its_own() {
    for message in [
        open(1, Codec::Aac),
        packet(1),
        ToCodec::Used { stream: 1 },
        ToCodec::Flush { stream: 2 },
        ToCodec::Drain { stream: 3 },
        ToCodec::Close { stream: 4 },
    ] {
        assert_eq!(decode_all::<ToCodec>(&encode(&message)), Ok(message));
    }
    for message in [
        READY,
        FromCodec::Opened { stream: 1 },
        FromCodec::Taken { stream: 1 },
        small(1),
        sound(2, 48_000, 2, 8),
        FromCodec::Flushed { stream: 1 },
        FromCodec::Drained { stream: 1 },
        FromCodec::Failed { stream: 1 },
    ] {
        assert_eq!(decode_all::<FromCodec>(&encode(&message)), Ok(message));
    }
    let mut tags: Vec<u16> = ToCodec::tags()
        .into_iter()
        .chain(FromCodec::tags())
        .map(|(_, tag)| tag)
        .collect();
    assert!(tags.iter().all(|tag| (200..300).contains(tag)));
    let all = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(tags.len(), all);
}

#[test]
fn no_packet_goes_before_its_stream_is_opened() {
    let mut streams = Streams::new();
    assert_eq!(streams.received(&READY), Ok(Verdict::Good));
    assert_eq!(streams.sent(&open(1, Codec::H264)), Ok(Verdict::Good));
    assert!(!streams.takes_packet(1, 4) && !streams.takes_end(1));
    let early = "a packet before its stream was opened";
    assert_eq!(broke(streams.sent(&packet(1))), early);
    let opened = FromCodec::Opened { stream: 1 };
    assert_eq!(streams.received(&opened), Ok(Verdict::Good));
    assert!(streams.takes_packet(1, 4) && streams.takes_end(1));
    assert_eq!(streams.sent(&packet(1)), Ok(Verdict::Good));
}

#[test]
fn the_packets_in_flight_have_a_limit_of_bytes_over_all_streams() {
    let mut streams = both();
    let long = |stream| ToCodec::Packet {
        stream,
        time: 0,
        key: true,
        data: Bytes(vec![0; MAX_PACKET_BYTES]),
    };
    let most = MAX_UNTAKEN_BYTES / MAX_PACKET_BYTES;
    for at in 0..most {
        let stream = 1 + at as u32 % 2;
        assert!(streams.takes_packet(stream, MAX_PACKET_BYTES));
        assert_eq!(streams.sent(&long(stream)), Ok(Verdict::Good));
    }
    assert_eq!(streams.untaken_bytes(), MAX_UNTAKEN_BYTES);
    for stream in [1, 2] {
        assert!(!streams.takes_packet(stream, 1));
        let many = "too many bytes of packets";
        assert_eq!(broke(streams.sent(&packet(stream))), many);
    }
    // One taken makes room for one, whichever stream it was of; and what
    // a stream has in flight goes with it.
    let taken = FromCodec::Taken { stream: 1 };
    assert_eq!(streams.received(&taken), Ok(Verdict::Good));
    assert!(streams.takes_packet(2, MAX_PACKET_BYTES));
    assert!(!streams.takes_packet(2, MAX_PACKET_BYTES + 1));
    let close = ToCodec::Close { stream: 2 };
    assert_eq!(streams.sent(&close), Ok(Verdict::Good));
    assert_eq!(streams.untaken_bytes(), MAX_PACKET_BYTES);
}
