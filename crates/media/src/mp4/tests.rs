use crate::segments::tests::{Sample, avc1, bx, fragment, moov, mp4_stream, mp4a, trak, words};
use crate::{ByteSource, Bytes, Demuxer, Error, Hint, Packet};
use std::cell::RefCell;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Coded out of order, 30 pictures a second, an edit past the first shift.
const REORDERED: &[u8] =
    include_bytes!("../../../engine/tests/khronos/resources/npot-video-1920x1080.mp4");

fn open(bytes: &[u8]) -> Result<Demuxer, Error> {
    Demuxer::open(Box::new(Bytes::new(bytes.to_vec())), &Hint::default())
}

fn rest(demuxer: &mut Demuxer) -> Vec<Packet> {
    std::iter::from_fn(|| demuxer.next_packet().expect("a packet")).collect()
}

/// Times of `packets` of `track`, in whole microseconds.
fn times(packets: &[Packet], track: u32) -> Vec<i64> {
    let of = packets.iter().filter(|p| p.track == track);
    of.map(|p| (p.time * 1e6).round() as i64).collect()
}

/// The tree's MP4 clips, each with what the reference browser makes of it:
/// its length and its pictures' last time and the sum of them all, in
/// microseconds, and how many there are. Each was shown there at the time
/// it has here, played or sought (159, 2026-12-25); of `npot-video.mp4`,
/// the last holds no picture.
#[test]
fn the_trees_clips_have_the_reference_browsers_times() {
    let mut clips = 0;
    for line in include_str!("../../fixtures/mp4-times.txt").lines() {
        let mut words = line.split(' ');
        let path = words.next().expect("a path");
        let said: Vec<i64> = words.map(|w| w.parse().expect("a number")).collect();
        let [length, count, last, sum] = said[..] else {
            panic!("{line}")
        };
        let bytes = std::fs::read(format!("{}/../{path}", env!("CARGO_MANIFEST_DIR")));
        let mut demuxer = open(&bytes.expect(path)).expect(path);
        let here = demuxer.duration().expect("a length") * 1e6;
        assert!((here - length as f64).abs() < 1000.0, "{path}: {here}");
        let pictures = demuxer.tracks().iter().find(|t| t.is_picture());
        let track = pictures.expect("pictures").id;
        let mut shown = times(&rest(&mut demuxer), track);
        shown.retain(|&time| time >= 0);
        let here = [
            shown.len() as i64,
            shown.iter().copied().max().unwrap_or(-1),
            shown.iter().sum(),
        ];
        assert_eq!(here, [count, last, sum], "{path}");
        clips += 1;
    }
    assert!(clips > 20);
}

/// A track whose tables are `tables`.
struct Whole<'a> {
    scale: u32,
    /// Each edit's length and the media's time it starts at.
    edits: &'a [[u32; 2]],
    entry: Vec<u8>,
    tables: Vec<Vec<u8>>,
}

/// A file of `tracks`, `data` in its `mdat`, which comes first so that a
/// chunk's place does not depend on the tables: `data` starts at 24.
fn file(tracks: &[Whole<'_>], data: &[u8]) -> Vec<u8> {
    let traks: Vec<u8> = tracks
        .iter()
        .zip(1..)
        .flat_map(|(track, id)| {
            let count = track.edits.len() as u32;
            let edits: Vec<u32> = track
                .edits
                .iter()
                .flat_map(|&[length, start]| [length, start, 0x1_0000])
                .collect();
            let elst = bx(b"elst", &[&words(&[0, count]), &words(&edits)]);
            let stsd = bx(b"stsd", &[&words(&[0, 1]), &track.entry]);
            let stbl = bx(b"stbl", &[&stsd, &track.tables.concat()]);
            let mdhd = bx(b"mdhd", &[&words(&[0, 0, 0, track.scale, 0, 0])]);
            bx(
                b"trak",
                &[
                    &bx(b"tkhd", &[&words(&[0, 0, 0, id]), &[0; 68]]),
                    &bx(b"edts", &[&elst]),
                    &bx(
                        b"mdia",
                        &[&mdhd, &bx(b"hdlr", &[&[0; 24]]), &bx(b"minf", &[&stbl])],
                    ),
                ],
            )
        })
        .collect();
    let mvhd = bx(b"mvhd", &[&words(&[0, 0, 0, 1000, 2500]), &[0; 80]]);
    [
        bx(b"ftyp", &[b"isom", &[0; 4]]),
        bx(b"mdat", &[data]),
        bx(b"moov", &[&mvhd, &traks]),
    ]
    .concat()
}

fn table(kind: &[u8; 4], count: u32, entries: &[u32]) -> Vec<u8> {
    bx(kind, &[&words(&[0, count]), &words(entries)])
}

/// Six pictures of a 1,000th's ticks, shown 40 apart, two chunks of them:
/// I P B, I P B; each B shown between the two before it.
fn pictures(edits: &[[u32; 2]]) -> Whole<'_> {
    Whole {
        scale: 1000,
        edits,
        entry: avc1(),
        tables: vec![
            table(b"stts", 1, &[6, 40]),
            table(b"ctts", 5, &[1, 40, 1, 80, 2, 0, 0, 7, 2, 0]),
            table(b"stss", 2, &[1, 4]),
            bx(b"stsz", &[&words(&[0, 0, 6, 1, 2, 3, 4, 5, 6])]),
            table(b"stsc", 2, &[1, 4, 1, 2, 2, 1]),
            bx(b"co64", &[&words(&[0, 2, 0, 24, 0, 40])]),
        ],
    }
}

#[test]
fn pictures_coded_out_of_order_have_the_times_they_are_shown_at() {
    let mut demuxer = open(REORDERED).expect("a file");
    let track = demuxer.tracks()[0].id;
    let mut shown = times(&rest(&mut demuxer), track);
    let frame = |n: i64| n * 1_000_000 / 30;
    assert_eq!(shown[..7], [0, 9, 5, 1, 2, 3, 4].map(frame));
    shown.sort_unstable();
    let every: Vec<i64> = (0..shown.len() as i64).map(frame).collect();
    assert_eq!(shown, every);
    assert!(shown.len() > 30, "{}", shown.len());
}

#[test]
fn a_files_tables_say_where_its_frames_are_and_when() {
    let data: Vec<u8> = (0..30).collect();
    let mut demuxer = open(&file(&[pictures(&[[2500, 40]])], &data)).expect("a file");
    let packets = rest(&mut demuxer);
    assert_eq!(
        times(&packets, 1),
        [0, 80_000, 40_000, 80_000, 120_000, 160_000]
    );
    let read: Vec<&[u8]> = packets.iter().map(|p| &p.data[..]).collect();
    let want: [&[u8]; 6] = [
        &[0],
        &[1, 2],
        &[3, 4, 5],
        &[6, 7, 8, 9],
        &[16, 17, 18, 19, 20],
        &[21, 22, 23, 24, 25, 26],
    ];
    assert_eq!(read, want);
    // As long as there are pictures, whatever its edit says.
    assert_eq!(demuxer.duration(), Some(0.24));
    // Shown a tenth of a second late, by an empty edit.
    let late = file(&[pictures(&[[100, u32::MAX], [2500, 40]])], &data);
    let mut late = open(&late).expect("a file");
    assert_eq!(late.duration(), Some(0.34));
    assert_eq!(times(&rest(&mut late), 1)[..3], [100_000, 180_000, 140_000]);
}

#[test]
fn an_edit_ends_the_file_at_its_end() {
    let file = |edits: &[[u32; 2]]| {
        let mut file = open(&file(&[pictures(edits)], &[0; 60])).expect("a file");
        let shown = times(&rest(&mut file), 1);
        (file, shown)
    };
    // The second keyframe is shown at its end, and what follows after.
    let (mut short, shown) = file(&[[80, 40]]);
    assert_eq!(short.duration(), Some(0.08));
    assert_eq!(shown, [0, 80_000, 40_000]);
    for (to, left) in [(0.08, 3), (9.0, 3), (0.0, 3)] {
        assert_eq!(short.seek(to, 1), Ok(0.0), "{to}");
        assert_eq!(rest(&mut short).len(), left, "{to}");
    }
    // A picture past the end is read where one before it may need it.
    let (longer, shown) = file(&[[100, 40]]);
    assert_eq!((longer.duration(), shown.len()), (Some(0.1), 6));
    // One of several edits says nothing of the end.
    let (several, shown) = file(&[[40, 40], [100, 80]]);
    assert_eq!((several.duration(), shown.len()), (Some(0.24), 6));
    // Past the end is its last keyframe, not the file's first.
    let mut half = open(&self::file(&[sound(&[[500, 0]])], &[0; 60])).expect("a file");
    assert_eq!(half.seek(9.0, 1), Ok(0.48));
    assert_eq!(times(&rest(&mut half), 1), [480_000]);
}

#[test]
fn a_file_in_fragments_is_as_long_as_it_says() {
    // By its header, else by its index.
    let length = |header: u32, index: Vec<u8>| {
        let mut bytes = five();
        let at = bytes.windows(4).position(|w| w == b"mvhd").expect("one");
        bytes[at + 20..at + 24].copy_from_slice(&header.to_be_bytes());
        let first = bytes.windows(4).position(|w| w == b"moof").expect("one") - 4;
        bytes.splice(first..first, index);
        open(&bytes).expect("a file").duration()
    };
    let index = || sidx(0, false, &[(100, 1000); 5]);
    assert_eq!(length(4000, index()), Some(4.0));
    assert_eq!(length(0, index()), Some(5.0));
    assert_eq!(length(u32::MAX, index()), Some(5.0));
    assert_eq!(length(0, Vec::new()), None);
}

/// Sound of `sizes` beside the pictures: a second in 50 packets of a byte.
fn sound(edits: &[[u32; 2]]) -> Whole<'_> {
    Whole {
        scale: 48_000,
        edits,
        entry: mp4a(),
        tables: vec![
            table(b"stts", 1, &[50, 960]),
            bx(b"stsz", &[&words(&[0, 1, 50])]),
            table(b"stsc", 1, &[1, 50, 1]),
            table(b"stco", 1, &[24]),
        ],
    }
}

#[test]
fn a_seek_goes_to_the_last_key_picture_shown_by_then() {
    let bytes = file(&[pictures(&[[2500, 40]]), sound(&[])], &[0; 60]);
    let mut demuxer = open(&bytes).expect("a file");
    for (to, at, left) in [
        (0.0, 0.0, 6),
        (0.079, 0.0, 6),
        (0.08, 0.08, 3),
        (0.1, 0.08, 3),
        (9.0, 0.08, 3),
    ] {
        assert_eq!(demuxer.seek(to, 1), Ok(at), "{to}");
        let packets = rest(&mut demuxer);
        assert_eq!(times(&packets, 1).len(), left, "{to}");
        let heard = times(&packets, 2)[0];
        assert_eq!(heard, (at * 1e6).round() as i64, "{to}");
    }
    // By the sound, whose every packet can be started at.
    assert_eq!(demuxer.seek(0.51, 2), Ok(0.5));
}

#[test]
fn sound_from_before_the_start_is_trimmed() {
    // An encoder's delay of a packet and a third.
    let bytes = file(&[sound(&[[2500, 1280]])], &[0; 60]);
    let packets = rest(&mut open(&bytes).expect("a file"));
    let said: Vec<(i64, u32)> = packets[..3]
        .iter()
        .map(|p| ((p.time * 1e6).round() as i64, p.trim_start))
        .collect();
    // A decoder drops no more than a packet has.
    assert_eq!(said, [(0, 1280), (0, 320), (13_333, 0)]);
}

#[test]
fn a_file_in_fragments_gives_what_its_segments_give() {
    use crate::segments::{Container, Piece, SegmentReader};
    let bytes = mp4_stream();
    let mut pieces = Vec::new();
    let read = SegmentReader::new(Container::Mp4).append(&bytes, &mut pieces);
    assert_eq!(read, Ok(()));
    let mut demuxer = open(&bytes).expect("a file");
    assert_eq!(demuxer.duration(), Some(2.5));
    let packets = rest(&mut demuxer);
    for track in [1, 2] {
        let segments: Vec<(i64, &[u8])> = pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Frame(f) if f.track == track => Some((f.time, &f.data[..])),
                _ => None,
            })
            .collect();
        let of = packets.iter().filter(|p| p.track == track);
        let file: Vec<(i64, &[u8])> = of
            .map(|p| ((p.time * 1e6).round() as i64, &p.data[..]))
            .collect();
        assert_eq!(file, segments);
        assert!(!file.is_empty());
    }
}

/// Five fragments of a second: a key picture and one after it.
fn five() -> Vec<u8> {
    let mut bytes = [
        bx(b"ftyp", &[b"iso6", &[0; 4]]),
        moov(&[trak(1, 1000, None, &avc1())]),
    ]
    .concat();
    let samples: [Sample<'_>; 2] = [(500, 0, true, b"key"), (500, 0, false, b"on")];
    for n in 0..5 {
        bytes.extend(fragment(&[(1, n * 1000, &samples)]));
    }
    bytes
}

#[test]
fn a_seek_finds_its_fragment_forward_and_back() {
    let mut demuxer = open(&five()).expect("a file");
    for (to, at, left) in [(3.7, 3.0, 4), (1.0, 1.0, 8), (0.2, 0.0, 10), (99.0, 4.0, 2)] {
        assert_eq!(demuxer.seek(to, 1), Ok(at), "{to}");
        let packets = rest(&mut demuxer);
        assert_eq!(packets.len(), left, "{to}");
        assert_eq!(packets[0].data, b"key", "{to}");
        assert_eq!(times(&packets, 1)[0], (at * 1e6) as i64, "{to}");
    }
}

#[test]
fn a_fragment_that_says_no_time_follows_the_one_before() {
    // Its box is there under a name no one reads.
    let mut bytes = five();
    let boxes: Vec<usize> = (0..bytes.len() - 4)
        .filter(|&at| &bytes[at..at + 4] == b"tfdt")
        .collect();
    assert_eq!(boxes.len(), 5);
    for at in boxes {
        bytes[at..at + 4].copy_from_slice(b"free");
    }
    let mut demuxer = open(&bytes).expect("a file");
    let every: Vec<i64> = (0..10).map(|n| n * 500_000).collect();
    assert_eq!(times(&rest(&mut demuxer), 1), every);
    assert_eq!(demuxer.seek(3.7, 1), Ok(3.0));
    assert_eq!(times(&rest(&mut demuxer), 1), every[6..]);
}

#[test]
fn fragments_may_follow_a_files_own_samples() {
    // As some writers have it: the first second in the tables, here the six
    // pictures and the fifty sounds, the rest in fragments that say no time.
    let whole = file(&[pictures(&[]), sound(&[])], &[0; 60]);
    let moov = whole.windows(4).position(|w| w == b"moov").expect("one") + 4;
    let trex = [1, 2].map(|id| bx(b"trex", &[&words(&[0, id, 1, 0, 0, 0])]));
    let mvex = bx(b"mvex", &[&trex.concat()]);
    let key: [Sample<'_>; 2] = [(40, 40, true, b"k"), (40, 40, false, b"p")];
    let heard: [Sample<'_>; 1] = [(3840, 0, true, b"s")];
    let mut rests = Vec::new();
    for _ in 0..3 {
        rests.extend(fragment(&[(1, 0, &key), (2, 0, &heard)]));
    }
    while let Some(at) = rests.windows(4).position(|w| w == b"tfdt") {
        rests[at..at + 4].copy_from_slice(b"free");
    }
    let bytes = [
        &whole[..moov - 8],
        &bx(b"moov", &[&whole[moov..], &mvex]),
        &rests,
    ]
    .concat();
    let mut demuxer = open(&bytes).expect("a file");
    let packets = rest(&mut demuxer);
    let every = times(&packets, 1);
    assert_eq!(every[6..], [280, 320, 360, 400, 440, 480].map(|t| t * 1000));
    assert_eq!(times(&packets, 2)[50..], [1_000_000, 1_080_000, 1_160_000]);
    // Into a fragment, no table's picture before it; and back.
    for (to, at, left) in [(0.37, 0.36, 4), (0.2, 0.12, 9), (9.0, 0.44, 2)] {
        assert_eq!(demuxer.seek(to, 1), Ok(at), "{to}");
        let there = rest(&mut demuxer);
        assert_eq!(times(&there, 1).len(), left, "{to}");
        // The same where nothing was read before.
        let mut fresh = open(&bytes).expect("a file");
        assert_eq!(fresh.seek(to, 1), Ok(at), "{to}");
        for track in [1, 2] {
            let first = times(&rest(&mut fresh), track);
            assert_eq!(first, times(&there, track), "{to}, {track}");
            fresh.seek(to, 1).expect("again");
        }
    }
}

#[test]
fn a_seek_before_everything_goes_to_the_first_frame() {
    // Two fragments, the first of nothing.
    let bytes = [
        bx(b"ftyp", &[b"iso6", &[0; 4]]),
        moov(&[trak(1, 1000, None, &avc1())]),
        fragment(&[(1, 0, &[])]),
        fragment(&[(1, 5000, &[(500, 0, true, b"key")])]),
    ];
    let mut demuxer = open(&bytes.concat()).expect("a file");
    for to in [1.0, 5.2, 0.0] {
        assert_eq!(demuxer.seek(to, 1), Ok(5.0), "{to}");
        assert_eq!(times(&rest(&mut demuxer), 1), [5_000_000], "{to}");
    }
}

#[test]
fn tables_of_thousands_of_millions_take_no_time() {
    let many = u32::MAX;
    let track = Whole {
        scale: 48_000,
        edits: &[],
        entry: mp4a(),
        tables: vec![
            table(b"stts", 1, &[many, 1]),
            bx(b"stsz", &[&words(&[0, 1, many])]),
            table(b"stsc", 1, &[1, many, 1]),
            table(b"stco", 1, &[24]),
        ],
    };
    let began = std::time::Instant::now();
    let mut demuxer = open(&file(&[track], &[7; 60])).expect("a file");
    assert_eq!(demuxer.seek(40_000.0, 1), Ok(40_000.0));
    // Its bytes are not there.
    assert_eq!(demuxer.next_packet(), Err(Error::Ended));
    assert_eq!(demuxer.seek(0.0, 1), Ok(0.0));
    assert_eq!(
        demuxer.next_packet().expect("a packet").expect("one").data,
        [7]
    );
    assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
}

#[test]
fn tables_that_lie_are_refused_or_end() {
    let sound = |n: usize, table: Vec<u8>| {
        let mut track = sound(&[]);
        track.tables[n] = table;
        open(&file(&[track], &[0; 60]))
    };
    // More entries than there are bytes.
    assert!(sound(0, table(b"stts", 1 << 30, &[50, 960])).is_err());
    assert!(sound(3, table(b"stco", 2, &[24])).is_err());
    // Chunks of nothing.
    assert!(sound(2, table(b"stsc", 1, &[1, 0, 1])).is_err());
    // None, and one past the file.
    for (n, table) in [
        (3, table(b"stco", 0, &[])),
        (0, table(b"stts", 1, &[0, 960])),
    ] {
        let mut demuxer = sound(n, table).expect("a file");
        assert_eq!(demuxer.next_packet(), Ok(None));
        assert!(demuxer.seek(0.5, 1).is_ok());
    }
    let mut demuxer = sound(3, table(b"stco", 1, &[1 << 30])).expect("a file");
    assert_eq!(demuxer.next_packet(), Err(Error::Ended));
}

/// Bytes that count how often another place of them is gone to, or that
/// are gone.
struct Counted(Bytes, Arc<AtomicU64>);

impl Read for Counted {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.1.load(Ordering::Relaxed) == u64::MAX {
            // As a page's resource says it, whatever is asked after.
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        self.0.read(to)
    }
}

impl Seek for Counted {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        if self.1.load(Ordering::Relaxed) != u64::MAX {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        self.0.seek(to)
    }
}

impl ByteSource for Counted {
    fn length(&self) -> Option<u64> {
        self.0.length()
    }
    fn seekable(&self) -> bool {
        true
    }
}

fn counted(bytes: Vec<u8>) -> (Demuxer, Arc<AtomicU64>) {
    let gone_to = Arc::new(AtomicU64::new(0));
    let source = Counted(Bytes::new(bytes), gone_to.clone());
    let demuxer = Demuxer::open(Box::new(source), &Hint::default()).expect("a file");
    (demuxer, gone_to)
}

const MANY: u32 = 60;

/// Sixty fragments of a second, each larger than what is read at once, with
/// what `index` makes of where they start and how long they are: before
/// them, and after.
fn many(index: impl Fn(&[(u32, u32)]) -> (Vec<u8>, Vec<u8>)) -> Vec<u8> {
    let head = [
        bx(b"ftyp", &[b"iso6", &[0; 4]]),
        moov(&[trak(1, 1000, None, &avc1())]),
    ]
    .concat();
    let data = vec![9; 200_000];
    let samples: [Sample<'_>; 2] = [(500, 0, true, &data), (500, 0, false, b"on")];
    let fragments: Vec<Vec<u8>> = (0..MANY)
        .map(|n| fragment(&[(1, n * 1000, &samples)]))
        .collect();
    let places = |from: usize| {
        let mut at = from as u32;
        let each = fragments.iter().map(|f| {
            at += f.len() as u32;
            (at - f.len() as u32, f.len() as u32)
        });
        each.collect::<Vec<_>>()
    };
    let before = index(&places(0)).0.len();
    let (before, after) = index(&places(head.len() + before));
    [head, before, fragments.concat(), after].concat()
}

/// A `sidx` of parts of so many bytes and so long, `deeper` those of
/// further indexes, that starts at `time`.
fn sidx(time: u32, deeper: bool, parts: &[(u32, u32)]) -> Vec<u8> {
    let count = parts.len() as u32;
    let mut said = words(&[0, 1, 1000, time, 0, count]);
    for (size, length) in parts {
        let kind = if deeper { 1 << 31 } else { 0 };
        said.extend(words(&[size | kind, *length, 0x9000_0000]));
    }
    bx(b"sidx", &[&said])
}

/// Goes to a second near the end and back to one in the middle; how many
/// places of the file were gone to for it.
fn far(bytes: Vec<u8>) -> u64 {
    let (mut demuxer, gone_to) = counted(bytes);
    let before = gone_to.load(Ordering::Relaxed);
    for second in [55, 30, 56] {
        assert_eq!(
            demuxer.seek(f64::from(second) + 0.7, 1),
            Ok(f64::from(second))
        );
        let packet = demuxer.next_packet().expect("a packet").expect("one");
        assert_eq!(
            (packet.time, packet.data.len()),
            (f64::from(second), 200_000)
        );
    }
    gone_to.load(Ordering::Relaxed) - before
}

#[test]
fn a_far_seek_goes_by_the_files_index() {
    // With none, by each fragment before.
    let without = far(many(|_| Default::default()));
    assert!(without > 55, "{without}");
    let near = without / 4;
    let first = many(|all| {
        let parts: Vec<(u32, u32)> = all.iter().map(|&(_, size)| (size, 1000)).collect();
        (sidx(0, false, &parts), Vec::new())
    });
    let first = far(first);
    assert!(first < near, "{first} of {without}");
    // An index of three further ones, each before its twenty fragments.
    let parts = RefCell::new(Vec::new());
    let plain = many(|all| {
        *parts.borrow_mut() = all.to_vec();
        Default::default()
    });
    let parts = parts.into_inner();
    let (mut sizes, mut rest) = (Vec::new(), Vec::new());
    for (n, twenty) in (0..).zip(parts.chunks(20)) {
        let own: Vec<(u32, u32)> = twenty.iter().map(|p| (p.1, 1000)).collect();
        let bytes: u32 = own.iter().map(|p| p.0).sum();
        let from = twenty[0].0 as usize;
        let inner = sidx(n * 20_000, false, &own);
        sizes.push((inner.len() as u32 + bytes, 20_000));
        rest.extend(inner);
        rest.extend(&plain[from..from + bytes as usize]);
    }
    let head = &plain[..parts[0].0 as usize];
    let nested = [head, &sidx(0, true, &sizes), &rest].concat();
    let nested = far(nested);
    assert!(nested < near, "{nested} of {without}");
    let last = many(|all| {
        let mut said = words(&[0, 1, 0, MANY]);
        for (n, (place, _)) in (0..).zip(all) {
            said.extend(words(&[n * 1000, *place]));
            said.extend([1, 1, 1]);
        }
        let tfra = bx(b"tfra", &[&said]);
        let size = tfra.len() as u32 + 8 + 16;
        let mfro = bx(b"mfro", &[&words(&[0, size])]);
        (Vec::new(), bx(b"mfra", &[&tfra, &mfro]))
    });
    let last = far(last);
    assert!(last < near, "{last} of {without}");
}

#[test]
fn an_index_that_lies_is_done_without() {
    for parts in [
        // Into the middle of a fragment, past the file, all at one place.
        &[(77, 1000); 60][..],
        &[(u32::MAX >> 1, 1000); 60],
        &[(0, 0); 60],
    ] {
        far(many(|_| (sidx(0, false, parts), Vec::new())));
    }
    // Of a length past the file's, and one that is no index.
    for size in [u32::MAX, 0, 16] {
        far(many(|_| {
            (
                Vec::new(),
                bx(b"free", &[&bx(b"mfro", &[&words(&[0, size])])]),
            )
        }));
    }
}

#[test]
fn a_source_that_went_is_the_end_not_a_wait() {
    let (mut demuxer, read) = counted(many(|_| Default::default()));
    demuxer.next_packet().expect("a packet").expect("one");
    read.store(u64::MAX, Ordering::Relaxed);
    let next =
        std::iter::from_fn(|| Some(demuxer.next_packet())).find(|n| !matches!(n, Ok(Some(_))));
    assert_eq!(next, Some(Err(Error::Ended)));
}

#[test]
fn the_largest_numbers_do_not_wrap() {
    let most = u32::MAX;
    let samples = [[most, most], [most, i32::MAX as u32]];
    let mut track = pictures(&samples);
    track.tables[0] = table(b"stts", 1, &[most, most]);
    track.tables[1] = table(b"ctts", 2, &[1, i32::MAX as u32, most, 1 << 31]);
    track.tables[3] = bx(b"stsz", &[&words(&[0, most, most])]);
    track.tables[4] = table(b"stsc", 1, &[1, most, 1]);
    track.tables[5] = bx(b"co64", &[&words(&[0, 1, most, most - 1])]);
    for scale in [1, most] {
        track.scale = scale;
        let mut demuxer = open(&file(&[track], &[0; 60])).expect("a file");
        for time in [0.0, 1e3, 1e18, f64::MAX, f64::NAN, -1.0] {
            // Of no use, but no panic.
            assert_ne!(demuxer.seek(time, 1), Err(Error::Panicked));
            assert_ne!(demuxer.next_packet(), Err(Error::Panicked));
        }
        track = pictures(&[]);
        track.tables[0] = table(b"stts", 1, &[most, most]);
        track.tables[3] = bx(b"stsz", &[&words(&[0, 1, most])]);
        track.tables[4] = table(b"stsc", 1, &[1, most, 1]);
    }
}
