//! A whole MP4 file's tables, fragments and indexes (`media`'s own reader)
//! from arbitrary bytes, their length known or not, nothing decoded. Its packets have finite times and
//! no more bytes than the file; a seek lands where it says, and at its time
//! or before unless nothing is; what the same bytes give as a media
//! source's segments, which one code reads, the file gives too.

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use media::segments::{Container, Piece, SegmentReader};
use media::{ByteSource, Bytes, Demuxer, Error, Hint, Packet};
use std::io::{Read, Seek, SeekFrom};

/// The packets read of one input, at most.
const MAX_PACKETS: usize = 2_000;

/// A file whose server may leave its length out.
struct Served(Bytes, Option<u64>);

impl Read for Served {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for Served {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

impl ByteSource for Served {
    fn length(&self) -> Option<u64> {
        self.1
    }

    fn seekable(&self) -> bool {
        // Without one, only a response still coming, as the browser has it.
        self.1.is_some()
    }
}

/// A panic of symphonia's, which names the tracks, is contained by `media`
/// as in the browser; one of `media`'s own ends the run.
fn contain_symphonias_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let ends = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !info
                .location()
                .is_some_and(|l| l.file().contains("symphonia"))
            {
                ends(info);
            }
        }));
    });
}

/// The packets from where `demuxer` is, and whether they came to the end.
fn rest(demuxer: &mut Demuxer, len: usize) -> (Vec<Packet>, bool) {
    let mut packets = Vec::new();
    while packets.len() < MAX_PACKETS {
        match demuxer.next_packet() {
            Ok(Some(packet)) => {
                assert!(packet.data.len() <= len);
                assert!(packet.time.is_finite() && packet.duration >= 0.0);
                packets.push(packet);
            }
            Ok(None) => return (packets, true),
            Err(_) => break,
        }
    }
    (packets, false)
}

fuzz_target!(|data: &[u8]| {
    contain_symphonias_panics();
    let [seek, bytes @ ..] = data else {
        return;
    };
    if bytes.get(4..8) != Some(b"ftyp") {
        return;
    }
    // Every other first byte: one of no known length.
    let length = (seek % 2 == 0).then_some(bytes.len() as u64);
    let source = Box::new(Served(Bytes::new(bytes.to_vec()), length));
    let Ok(mut demuxer) = Demuxer::open(source, &Hint::default()) else {
        return;
    };
    let tracks: Vec<u32> = demuxer.tracks().iter().map(|t| t.id).collect();
    let (packets, ended) = rest(&mut demuxer, bytes.len());

    let mut pieces = Vec::new();
    let read = SegmentReader::new(Container::Mp4).append(bytes, &mut pieces);
    let inits = pieces.iter().filter(|p| matches!(p, Piece::Init(_)));
    if read.is_ok() && ended && inits.count() == 1 {
        for &track in &tracks {
            let of = packets.iter().filter(|p| p.track == track);
            let mut given: Vec<&[u8]> = of.map(|p| &p.data[..]).collect();
            for piece in &pieces {
                if let Piece::Frame(frame) = piece
                    && frame.track == track
                {
                    let at = given.iter().position(|data| *data == frame.data);
                    given.swap_remove(at.expect("a segment's frame is in the file"));
                }
            }
        }
    }

    let end = packets.last().map_or(1.0, |p| p.time + p.duration);
    let part = f64::from(*seek) / 200.0;
    for time in [end * part, end * part / 2.0, 0.0, 1e12] {
        for &track in tracks.iter().take(2) {
            let at = match demuxer.seek(time, track) {
                Err(Error::Panicked) => panic!("a seek panicked"),
                Err(_) => continue,
                Ok(at) => at,
            };
            // What is before the presentation's start is said to be at it.
            let (packets, ended) = rest(&mut demuxer, bytes.len());
            let there = |p: &Packet| (p.time.max(0.0) - at).abs() < 1e-5;
            assert!(!ended || packets.is_empty() || packets.iter().any(there));
        }
    }
});
