//! Fragmented MP4: `ftyp` and `moov` as an initialization segment, `moof`
//! and its `mdat` as a media segment (the ISO BMFF byte stream format).

use std::collections::VecDeque;

use super::reader::{Fields, Held};
use super::{Coded, Init, InitTrack, MAX_FRAMES, MAX_HEADER_BYTES, Piece, micros};
use crate::{
    Error, MAX_CHANNELS, MAX_PACKET_BYTES, MAX_TRACKS, MAX_VIDEO_SIZE, PictureCodec, SoundCodec,
    TrackKind,
};

fn malformed(what: &str) -> Error {
    Error::Malformed(what.to_owned())
}

/// A track of the last `moov`.
#[derive(Debug, Clone)]
struct Track {
    id: u32,
    scale: u32,
    /// The media time its first edit starts at.
    edit: i64,
    /// None for a track neither of sound nor of pictures.
    kind: Option<TrackKind>,
    defaults: Defaults,
}

/// What `trex` says of a sample that does not say itself.
#[derive(Debug, Clone, Copy, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

/// A sample a `moof` named, its bytes yet to come.
#[derive(Debug)]
struct Sample {
    /// Its place in the stream.
    at: u64,
    size: u32,
    /// None when its track is not read.
    frame: Option<Coded>,
}

#[derive(Debug, Default)]
pub(super) struct Reader {
    held: Held,
    /// Where the box being passed over ends.
    passing: Option<u64>,
    /// Where the `mdat` being read ends.
    mdat: Option<u64>,
    /// By place, none over another.
    samples: VecDeque<Sample>,
    tracks: Option<Vec<Track>>,
    /// Whether a `moof` was read whose `mdat` has not ended.
    media: bool,
}

impl Reader {
    pub(super) fn reset(&mut self) {
        let tracks = self.tracks.take();
        *self = Reader {
            tracks,
            ..Reader::default()
        };
        self.held.clear();
    }

    pub(super) fn in_media(&self) -> bool {
        self.media
    }

    pub(super) fn append(&mut self, bytes: &[u8], out: &mut Vec<Piece>) -> Result<(), Error> {
        self.held.push(bytes);
        while self.step(out)? {}
        Ok(())
    }

    /// Reads on by a part of a box; whether there may be more to read.
    fn step(&mut self, out: &mut Vec<Piece>) -> Result<bool, Error> {
        if let Some(end) = self.passing {
            if !self.held.pass_to(end) {
                return Ok(false);
            }
            self.passing = None;
        }
        if let Some(end) = self.mdat {
            return self.data(end, out);
        }
        // The next box's header.
        let start = self.held.at();
        let mut fields = Fields(self.held.unread());
        if fields.0.len() < 8 {
            return Ok(false);
        }
        let short = fields.u32()?;
        let kind: [u8; 4] = fields.take(4)?.try_into().unwrap_or_default();
        if !TOP_BOXES.contains(&&kind) {
            return Err(malformed("not an MP4 box"));
        }
        let mut header = 8;
        let size = match short {
            0 if &kind == b"mdat" => u64::MAX,
            0 => return Err(malformed("a box without an end")),
            1 => {
                if fields.0.len() < 8 {
                    return Ok(false);
                }
                header = 16;
                fields.u64()?
            }
            n => u64::from(n),
        };
        if size < header {
            return Err(malformed("a box smaller than its header"));
        }
        let end = start.saturating_add(size);
        match &kind {
            b"moov" | b"moof" => {
                if !self.samples.is_empty() {
                    return Err(malformed("samples outside their mdat"));
                }
                self.media |= &kind == b"moof";
                if size > MAX_HEADER_BYTES as u64 {
                    return Err(Error::TooLarge("an MP4 header".to_owned()));
                }
                let Some(whole) = self.held.take(size as usize) else {
                    return Ok(false);
                };
                let body = &whole[header as usize..];
                if &kind == b"moov" {
                    self.media = false;
                    let (init, tracks) = moov(body)?;
                    self.tracks = Some(tracks);
                    out.push(Piece::Init(init));
                } else {
                    let tracks = self
                        .tracks
                        .as_ref()
                        .ok_or_else(|| malformed("a media segment before its init"))?;
                    self.samples = moof(body, tracks, start, end)?;
                }
            }
            b"mdat" => {
                self.held.pass_to(start + header);
                self.mdat = Some(end);
            }
            _ => self.passing = Some(end),
        }
        Ok(true)
    }

    /// The `mdat` that ends at `end`: each sample as its bytes are there.
    fn data(&mut self, end: u64, out: &mut Vec<Piece>) -> Result<bool, Error> {
        while let Some(sample) = self.samples.front()
            && sample.at < end
        {
            if sample.at < self.held.at() || sample.at + u64::from(sample.size) > end {
                return Err(malformed("a sample outside its mdat"));
            }
            if !self.held.pass_to(sample.at) {
                return Ok(false);
            }
            let size = sample.size as usize;
            let Some(bytes) = self.held.take(size) else {
                return Ok(false);
            };
            if let Some(mut frame) = self.samples.pop_front().and_then(|s| s.frame) {
                frame.data = bytes.to_vec();
                out.push(Piece::Frame(frame));
            }
        }
        if !self.held.pass_to(end) {
            return Ok(false);
        }
        self.mdat = None;
        self.media &= !self.samples.is_empty();
        Ok(true)
    }
}

/// The boxes a stream may have at its top; the unread are passed over.
const TOP_BOXES: [&[u8; 4]; 18] = [
    b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"sidx", b"ssix", b"emsg", b"free", b"skip",
    b"wide", b"prft", b"pdin", b"mfra", b"meta", b"udta", b"uuid", b"pssh",
];

/// The boxes in `body`, each its kind and its own body.
fn boxes(body: &[u8]) -> impl Iterator<Item = Result<([u8; 4], &[u8]), Error>> {
    let mut rest = Fields(body);
    std::iter::from_fn(move || {
        // A few zero bytes may end a list (QuickTime's terminator).
        if rest.0.len() < 8 {
            return None;
        }
        let mut next = || {
            let short = rest.u32()?;
            let kind = rest.take(4)?.try_into().unwrap_or_default();
            let size = match short {
                0 => rest.0.len() as u64,
                1 => rest
                    .u64()?
                    .checked_sub(16)
                    .ok_or_else(|| malformed("a box smaller than its header"))?,
                n => u64::from(n)
                    .checked_sub(8)
                    .ok_or_else(|| malformed("a box smaller than its header"))?,
            };
            let size = usize::try_from(size).unwrap_or(usize::MAX);
            Ok((kind, rest.take(size)?))
        };
        let given = next();
        if given.is_err() {
            rest = Fields(&[]);
        }
        Some(given)
    })
}

/// A full box's version and flags.
fn full(fields: &mut Fields<'_>) -> Result<(u8, u32), Error> {
    let word = fields.u32()?;
    Ok(((word >> 24) as u8, word & 0x00FF_FFFF))
}

fn moov(body: &[u8]) -> Result<(Init, Vec<Track>), Error> {
    let (mut scale, mut length, mut whole) = (0, 0, None);
    let mut tracks: Vec<Track> = Vec::new();
    let mut defaults: Vec<(u32, Defaults)> = Vec::new();
    let mut fragmented = false;
    for part in boxes(body) {
        let (kind, body) = part?;
        match &kind {
            b"mvhd" => (scale, length) = clock(body)?,
            b"trak" if tracks.len() < MAX_TRACKS => {
                if let Some(track) = trak(body)? {
                    if tracks.iter().any(|t| t.id == track.id) {
                        return Err(malformed("two tracks of one id"));
                    }
                    tracks.push(track);
                }
            }
            b"mvex" => {
                fragmented = true;
                for part in boxes(body) {
                    let (kind, body) = part?;
                    let mut fields = Fields(body);
                    match &kind {
                        b"mehd" => {
                            let (version, _) = full(&mut fields)?;
                            whole = Some(fields.number(if version == 1 { 8 } else { 4 })?);
                        }
                        b"trex" if defaults.len() < MAX_TRACKS => {
                            full(&mut fields)?;
                            let id = fields.u32()?;
                            // Its sample description: one is read a track.
                            fields.u32()?;
                            defaults.push((
                                id,
                                Defaults {
                                    duration: fields.u32()?,
                                    size: fields.u32()?,
                                    flags: fields.u32()?,
                                },
                            ));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !fragmented {
        return Err(Error::Unsupported("an MP4 without fragments".to_owned()));
    }
    for track in &mut tracks {
        if let Some((_, found)) = defaults.iter().find(|(id, _)| *id == track.id) {
            track.defaults = *found;
        }
    }
    // Neither nothing nor all ones is a length.
    let length = whole.unwrap_or(length);
    let duration = if length == 0 || length == u64::from(u32::MAX) || length == u64::MAX {
        None
    } else {
        let length = i64::try_from(length).map_err(|_| Error::TooLarge("a time".to_owned()))?;
        Some(micros(length, scale)?)
    };
    let init = Init {
        duration,
        tracks: tracks
            .iter()
            .filter_map(|t| {
                Some(InitTrack {
                    id: t.id,
                    kind: t.kind.clone()?,
                })
            })
            .collect(),
    };
    if init.tracks.is_empty() {
        return Err(Error::Unsupported("no sound or picture track".to_owned()));
    }
    Ok((init, tracks))
}

/// `mvhd`'s or `mdhd`'s timescale and length.
fn clock(body: &[u8]) -> Result<(u32, u64), Error> {
    let mut fields = Fields(body);
    let wide = full(&mut fields)?.0 == 1;
    // Made and changed.
    fields.take(if wide { 16 } else { 8 })?;
    let scale = fields.u32()?;
    let length = fields.number(if wide { 8 } else { 4 })?;
    Ok((scale, length))
}

/// A `trak`; none when it has no `mdia` to read.
fn trak(body: &[u8]) -> Result<Option<Track>, Error> {
    let (mut id, mut scale, mut edit) = (0, 0, 0);
    let mut kind = None;
    let mut read = false;
    for part in boxes(body) {
        let (name, body) = part?;
        match &name {
            b"tkhd" => {
                let mut fields = Fields(body);
                let wide = full(&mut fields)?.0 == 1;
                fields.take(if wide { 16 } else { 8 })?;
                id = fields.u32()?;
            }
            b"edts" => {
                for part in boxes(body) {
                    if let (name, body) = part?
                        && &name == b"elst"
                    {
                        edit = first_edit(body)?;
                    }
                }
            }
            b"mdia" => {
                read = true;
                for part in boxes(body) {
                    let (name, body) = part?;
                    match &name {
                        b"mdhd" => scale = clock(body)?.0,
                        b"minf" => {
                            if let Some(stbl) = inner(body, b"stbl")?
                                && let Some(stsd) = inner(stbl, b"stsd")?
                            {
                                kind = description(stsd)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !read {
        return Ok(None);
    }
    if id == 0 || scale == 0 {
        return Err(malformed("a track without an id or a timescale"));
    }
    Ok(Some(Track {
        id,
        scale,
        edit,
        kind,
        defaults: Defaults::default(),
    }))
}

/// The first box named `name` in `body`.
fn inner<'a>(body: &'a [u8], name: &[u8; 4]) -> Result<Option<&'a [u8]>, Error> {
    for part in boxes(body) {
        let (kind, body) = part?;
        if &kind == name {
            return Ok(Some(body));
        }
    }
    Ok(None)
}

/// The media time of the first edit that shows any.
fn first_edit(body: &[u8]) -> Result<i64, Error> {
    let mut fields = Fields(body);
    let wide = full(&mut fields)?.0 == 1;
    let count = fields.u32()?;
    for _ in 0..count {
        fields.take(if wide { 8 } else { 4 })?;
        let start = if wide {
            fields.u64()? as i64
        } else {
            i64::from(fields.u32()? as i32)
        };
        fields.u32()?;
        if start >= 0 {
            return Ok(start);
        }
    }
    Ok(0)
}

/// What `stsd`'s first entry says the track is; none for a kind that is
/// neither sound nor pictures.
fn description(body: &[u8]) -> Result<Option<TrackKind>, Error> {
    let mut fields = Fields(body);
    full(&mut fields)?;
    fields.u32()?;
    let Some(entry) = boxes(fields.0).next() else {
        return Err(malformed("a track without a description"));
    };
    let (name, body) = entry?;
    match &name {
        b"encv" | b"enca" => Err(Error::Unsupported("encrypted media".to_owned())),
        b"avc1" | b"avc3" => picture(body, PictureCodec::H264, b"avcC"),
        b"av01" => picture(body, PictureCodec::Av1, b"av1C"),
        b"vp08" | b"vp09" | b"hev1" | b"hvc1" | b"dvh1" | b"dvhe" | b"mp4v" => {
            picture(body, PictureCodec::Other, b"    ")
        }
        b"mp4a" => sound(body, SoundCodec::Other, b"esds"),
        b"Opus" => sound(body, SoundCodec::Opus, b"dOps"),
        b"fLaC" => sound(body, SoundCodec::Flac, b"dfLa"),
        b"ac-3" | b"ec-3" | b"ac-4" => sound(body, SoundCodec::Other, b"    "),
        _ => Ok(None),
    }
}

/// A visual sample entry, its codec's setup the box `config`.
fn picture(body: &[u8], codec: PictureCodec, config: &[u8; 4]) -> Result<Option<TrackKind>, Error> {
    let mut fields = Fields(body);
    fields.take(24)?;
    let (width, height) = (u32::from(fields.u16()?), u32::from(fields.u16()?));
    fields.take(50)?;
    if width > MAX_VIDEO_SIZE || height > MAX_VIDEO_SIZE {
        return Err(Error::TooLarge("a picture".to_owned()));
    }
    let setup = inner(fields.0, config)?;
    if setup.is_none() && codec != PictureCodec::Other {
        return Err(malformed("a picture track without its codec's setup"));
    }
    Ok(Some(TrackKind::Picture {
        codec,
        width,
        height,
        setup: setup.unwrap_or_default().to_vec(),
    }))
}

/// An audio sample entry, its codec's setup the box `config`; `mp4a` is
/// what its `esds` says.
fn sound(body: &[u8], codec: SoundCodec, config: &[u8; 4]) -> Result<Option<TrackKind>, Error> {
    let mut fields = Fields(body);
    fields.take(8)?;
    let version = fields.u16()?;
    fields.take(6)?;
    let channels = fields.u16()?;
    fields.take(6)?;
    // 16.16; its fraction is not a rate's.
    let rate = fields.u32()? >> 16;
    // QuickTime's longer entries.
    match version {
        1 => drop(fields.take(16)?),
        2 => drop(fields.take(36)?),
        _ => {}
    }
    if channels > MAX_CHANNELS {
        return Err(Error::TooLarge("a sound's channels".to_owned()));
    }
    let mut codec = codec;
    let mut setup = inner(fields.0, config)?.unwrap_or_default().to_vec();
    if config == b"esds" {
        let (object, specific) = decoder_config(&setup)?;
        codec = match object {
            0x40 | 0x66..=0x68 => SoundCodec::Aac,
            0x69 | 0x6B => SoundCodec::Mp3,
            _ => SoundCodec::Other,
        };
        setup = specific;
        if codec == SoundCodec::Aac && setup.len() < 2 {
            return Err(malformed("AAC without its setup"));
        }
    } else if setup.is_empty() && codec != SoundCodec::Other {
        return Err(malformed("a sound track without its codec's setup"));
    }
    Ok(Some(TrackKind::Sound {
        codec,
        rate,
        channels,
        setup,
    }))
}

/// `esds`'s object type and the decoder's own setup (MPEG-4 Systems'
/// descriptors: ES, in it DecoderConfig, in it DecoderSpecificInfo).
fn decoder_config(body: &[u8]) -> Result<(u8, Vec<u8>), Error> {
    let mut fields = Fields(body);
    full(&mut fields)?;
    let mut es = descriptor(&mut fields, 3)?;
    es.u16()?;
    let flags = es.u8()?;
    if flags & 0x80 != 0 {
        es.u16()?;
    }
    if flags & 0x40 != 0 {
        let len = es.u8()?;
        es.take(usize::from(len))?;
    }
    if flags & 0x20 != 0 {
        es.u16()?;
    }
    let mut config = descriptor(&mut es, 4)?;
    let object = config.u8()?;
    config.take(12)?;
    let specific = if config.is_empty() {
        Vec::new()
    } else {
        descriptor(&mut config, 5)?.0.to_vec()
    };
    Ok((object, specific))
}

/// The next descriptor, which must be of `tag`.
fn descriptor<'a>(fields: &mut Fields<'a>, tag: u8) -> Result<Fields<'a>, Error> {
    if fields.u8()? != tag {
        return Err(malformed("not the descriptor expected"));
    }
    let mut len = 0usize;
    for _ in 0..4 {
        let byte = fields.u8()?;
        len = (len << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            break;
        }
    }
    Ok(Fields(fields.take(len)?))
}

/// The samples a `moof` at `start`, which ends at `end`, names, by place.
fn moof(body: &[u8], tracks: &[Track], start: u64, end: u64) -> Result<VecDeque<Sample>, Error> {
    let mut samples = Vec::new();
    for part in boxes(body) {
        let (kind, body) = part?;
        if &kind == b"traf" {
            traf(body, tracks, start, &mut samples)?;
        }
    }
    samples.sort_by_key(|s| s.at);
    let mut free = end;
    for sample in &samples {
        if sample.at < free {
            return Err(malformed("samples over one another"));
        }
        free = sample.at + u64::from(sample.size);
    }
    Ok(samples.into())
}

fn traf(body: &[u8], tracks: &[Track], start: u64, samples: &mut Vec<Sample>) -> Result<(), Error> {
    let header = inner(body, b"tfhd")?.ok_or_else(|| malformed("a fragment without tfhd"))?;
    let mut fields = Fields(header);
    let (_, flags) = full(&mut fields)?;
    let id = fields.u32()?;
    // The byte stream format has places from the `moof` alone.
    if flags & 0x1 != 0 {
        return Err(Error::Unsupported(
            "a fragment placed by the file".to_owned(),
        ));
    }
    let track = tracks
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| malformed("a fragment of no track"))?;
    if flags & 0x2 != 0 {
        fields.u32()?;
    }
    let mut defaults = track.defaults;
    if flags & 0x8 != 0 {
        defaults.duration = fields.u32()?;
    }
    if flags & 0x10 != 0 {
        defaults.size = fields.u32()?;
    }
    if flags & 0x20 != 0 {
        defaults.flags = fields.u32()?;
    }
    let mut decode = {
        let body = inner(body, b"tfdt")?.ok_or_else(|| malformed("a fragment without a time"))?;
        let mut fields = Fields(body);
        let wide = full(&mut fields)?.0 == 1;
        let time = fields.number(if wide { 8 } else { 4 })?;
        i64::try_from(time).map_err(|_| Error::TooLarge("a time".to_owned()))?
    };
    let mut at = start;
    for part in boxes(body) {
        let (kind, body) = part?;
        if &kind == b"trun" {
            trun(body, track, defaults, start, &mut at, &mut decode, samples)?;
        }
    }
    Ok(())
}

fn trun(
    body: &[u8],
    track: &Track,
    defaults: Defaults,
    start: u64,
    at: &mut u64,
    decode: &mut i64,
    samples: &mut Vec<Sample>,
) -> Result<(), Error> {
    let mut fields = Fields(body);
    let (_, flags) = full(&mut fields)?;
    let count = fields.u32()? as usize;
    // Those of no bytes are counted by their own run alone.
    if count > MAX_FRAMES.saturating_sub(samples.len()) {
        return Err(Error::TooLarge("a fragment's frames".to_owned()));
    }
    if flags & 0x1 != 0 {
        let offset = i64::from(fields.u32()? as i32);
        *at = start
            .checked_add_signed(offset)
            .ok_or_else(|| malformed("a sample before the stream"))?;
    }
    let first = if flags & 0x4 != 0 {
        Some(fields.u32()?)
    } else {
        None
    };
    let late = || Error::TooLarge("a time".to_owned());
    for n in 0..count {
        let mut each = |bit: u32, or: u32| {
            if flags & bit != 0 {
                fields.u32()
            } else {
                Ok(or)
            }
        };
        let duration = each(0x100, defaults.duration)?;
        let size = each(0x200, defaults.size)?;
        let own = each(0x400, defaults.flags)?;
        // Signed, whatever the box's version: writers of both mean it so.
        let shift = each(0x800, 0)? as i32;
        let own = first.filter(|_| n == 0).unwrap_or(own);
        if size as usize > MAX_PACKET_BYTES {
            return Err(Error::TooLarge("a frame".to_owned()));
        }
        let next = decode.checked_add(i64::from(duration)).ok_or_else(late)?;
        let frame = match &track.kind {
            None => None,
            Some(kind) => {
                let shown = decode
                    .checked_add(i64::from(shift))
                    .and_then(|t| t.checked_sub(track.edit))
                    .ok_or_else(late)?;
                let dts = decode.checked_sub(track.edit).ok_or_else(late)?;
                let from = micros(dts, track.scale)?;
                let until = micros(next.checked_sub(track.edit).ok_or_else(late)?, track.scale)?;
                Some(Coded {
                    track: track.id,
                    decode: from,
                    time: micros(shown, track.scale)?,
                    duration: until - from,
                    // `sample_is_non_sync_sample`; sound starts anywhere.
                    key: own & 0x0001_0000 == 0 || matches!(kind, TrackKind::Sound { .. }),
                    data: Vec::new(),
                })
            }
        };
        // One of no bytes is no frame, and may lie past the `mdat`.
        if size > 0 {
            samples.push(Sample {
                at: *at,
                size,
                frame,
            });
        }
        *at = at
            .checked_add(u64::from(size))
            .ok_or_else(|| malformed("a sample past the stream"))?;
        *decode = next;
    }
    Ok(())
}
