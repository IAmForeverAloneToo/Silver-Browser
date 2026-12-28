use super::*;
use crate::{Bytes, Demuxer, Hint, Packet, PictureCodec, SoundCodec};

const WEBM: &[u8] = include_bytes!("../../fixtures/clip.webm");

fn at_once(container: Container, bytes: &[u8]) -> (Vec<Piece>, Result<(), Error>) {
    let mut out = Vec::new();
    let read = SegmentReader::new(container).append(bytes, &mut out);
    (out, read)
}

/// `bytes` appended in pieces of `len`.
fn in_pieces(container: Container, bytes: &[u8], len: usize) -> (Vec<Piece>, Result<(), Error>) {
    let mut reader = SegmentReader::new(container);
    let mut out = Vec::new();
    for piece in bytes.chunks(len) {
        if let Err(e) = reader.append(piece, &mut out) {
            return (out, Err(e));
        }
    }
    (out, Ok(()))
}

fn frames(pieces: &[Piece], track: u32) -> Vec<&Coded> {
    pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Frame(f) if f.track == track => Some(f),
            _ => None,
        })
        .collect()
}

fn init(pieces: &[Piece]) -> &Init {
    match &pieces[0] {
        Piece::Init(init) => init,
        Piece::Frame(_) => panic!("a frame before its init"),
    }
}

/// The packets the file reader gives of track `id`.
fn packets(bytes: &[u8], id: u32) -> Vec<Packet> {
    let mut demuxer =
        Demuxer::open(Box::new(Bytes::new(bytes.to_vec())), &Hint::default()).expect("a clip");
    let mut out = Vec::new();
    while let Some(packet) = demuxer.next_packet().expect("a packet") {
        if packet.track == id {
            out.push(packet);
        }
    }
    out
}

pub(crate) fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend(body);
    out
}

pub(crate) fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

/// A `trak` of timescale `scale` whose sample entry is `entry`, its first
/// edit at `edit`.
pub(crate) fn trak(id: u32, scale: u32, edit: Option<u32>, entry: &[u8]) -> Vec<u8> {
    let edts = edit.map_or(Vec::new(), |at| {
        bx(
            b"edts",
            &[&bx(b"elst", &[&words(&[0, 1, 0, at, 0x1_0000])])],
        )
    });
    // Its samples come in fragments.
    let stbl = bx(
        b"stbl",
        &[
            &bx(b"stsd", &[&words(&[0, 1]), entry]),
            &bx(b"stts", &[&[0; 8]]),
            &bx(b"stsc", &[&[0; 8]]),
            &bx(b"stsz", &[&[0; 12]]),
            &bx(b"stco", &[&[0; 8]]),
        ],
    );
    bx(
        b"trak",
        &[
            &bx(b"tkhd", &[&words(&[0, 0, 0, id]), &[0; 68]]),
            &edts,
            &bx(
                b"mdia",
                &[
                    &bx(b"mdhd", &[&words(&[0, 0, 0, scale, 0, 0])]),
                    &bx(b"hdlr", &[&[0; 24]]),
                    &bx(b"minf", &[&stbl]),
                ],
            ),
        ],
    )
}

pub(crate) fn avc1() -> Vec<u8> {
    let mut body = vec![0; 78];
    body[24..28].copy_from_slice(&[0x07, 0x80, 0x04, 0x38]);
    bx(
        b"avc1",
        &[&body, &bx(b"avcC", &[&[1, 0x64, 0, 0x28, 0xFF]])],
    )
}

pub(crate) fn mp4a() -> Vec<u8> {
    mp4a_ending(&[6, 1, 2])
}

/// Its `esds` with `rest` after the decoder's setup.
pub(crate) fn mp4a_ending(rest: &[u8]) -> Vec<u8> {
    let mut body = vec![0; 28];
    body[17] = 2;
    body[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
    let specific = [5, 2, 0x11, 0x90];
    let mut config = vec![4, 13 + 4, 0x40, 0x15];
    config.extend([0; 11]);
    config.extend(specific);
    config.extend(rest);
    let mut es = vec![3, 3 + config.len() as u8, 0, 1, 0];
    es.extend(config);
    bx(b"mp4a", &[&body, &bx(b"esds", &[&[0; 4], &es])])
}

pub(crate) fn moov(traks: &[Vec<u8>]) -> Vec<u8> {
    let trex: Vec<u8> = (1..=traks.len() as u32)
        .flat_map(|id| bx(b"trex", &[&words(&[0, id, 1, 0, 0, 0])]))
        .collect();
    bx(
        b"moov",
        &[
            &bx(b"mvhd", &[&words(&[0, 0, 0, 1000, 2500]), &[0; 80]]),
            &traks.concat(),
            &bx(b"mvex", &[&trex]),
        ],
    )
}

/// A sample: how long it lasts, its shift, whether a keyframe, its bytes.
pub(crate) type Sample<'a> = (u32, i32, bool, &'a [u8]);

/// A `moof` and its `mdat`: each track's samples from a decode time on.
pub(crate) fn fragment(tracks: &[(u32, u32, &[Sample<'_>])]) -> Vec<u8> {
    let build = |base: u32| {
        let mut at = base;
        let trafs: Vec<u8> = tracks
            .iter()
            .flat_map(|&(id, decode, samples)| {
                let mut trun = words(&[0x0100_0F01, samples.len() as u32, at]);
                for &(duration, shift, key, data) in samples {
                    let flags = if key { 0x0200_0000 } else { 0x0101_0000 };
                    trun.extend(words(&[duration, data.len() as u32, flags, shift as u32]));
                    at += data.len() as u32;
                }
                bx(
                    b"traf",
                    &[
                        &bx(b"tfhd", &[&words(&[0x0002_0000, id])]),
                        &bx(b"tfdt", &[&words(&[0, decode])]),
                        &bx(b"trun", &[&trun]),
                    ],
                )
            })
            .collect();
        bx(b"moof", &[&bx(b"mfhd", &[&words(&[0, 1])]), &trafs])
    };
    // The samples begin past the `mdat`'s own header.
    let moof = build(build(0).len() as u32 + 8);
    let data: Vec<&[u8]> = tracks
        .iter()
        .flat_map(|(_, _, samples)| samples.iter().map(|s| s.3))
        .collect();
    [moof, bx(b"mdat", &data)].concat()
}

pub(crate) fn mp4_stream() -> Vec<u8> {
    let first = fragment(&[
        (
            1,
            0,
            &[
                (512, 1024, true, b"key"),
                (512, 1536, false, b"later"),
                (512, 0, false, b"between"),
            ],
        ),
        (
            2,
            0,
            &[(1024, 0, true, b"aac one"), (1024, 0, true, b"aac two")],
        ),
    ]);
    let second = fragment(&[(1, 1536, &[(512, 1024, true, b"again")])]);
    [
        bx(b"ftyp", &[b"iso6", &[0; 4]]),
        moov(&[
            trak(1, 15_360, Some(1024), &avc1()),
            trak(2, 48_000, None, &mp4a()),
        ]),
        bx(b"sidx", &[&words(&[0, 1, 1000, 0, 0, 0])]),
        first,
        bx(b"styp", &[b"msdh", &[0; 4]]),
        second,
    ]
    .concat()
}

#[test]
fn a_fragmented_mp4_gives_its_tracks_and_frames() {
    let (pieces, read) = at_once(Container::Mp4, &mp4_stream());
    assert_eq!(read, Ok(()));
    let init = init(&pieces);
    assert_eq!(init.duration, Some(2_500_000));
    assert_eq!(
        init.tracks[0].kind,
        TrackKind::Picture {
            codec: PictureCodec::H264,
            width: 1920,
            height: 1080,
            setup: vec![1, 0x64, 0, 0x28, 0xFF],
        }
    );
    assert_eq!(
        init.tracks[1].kind,
        TrackKind::Sound {
            codec: SoundCodec::Aac,
            rate: 48_000,
            channels: 2,
            setup: vec![0x11, 0x90],
        }
    );
    // The edit takes the first picture's shift back: it is shown at 0.
    let shown: Vec<(i64, i64, i64, bool, &[u8])> = frames(&pieces, 1)
        .iter()
        .map(|f| (f.decode, f.time, f.duration, f.key, &f.data[..]))
        .collect();
    assert_eq!(
        shown,
        [
            (-66_667, 0, 33_333, true, &b"key"[..]),
            (-33_334, 66_666, 33_334, false, b"later"),
            (0, 0, 33_333, false, b"between"),
            (33_333, 100_000, 33_333, true, b"again"),
        ]
    );
    let heard: Vec<(i64, i64, &[u8])> = frames(&pieces, 2)
        .iter()
        .map(|f| (f.time, f.duration, &f.data[..]))
        .collect();
    assert_eq!(
        heard,
        [(0, 21_333, &b"aac one"[..]), (21_333, 21_333, b"aac two")]
    );
}

#[test]
fn webm_gives_the_frames_the_file_reader_gives() {
    let (pieces, read) = at_once(Container::WebM, WEBM);
    assert_eq!(read, Ok(()));
    let init = init(&pieces);
    assert_eq!(init.tracks.len(), 2);
    for track in &init.tracks {
        let got = frames(&pieces, track.id);
        let want = packets(WEBM, track.id);
        // The last cluster of a file that does not say where it ends is
        // still open: its last picture waits for the next.
        assert!(got.len() + 1 >= want.len() && got.len() > 10);
        // The file reader takes Opus's pre-skip off the times; a buffer's
        // are the container's.
        let early = got[0].time as f64 / 1e6 - want[0].time;
        let skip = if track.id == 1 { 0.0 } else { 0.006 };
        assert!((early - skip).abs() < 2e-6, "{}: {early}", track.id);
        for (got, want) in got.iter().zip(&want) {
            assert_eq!(got.data, want.data);
            let off = got.time as f64 / 1e6 - want.time;
            assert!((off - early).abs() < 2e-6, "{}: {off}", track.id);
            assert!(got.duration > 0);
        }
        assert!(got[0].key);
    }
}

#[test]
fn where_a_stream_is_cut_changes_nothing() {
    let mp4 = mp4_stream();
    let whole = at_once(Container::Mp4, &mp4);
    for len in 1..mp4.len() {
        assert_eq!(
            in_pieces(Container::Mp4, &mp4, len),
            whole,
            "pieces of {len}"
        );
    }
    let whole = at_once(Container::WebM, WEBM);
    for len in [1, 2, 3, 7, 64, 1000, 4096] {
        assert_eq!(
            in_pieces(Container::WebM, WEBM, len),
            whole,
            "pieces of {len}"
        );
    }
}

#[test]
fn a_frame_is_given_as_soon_as_its_bytes_are_there() {
    let mp4 = mp4_stream();
    let key = mp4.windows(3).rposition(|w| w == b"key").unwrap();
    let mut reader = SegmentReader::new(Container::Mp4);
    let mut out = Vec::new();
    reader.append(&mp4[..key + 2], &mut out).unwrap();
    assert_eq!(out.len(), 1);
    assert!(reader.in_media_segment());
    reader.append(&mp4[key + 2..key + 3], &mut out).unwrap();
    assert_eq!(frames(&out, 1)[0].data, b"key");
}

#[test]
fn a_reset_keeps_the_tracks_and_drops_the_half_read() {
    let mp4 = mp4_stream();
    let moof = mp4.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let mut reader = SegmentReader::new(Container::Mp4);
    let mut out = Vec::new();
    reader.append(&mp4[..moof + 50], &mut out).unwrap();
    reader.reset();
    assert!(!reader.in_media_segment());
    out.clear();
    // The media segment again from its start, with no init before it.
    reader.append(&mp4[moof..], &mut out).unwrap();
    assert_eq!(frames(&out, 1).len(), 4);

    let cluster = WEBM
        .windows(4)
        .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
        .unwrap();
    let mut reader = SegmentReader::new(Container::WebM);
    out.clear();
    reader.append(&WEBM[..cluster + 40], &mut out).unwrap();
    assert!(reader.in_media_segment());
    reader.reset();
    out.clear();
    reader.append(&WEBM[cluster..], &mut out).unwrap();
    let (whole, _) = at_once(Container::WebM, WEBM);
    assert_eq!(out[..], whole[1..]);
}

#[test]
fn what_is_not_a_stream_is_refused_and_stays_so() {
    let mut reader = SegmentReader::new(Container::Mp4);
    let mut out = Vec::new();
    let refused = reader.append(b"<!doctype html>", &mut out);
    assert!(matches!(refused, Err(Error::Malformed(_))));
    assert_eq!(reader.append(&mp4_stream(), &mut out), refused);
    assert!(out.is_empty());
    reader.reset();
    assert_eq!(reader.append(&mp4_stream(), &mut out), Ok(()));

    let refused = |container, bytes: &[u8]| at_once(container, bytes).1.is_err();
    // Media before its init.
    assert!(refused(Container::Mp4, &fragment(&[(1, 0, &[])])));
    assert!(refused(Container::WebM, &[0x1F, 0x43, 0xB6, 0x75, 0x80]));
    assert!(refused(Container::WebM, b"<!doctype html>"));
}

/// The init of `mp4_stream()` and one fragment of `samples`, changed by
/// `change`.
fn changed(samples: &[Sample<'_>], change: impl Fn(&mut Vec<u8>)) -> Result<(), Error> {
    let mut fragment = fragment(&[(1, 0, samples)]);
    change(&mut fragment);
    let init = moov(&[trak(1, 15_360, None, &avc1())]);
    at_once(Container::Mp4, &[init, fragment].concat()).1
}

#[test]
fn a_fragment_that_lies_about_its_samples_is_refused() {
    let samples: &[Sample<'_>] = &[(512, 0, true, b"abcd"), (512, 0, false, b"efgh")];
    assert_eq!(changed(samples, |_| ()), Ok(()));
    let trun = |f: &Vec<u8>| f.windows(4).position(|w| w == b"trun").unwrap() + 4;
    let put = |f: &mut Vec<u8>, at: usize, n: u32| f[at..at + 4].copy_from_slice(&n.to_be_bytes());
    // More samples than the box holds, then more than any may.
    assert!(changed(samples, |f| put(f, trun(f) + 4, 3)).is_err());
    let many = changed(samples, |f| {
        // No field a sample: a count alone asks for four thousand million.
        put(f, trun(f), 0x0100_0001);
        put(f, trun(f) + 4, u32::MAX);
    });
    assert_eq!(many, Err(Error::TooLarge("a fragment's frames".to_owned())));
    let count = |n: usize| {
        changed(samples, |f| {
            put(f, trun(f), 0x0100_0001);
            put(f, trun(f) + 4, n as u32);
        })
    };
    assert_eq!(count(MAX_FRAMES), Ok(()));
    assert_eq!(count(MAX_FRAMES + 1), many);
    // Those of no bytes count, whatever run they are in.
    let empty = |runs: usize| {
        let trun = bx(b"trun", &[&words(&[0, MAX_FRAMES as u32 / 2])]);
        let tfhd = bx(b"tfhd", &[&words(&[0x0002_0000, 1])]);
        let tfdt = bx(b"tfdt", &[&words(&[0, 0])]);
        let traf = bx(b"traf", &[&tfhd, &tfdt, &trun.repeat(runs)]);
        let init = moov(&[trak(1, 15_360, None, &avc1())]);
        at_once(Container::Mp4, &[init, bx(b"moof", &[&traf])].concat()).1
    };
    assert_eq!((empty(2), empty(3)), (Ok(()), many));
    // The first sample inside the `moof`, and past the `mdat`.
    assert!(changed(samples, |f| put(f, trun(f) + 8, 0)).is_err());
    assert!(changed(samples, |f| put(f, trun(f) + 16, 60)).is_err());
}

#[test]
fn a_fragments_first_sample_may_have_flags_of_its_own() {
    // How most fragments say it: later pictures by default, the first a
    // keyframe.
    let mut trun = words(&[0x0100_0205, 3, 0, 0x0200_0000]);
    trun.extend(words(&[2, 2, 2]));
    let build = |base: u32| {
        let mut trun = trun.clone();
        trun[8..12].copy_from_slice(&base.to_be_bytes());
        let traf = bx(
            b"traf",
            &[
                &bx(b"tfhd", &[&words(&[0x0002_0028, 1, 512, 0x0101_0000])]),
                &bx(b"tfdt", &[&words(&[0, 0])]),
                &bx(b"trun", &[&trun]),
            ],
        );
        bx(b"moof", &[&traf])
    };
    let stream = [
        moov(&[trak(1, 15_360, None, &avc1())]),
        build(build(0).len() as u32 + 8),
        bx(b"mdat", &[b"aabbcc"]),
    ]
    .concat();
    let (pieces, read) = at_once(Container::Mp4, &stream);
    assert_eq!(read, Ok(()));
    let shown: Vec<(bool, &[u8])> = frames(&pieces, 1)
        .iter()
        .map(|f| (f.key, &f.data[..]))
        .collect();
    assert_eq!(shown, [(true, &b"aa"[..]), (false, b"bb"), (false, b"cc")]);
}

#[test]
fn a_webm_block_group_says_its_length_and_what_it_leans_on() {
    let element = |id: &[u8], body: &[u8]| [id, &[0x80 | body.len() as u8], body].concat();
    let block = |after: u8, data: &[u8]| element(&[0xA1], &[&[0x81, 0, after, 0], data].concat());
    let lasts = element(&[0x9B], &[40]);
    let key = element(&[0xA0], &[block(0, b"key"), lasts.clone()].concat());
    let leans = [block(40, b"leans"), lasts, element(&[0xFB], &[0xD8])].concat();
    let cluster = element(
        &[0x1F, 0x43, 0xB6, 0x75],
        &[element(&[0xE7], &[100]), key, element(&[0xA0], &leans)].concat(),
    );
    let init = WEBM
        .windows(4)
        .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
        .unwrap();
    let (pieces, read) = at_once(Container::WebM, &[&WEBM[..init], &cluster[..]].concat());
    assert_eq!(read, Ok(()));
    let shown: Vec<(i64, i64, bool, &[u8])> = frames(&pieces, 1)
        .iter()
        .map(|f| (f.time, f.duration, f.key, &f.data[..]))
        .collect();
    assert_eq!(
        shown,
        [
            (100_000, 40_000, true, &b"key"[..]),
            (140_000, 40_000, false, b"leans"),
        ]
    );
}

#[test]
fn encrypted_media_is_refused_by_name() {
    let mut entry = avc1();
    entry[4..8].copy_from_slice(b"encv");
    let stream = moov(&[trak(1, 15_360, None, &entry)]);
    assert_eq!(
        at_once(Container::Mp4, &stream).1,
        Err(Error::Unsupported("encrypted media".to_owned()))
    );
}
