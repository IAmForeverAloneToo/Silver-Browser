//! WebM: the EBML header and `Segment`'s `Info` and `Tracks` as an
//! initialization segment, a `Cluster` as a media segment (the WebM byte
//! stream format).

use super::reader::{Fields, Held};
use super::{Coded, Init, InitTrack, MAX_HEADER_BYTES, Piece};
use crate::{
    Error, MAX_CHANNELS, MAX_PACKET_BYTES, MAX_TRACKS, MAX_VIDEO_SIZE, PictureCodec, SoundCodec,
    TrackKind,
};

fn malformed(what: &str) -> Error {
    Error::Malformed(what.to_owned())
}

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CLUSTER: u32 = 0x1F43_B675;
const CUES: u32 = 0x1C53_BB6B;
const TAGS: u32 = 0x1254_C367;
const CHAPTERS: u32 = 0x1043_A770;
const ATTACHMENTS: u32 = 0x1941_A469;
const VOID: u32 = 0xEC;
const CRC: u32 = 0xBF;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE: u32 = 0xFB;

/// What a frame lasts, in microseconds, when nothing in the stream says:
/// a thirtieth of a second.
const GUESS: i64 = 33_333;

/// A track of the last `Tracks`.
#[derive(Debug, Clone)]
struct Track {
    number: u64,
    /// None for a track neither of sound nor of pictures.
    kind: Option<TrackKind>,
    /// What each frame lasts, when it says.
    frame: Option<i64>,
    /// A frame whose length is the time to the next.
    waiting: Option<Coded>,
    /// The last length found so.
    last: Option<i64>,
}

#[derive(Debug, Default)]
pub(super) struct Reader {
    held: Held,
    passing: Option<u64>,
    /// Whether an EBML header was read with no `Segment` yet.
    opened: bool,
    /// Where the `Segment` ends; `u64::MAX` when it does not say.
    segment: Option<u64>,
    cluster: Option<Cluster>,
    /// Nanoseconds a tick is.
    scale: u64,
    length: Option<f64>,
    info: bool,
    tracks: Option<Vec<Track>>,
    /// Whether the init segment under way was given.
    given: bool,
}

#[derive(Debug, Clone, Copy)]
struct Cluster {
    end: u64,
    /// Its time in ticks, once read.
    time: Option<i64>,
}

/// An element's header.
struct Element {
    id: u32,
    /// None when it does not say.
    size: Option<u64>,
    header: usize,
}

impl Reader {
    pub(super) fn reset(&mut self) {
        let mut tracks = if self.given { self.tracks.take() } else { None };
        for track in tracks.iter_mut().flatten() {
            track.waiting = None;
            track.last = None;
        }
        *self = Reader {
            given: tracks.is_some(),
            tracks,
            scale: self.scale,
            ..Reader::default()
        };
        self.held.clear();
    }

    pub(super) fn in_media(&self) -> bool {
        self.cluster.is_some()
    }

    pub(super) fn append(&mut self, bytes: &[u8], out: &mut Vec<Piece>) -> Result<(), Error> {
        self.held.push(bytes);
        while self.step(out)? {}
        Ok(())
    }

    /// Ends the cluster under way: its last frames last as those before.
    fn end_cluster(&mut self, out: &mut Vec<Piece>) {
        self.cluster = None;
        for track in self.tracks.iter_mut().flatten() {
            if let Some(mut frame) = track.waiting.take() {
                frame.duration = track.last.unwrap_or(GUESS);
                out.push(Piece::Frame(frame));
            }
        }
    }

    /// Reads on by an element, or into one; whether there may be more.
    fn step(&mut self, out: &mut Vec<Piece>) -> Result<bool, Error> {
        if let Some(end) = self.passing {
            if !self.held.pass_to(end) {
                return Ok(false);
            }
            self.passing = None;
        }
        let at = self.held.at();
        if self.cluster.is_some_and(|c| c.end == at) {
            self.end_cluster(out);
        }
        if self.segment == Some(at) {
            self.segment = None;
        }
        let Some(element) = element(self.held.unread())? else {
            return Ok(false);
        };
        // An element of the level above ends a cluster that did not say
        // where it ends, and a new header ends such a `Segment` too.
        let upper = matches!(
            element.id,
            EBML | SEGMENT
                | SEEK_HEAD
                | INFO
                | TRACKS
                | CLUSTER
                | CUES
                | TAGS
                | CHAPTERS
                | ATTACHMENTS
        );
        if upper && let Some(cluster) = self.cluster {
            if cluster.end != u64::MAX {
                return Err(malformed("an element out of its place"));
            }
            self.end_cluster(out);
        }
        if element.id == EBML || element.id == SEGMENT {
            if self.segment.is_some_and(|end| end != u64::MAX) {
                return Err(malformed("an element out of its place"));
            }
            self.segment = None;
        }
        let body = at + element.header as u64;
        let within = self
            .cluster
            .map(|c| c.end)
            .or(self.segment)
            .unwrap_or(u64::MAX);
        let end = match element.size {
            Some(size) => {
                let end = body.checked_add(size).ok_or_else(|| malformed("a size"))?;
                if end > within {
                    return Err(malformed("an element past what holds it"));
                }
                end
            }
            None if element.id == SEGMENT || element.id == CLUSTER => within,
            None => return Err(malformed("an element without an end")),
        };
        match element.id {
            SEGMENT => {
                if !self.opened {
                    return Err(malformed("a Segment without its header"));
                }
                self.held.pass_to(body);
                self.opened = false;
                self.segment = Some(end);
                (self.info, self.length, self.given) = (false, None, false);
                (self.scale, self.tracks) = (1_000_000, None);
            }
            CLUSTER => {
                if !self.given {
                    return Err(malformed("a media segment before its init"));
                }
                self.held.pass_to(body);
                self.cluster = Some(Cluster { end, time: None });
            }
            EBML | INFO | TRACKS => {
                let Some(bytes) = whole(&mut self.held, body, end, MAX_HEADER_BYTES)? else {
                    return Ok(false);
                };
                match element.id {
                    EBML => self.opened = true,
                    _ if self.segment.is_none() || self.given => {
                        // A second one, or one after its media, says
                        // nothing new.
                    }
                    INFO => {
                        (self.scale, self.length) = info(bytes)?;
                        self.info = true;
                    }
                    _ => self.tracks = Some(tracks(bytes)?),
                }
                if self.info && !self.given && self.tracks.is_some() {
                    self.given = true;
                    out.push(Piece::Init(self.init()?));
                }
            }
            TIMESTAMP if self.cluster.is_some() => {
                let Some(bytes) = whole(&mut self.held, body, end, 8)? else {
                    return Ok(false);
                };
                let time = i64::try_from(number(bytes)?)
                    .map_err(|_| Error::TooLarge("a time".to_owned()))?;
                if let Some(cluster) = &mut self.cluster {
                    cluster.time = Some(time);
                }
            }
            SIMPLE_BLOCK | BLOCK_GROUP if self.cluster.is_some() => {
                let Some(bytes) = whole(&mut self.held, body, end, MAX_PACKET_BYTES)? else {
                    return Ok(false);
                };
                let time = self
                    .cluster
                    .and_then(|c| c.time)
                    .ok_or_else(|| malformed("a block before its cluster's time"))?;
                let mut lasts = None;
                let (block, key) = if element.id == SIMPLE_BLOCK {
                    (bytes, None)
                } else {
                    let (mut block, mut key) = (None, true);
                    let mut fields = Fields(bytes);
                    while let Some((id, body)) = child(&mut fields)? {
                        match id {
                            BLOCK => block = Some(body),
                            BLOCK_DURATION => lasts = Some(number(body)?),
                            REFERENCE => key = false,
                            _ => {}
                        }
                    }
                    let block = block.ok_or_else(|| malformed("a group without its block"))?;
                    (block, Some(key))
                };
                let tracks = self.tracks.as_deref_mut().unwrap_or_default();
                take_block(block, key, time, lasts, self.scale, tracks, out)?;
            }
            SEEK_HEAD | CUES | TAGS | CHAPTERS | ATTACHMENTS
                if self.segment.is_some() || self.given =>
            {
                self.passing = Some(end);
            }
            VOID | CRC => self.passing = Some(end),
            // Inside a cluster, what a later version adds.
            _ if self.cluster.is_some() => self.passing = Some(end),
            _ => return Err(malformed("not a WebM element")),
        }
        Ok(true)
    }

    fn init(&self) -> Result<Init, Error> {
        let duration = match self.length {
            Some(ticks) => {
                let length = ticks * self.scale as f64 / 1e3;
                if !(0.0..=i64::MAX as f64 / 2.0).contains(&length) {
                    return Err(malformed("a length"));
                }
                Some(length as i64)
            }
            None => None,
        };
        let tracks: Vec<InitTrack> = self
            .tracks
            .iter()
            .flatten()
            .filter_map(|t| {
                Some(InitTrack {
                    id: u32::try_from(t.number).ok()?,
                    kind: t.kind.clone()?,
                })
            })
            .collect();
        if tracks.is_empty() {
            return Err(Error::Unsupported("no sound or picture track".to_owned()));
        }
        Ok(Init { duration, tracks })
    }
}

/// The element's body from `body` to `end`, read, when it is all there.
fn whole(held: &mut Held, body: u64, end: u64, most: usize) -> Result<Option<&[u8]>, Error> {
    let size = end - body;
    if size > most as u64 {
        return Err(Error::TooLarge("a WebM element".to_owned()));
    }
    if held.end() < end {
        return Ok(None);
    }
    held.pass_to(body);
    Ok(held.take(size as usize))
}

/// The element at the start of `bytes`; none when its header is not all
/// there.
fn element(bytes: &[u8]) -> Result<Option<Element>, Error> {
    let Some(&first) = bytes.first() else {
        return Ok(None);
    };
    let id_len = first.leading_zeros() as usize + 1;
    if id_len > 4 {
        return Err(malformed("not a WebM element"));
    }
    let Some(&second) = bytes.get(id_len) else {
        return Ok(None);
    };
    let id = bytes[..id_len]
        .iter()
        .fold(0, |n, &b| (n << 8) | u32::from(b));
    let size_len = second.leading_zeros() as usize + 1;
    if size_len > 8 {
        return Err(malformed("an element's size"));
    }
    let Some(size) = bytes.get(id_len..id_len + size_len) else {
        return Ok(None);
    };
    Ok(Some(Element {
        id,
        size: vint(size),
        header: id_len + size_len,
    }))
}

/// A variable-length number, its marker taken off; none for all ones,
/// which says "unknown".
fn vint(bytes: &[u8]) -> Option<u64> {
    let n = bytes.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b));
    let ones = (1u64 << (7 * bytes.len())) - 1;
    Some(n & ones).filter(|&n| n != ones)
}

/// The next element inside a whole one: its id and body.
fn child<'a>(fields: &mut Fields<'a>) -> Result<Option<(u32, &'a [u8])>, Error> {
    if fields.is_empty() {
        return Ok(None);
    }
    let Some(found) = element(fields.0)? else {
        return Err(malformed("a header cut short"));
    };
    fields.take(found.header)?;
    let size = found
        .size
        .and_then(|s| usize::try_from(s).ok())
        .ok_or_else(|| malformed("an element's size"))?;
    Ok(Some((found.id, fields.take(size)?)))
}

fn number(bytes: &[u8]) -> Result<u64, Error> {
    if bytes.len() > 8 {
        return Err(malformed("a number"));
    }
    Fields(bytes).number(bytes.len())
}

fn float(bytes: &[u8]) -> Result<f64, Error> {
    match bytes.len() {
        0 => Ok(0.0),
        4 => Ok(f64::from(f32::from_bits(number(bytes)? as u32))),
        8 => Ok(f64::from_bits(number(bytes)?)),
        _ => Err(malformed("a number")),
    }
}

/// `Info`'s tick in nanoseconds, and the length in ticks.
fn info(bytes: &[u8]) -> Result<(u64, Option<f64>), Error> {
    let (mut scale, mut length) = (1_000_000, None);
    let mut fields = Fields(bytes);
    while let Some((id, body)) = child(&mut fields)? {
        match id {
            0x002A_D7B1 => scale = number(body)?,
            0x4489 => length = Some(float(body)?),
            _ => {}
        }
    }
    if scale == 0 {
        return Err(malformed("a timescale of nothing"));
    }
    Ok((scale, length))
}

fn tracks(bytes: &[u8]) -> Result<Vec<Track>, Error> {
    let mut tracks: Vec<Track> = Vec::new();
    let mut fields = Fields(bytes);
    while let Some((id, body)) = child(&mut fields)? {
        if id == 0xAE && tracks.len() < MAX_TRACKS {
            let track = track(body)?;
            if track.number == 0 || tracks.iter().any(|t| t.number == track.number) {
                return Err(malformed("a track's number"));
            }
            tracks.push(track);
        }
    }
    Ok(tracks)
}

fn track(bytes: &[u8]) -> Result<Track, Error> {
    let (mut number_, mut type_, mut codec, mut setup) = (0, 0, &b""[..], &b""[..]);
    let (mut frame, mut width, mut height) = (None, 0, 0);
    let (mut rate, mut channels) = (8_000.0, 1);
    let mut fields = Fields(bytes);
    while let Some((id, body)) = child(&mut fields)? {
        match id {
            0xD7 => number_ = number(body)?,
            0x83 => type_ = number(body)?,
            0x86 => codec = body,
            0x63A2 => setup = body,
            0x0023_E383 => frame = Some(number(body)?),
            0x6D80 => return Err(Error::Unsupported("encrypted or packed media".to_owned())),
            0xE0 => {
                let mut fields = Fields(body);
                while let Some((id, body)) = child(&mut fields)? {
                    match id {
                        0xB0 => width = number(body)?,
                        0xBA => height = number(body)?,
                        _ => {}
                    }
                }
            }
            0xE1 => {
                let mut fields = Fields(body);
                while let Some((id, body)) = child(&mut fields)? {
                    match id {
                        0xB5 => rate = float(body)?,
                        0x9F => channels = number(body)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let kind = match type_ {
        1 => {
            let most = u64::from(MAX_VIDEO_SIZE);
            if width > most || height > most {
                return Err(Error::TooLarge("a picture".to_owned()));
            }
            Some(TrackKind::Picture {
                codec: match codec {
                    b"V_AV1" => PictureCodec::Av1,
                    _ => PictureCodec::Other,
                },
                width: width as u32,
                height: height as u32,
                setup: setup.to_vec(),
            })
        }
        2 => {
            if channels > u64::from(MAX_CHANNELS) {
                return Err(Error::TooLarge("a sound's channels".to_owned()));
            }
            Some(TrackKind::Sound {
                codec: match codec {
                    b"A_OPUS" => SoundCodec::Opus,
                    b"A_VORBIS" => SoundCodec::Vorbis,
                    _ => SoundCodec::Other,
                },
                // One past the range, or none, is refused by its decoder.
                rate: rate as u32,
                channels: channels as u16,
                setup: setup.to_vec(),
            })
        }
        _ => None,
    };
    Ok(Track {
        number: number_,
        kind,
        frame: frame
            .filter(|&f| f > 0)
            .and_then(|f| i64::try_from(f / 1_000).ok()),
        waiting: None,
        last: None,
    })
}

/// A block's frame: its track's number, its time after the cluster's,
/// its flags, and its bytes.
fn take_block(
    bytes: &[u8],
    key: Option<bool>,
    cluster: i64,
    lasts: Option<u64>,
    scale: u64,
    tracks: &mut [Track],
    out: &mut Vec<Piece>,
) -> Result<(), Error> {
    let mut fields = Fields(bytes);
    let len = bytes.first().map_or(9, |b| b.leading_zeros() as usize + 1);
    if len > 8 {
        return Err(malformed("a block's track"));
    }
    let number = vint(fields.take(len)?).ok_or_else(|| malformed("a block's track"))?;
    let after = i64::from(fields.u16()? as i16);
    let flags = fields.u8()?;
    if flags & 0x06 != 0 {
        return Err(Error::Unsupported("laced frames".to_owned()));
    }
    let track = tracks
        .iter_mut()
        .find(|t| t.number == number)
        .ok_or_else(|| malformed("a block of no track"))?;
    let Some(kind) = &track.kind else {
        return Ok(());
    };
    let span = |ticks: i64| {
        i64::try_from((i128::from(ticks) * i128::from(scale)).div_euclid(1_000))
            .map_err(|_| Error::TooLarge("a time".to_owned()))
    };
    let time = span(cluster.saturating_add(after))?;
    let sound = matches!(kind, TrackKind::Sound { .. });
    let opus = matches!(
        kind,
        TrackKind::Sound {
            codec: SoundCodec::Opus,
            ..
        }
    );
    // The one before it lasts until it.
    if let Some(mut waiting) = track.waiting.take() {
        let until = time.saturating_sub(waiting.time);
        if until > 0 {
            track.last = Some(until);
        }
        waiting.duration = if until > 0 {
            until
        } else {
            track.last.unwrap_or(GUESS)
        };
        out.push(Piece::Frame(waiting));
    }
    let said = match lasts {
        Some(ticks) => {
            let ticks = i64::try_from(ticks).map_err(|_| Error::TooLarge("a time".to_owned()))?;
            Some(span(ticks)?).filter(|&d| d > 0)
        }
        None => None,
    };
    let duration = said
        .or(if opus { opus_length(fields.0) } else { None })
        .or(track.frame);
    let frame = Coded {
        track: u32::try_from(number).map_err(|_| malformed("a block's track"))?,
        decode: time,
        time,
        duration: duration.unwrap_or(0),
        key: sound || key.unwrap_or(flags & 0x80 != 0),
        data: fields.0.to_vec(),
    };
    if duration.is_some() {
        out.push(Piece::Frame(frame));
    } else {
        track.waiting = Some(frame);
    }
    Ok(())
}

/// How long an Opus packet plays, in microseconds (RFC 6716, 3.1).
fn opus_length(packet: &[u8]) -> Option<i64> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [10_000, 20_000, 40_000, 60_000][usize::from(config & 3)],
        12..=15 => [10_000, 20_000][usize::from(config & 1)],
        _ => [2_500, 5_000, 10_000, 20_000][usize::from(config & 3)],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => i64::from(packet.get(1)? & 0x3F),
    };
    Some(frame * count).filter(|d| (1..=120_000).contains(d))
}
