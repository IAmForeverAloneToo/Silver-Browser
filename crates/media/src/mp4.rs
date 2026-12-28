//! Whole MP4 files' packets: each sample's place, its times and whether
//! decoding can start at it, from the file's own tables or its fragments.
//! symphonia names the tracks; its reader of this container gives the time
//! a sample is decoded at for the time it is shown at, which are not one
//! where pictures are coded out of order, and knows neither edits nor
//! keyframes.
//!
//! The tables are walked, never written out sample by sample: twenty bytes
//! may say there are four thousand million samples. A seek takes time by
//! the tables' length.

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};

use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, SeekBuffered};

use crate::demux::Track;
use crate::segments::mp4::{
    self as fragments, Defaults, boxes, clock, description, full, inner, trak,
};
use crate::segments::reader::Fields;
use crate::segments::{Coded, micros};
use crate::{Error, MAX_PACKET_BYTES, MAX_TRACKS, TrackKind};

/// The most bytes of a file's `moov`: a film's of three hours has ten
/// million.
const MAX_MOOV_BYTES: u64 = 64 << 20;
/// The most bytes of a fragment's header.
const MAX_MOOF_BYTES: u64 = 16 << 20;
/// The most bytes of a file's index of its fragments.
const MAX_INDEX_BYTES: u64 = 16 << 20;
/// The most fragments an index's places are kept of.
const MAX_INDEXED: usize = 1 << 18;
/// The most fragments read whose places are kept, times the tracks.
const MAX_FRAGMENTS_KEPT: usize = 1 << 18;
/// How deep an index of indexes is followed.
const MAX_INDEX_DEPTH: usize = 4;
/// The most samples fragments may name before their bytes come: three
/// quarters of an hour of AAC.
const MAX_SAMPLES_OWED: u64 = 1 << 17;
/// The most bytes made room for before they are there.
const MAX_READ: usize = 1 << 16;

/// The tracks a `moov` describes that need nothing of symphonia's.
fn own_tracks(moov: &[u8]) -> Result<Vec<Track>, Error> {
    let mut tracks: Vec<Track> = Vec::new();
    for part in boxes(moov) {
        let (kind, body) = part?;
        if &kind == b"trak"
            && tracks.len() < MAX_TRACKS
            && let Some(found) = trak(body)?
            && let Some(stsd) = inner(found.stbl, b"stsd")?
            && let Some(kind) = description(stsd)?
        {
            tracks.extend(Track::of_mp4(found.id, kind));
        }
    }
    Ok(tracks)
}

fn malformed(what: &str) -> Error {
    Error::Malformed(what.to_owned())
}

/// A table of entries of `width` bytes, each of words of four bytes or, a
/// wide one's, one of eight.
#[derive(Debug, Default)]
struct Entries {
    bytes: Vec<u8>,
    width: usize,
}

impl Entries {
    /// A full box's: its count, then its entries, which must be there.
    fn read(body: &[u8], width: usize) -> Result<Entries, Error> {
        let mut fields = Fields(body);
        full(&mut fields)?;
        let count = fields.u32()? as usize;
        Ok(Entries {
            bytes: fields.take(count.saturating_mul(width))?.to_vec(),
            width,
        })
    }

    fn len(&self) -> usize {
        self.bytes.len().checked_div(self.width).unwrap_or(0)
    }

    /// The number of `len` bytes at `from` in entry `n`; none past the end,
    /// nor in a table that is not there.
    fn number(&self, n: usize, from: usize, len: usize) -> Option<u64> {
        let at = n.checked_mul(self.width)?.checked_add(from)?;
        let bytes = self.bytes.get(at..at.checked_add(len)?)?;
        (len > 0).then(|| bytes.iter().fold(0, |n, &b| (n << 8) | u64::from(b)))
    }

    fn word(&self, n: usize, word: usize) -> Option<u32> {
        self.number(n, word * 4, 4).map(|w| w as u32)
    }
}

/// The samples' sizes.
#[derive(Debug)]
enum Sizes {
    All { size: u32, count: u32 },
    Each(Entries),
}

impl Default for Sizes {
    fn default() -> Sizes {
        Sizes::All { size: 0, count: 0 }
    }
}

impl Sizes {
    fn count(&self) -> u32 {
        match self {
            Sizes::All { count, .. } => *count,
            Sizes::Each(each) => each.len() as u32,
        }
    }

    fn of(&self, sample: u32) -> u32 {
        match self {
            Sizes::All { size, .. } => *size,
            Sizes::Each(each) => each
                .number(sample as usize, 0, each.width)
                .map_or(0, |n| n as u32),
        }
    }

    fn sum(&self, from: u32, count: u32) -> u64 {
        match self {
            Sizes::All { size, .. } => u64::from(*size) * u64::from(count),
            Sizes::Each(_) => (from..from.saturating_add(count))
                .map(|n| u64::from(self.of(n)))
                .sum(),
        }
    }
}

/// A track's `stbl`.
#[derive(Debug, Default)]
struct Tables {
    /// `stts`: how many samples last how long.
    lengths: Entries,
    /// `ctts`: how many are shown how long after they are decoded.
    shifts: Entries,
    /// The least of those, nought at the most.
    least_shift: i32,
    /// `stss`: the samples decoding can start at; none where it can at all.
    keys: Option<Entries>,
    sizes: Sizes,
    /// `stsc`: from which chunk on a chunk has how many samples.
    runs: Entries,
    /// `stco` or `co64`: where each chunk starts.
    chunks: Entries,
}

impl Tables {
    fn read(stbl: &[u8]) -> Result<Tables, Error> {
        let mut tables = Tables::default();
        for part in boxes(stbl) {
            let (kind, body) = part?;
            match &kind {
                b"stts" => tables.lengths = Entries::read(body, 8)?,
                b"ctts" => {
                    tables.shifts = Entries::read(body, 8)?;
                    let shifts = &tables.shifts;
                    // Signed, whatever the box's version.
                    let least = (0..shifts.len()).filter_map(|n| shifts.word(n, 1));
                    tables.least_shift = least.map(|s| s as i32).min().unwrap_or(0).min(0);
                }
                b"stss" => tables.keys = Some(Entries::read(body, 4)?),
                b"stsz" => {
                    let mut fields = Fields(body);
                    full(&mut fields)?;
                    let size = fields.u32()?;
                    let count = fields.u32()?;
                    tables.sizes = if size == 0 {
                        Sizes::Each(Entries {
                            bytes: fields.take((count as usize).saturating_mul(4))?.to_vec(),
                            width: 4,
                        })
                    } else {
                        Sizes::All { size, count }
                    };
                }
                b"stz2" => {
                    let bits = Fields(body.get(4..).unwrap_or_default()).u32()? & 0xFF;
                    let width = match bits {
                        8 => 1,
                        16 => 2,
                        _ => return Err(Error::Unsupported("sizes of four bits".to_owned())),
                    };
                    // As the others: a word, then the count.
                    tables.sizes = Sizes::Each(Entries::read(&body[4..], width)?);
                }
                b"stsc" => tables.runs = Entries::read(body, 12)?,
                b"stco" => tables.chunks = Entries::read(body, 4)?,
                b"co64" => tables.chunks = Entries::read(body, 8)?,
                _ => {}
            }
        }
        Ok(tables)
    }

    fn start(&self) -> At {
        let mut at = At::default();
        self.enter(&mut at);
        at
    }

    /// How long all samples are.
    fn length(&self) -> i64 {
        let mut left = self.sizes.count();
        (0..self.lengths.len()).fold(0i64, |length, n| {
            let entry = |word| self.lengths.word(n, word).unwrap_or(0);
            let count = entry(0).min(left);
            left -= count;
            length.saturating_add(i64::from(entry(1)).saturating_mul(i64::from(count)))
        })
    }

    /// The media time the last sample ends at, shown as much later than it
    /// is decoded as the first.
    fn end(&self) -> i64 {
        let first = self.alike(&mut self.start());
        let shift = first.map_or(0, |a| i64::from(a.shift));
        shift.saturating_add(self.length())
    }

    /// Puts `at` at the start of its chunk.
    fn enter(&self, at: &mut At) {
        let first = |run: usize| self.runs.word(run, 0).unwrap_or(u32::MAX);
        while first(at.run + 1) <= at.chunk.saturating_add(1) {
            at.run += 1;
        }
        at.in_chunk = 0;
        at.place = self
            .chunks
            .number(at.chunk as usize, 0, self.chunks.width)
            .unwrap_or(u64::MAX);
    }

    /// The samples from `at` on that are alike; none at the end. Entries
    /// of no samples are passed over.
    fn alike(&self, at: &mut At) -> Option<Alike> {
        fragments::step();
        let left = self.sizes.count().checked_sub(at.sample)?;
        if left == 0 {
            return None;
        }
        // The count left of the entry `at` is in.
        let of_entry = |table: &Entries, (entry, used): &mut (usize, u32)| loop {
            let count = table.word(*entry, 0)?;
            match count.checked_sub(*used) {
                Some(left) if left > 0 => return Some(left),
                _ => (*entry, *used) = (*entry + 1, 0),
            }
        };
        let of_length = of_entry(&self.lengths, &mut at.length)?;
        let of_shift = of_entry(&self.shifts, &mut at.shift);
        if at.place == u64::MAX {
            return None;
        }
        let of_chunk = self.runs.word(at.run, 1)?.checked_sub(at.in_chunk)?;
        let mut count = left.min(of_length).min(of_chunk);
        count = count.min(of_shift.unwrap_or(u32::MAX));
        let key = match &self.keys {
            None => true,
            Some(keys) => {
                let number = at.sample + 1;
                while keys.word(at.key, 0).is_some_and(|key| key < number) {
                    at.key += 1;
                }
                let next = keys.word(at.key, 0);
                count = count.min(match next {
                    Some(next) if next == number => 1,
                    Some(next) => next - number,
                    None => u32::MAX,
                });
                next == Some(number)
            }
        };
        (count > 0).then(|| Alike {
            count,
            duration: self.lengths.word(at.length.0, 1).unwrap_or(0),
            shift: of_shift
                .and_then(|_| self.shifts.word(at.shift.0, 1))
                .map_or(0, |s| s as i32),
            key,
        })
    }

    /// Moves `at` on by `count` of the samples `alike`.
    fn pass(&self, at: &mut At, alike: &Alike, count: u32) {
        at.place = at
            .place
            .saturating_add(self.sizes.sum(at.sample, count))
            .min(u64::MAX - 1);
        at.decode = at
            .decode
            .saturating_add(i64::from(alike.duration).saturating_mul(i64::from(count)));
        at.sample += count;
        at.length.1 += count;
        at.shift.1 = at.shift.1.saturating_add(count);
        at.in_chunk += count;
        if self.runs.word(at.run, 1) == Some(at.in_chunk) {
            at.chunk = at.chunk.saturating_add(1);
            self.enter(at);
        }
    }

    /// The last sample decoding can start at that is shown at `time` ticks
    /// of the media or before; the first sample if none is.
    fn find(&self, time: i64) -> At {
        let mut at = self.start();
        let mut found = (at, None);
        while let Some(alike) = self.alike(&mut at) {
            if at.decode.saturating_add(i64::from(self.least_shift)) > time {
                break;
            }
            let ahead = time.saturating_sub(at.decode.saturating_add(i64::from(alike.shift)));
            if alike.key && ahead >= 0 {
                let on = ahead
                    .checked_div(i64::from(alike.duration))
                    .unwrap_or(i64::MAX);
                let on = on.min(i64::from(alike.count) - 1) as u32;
                found = (at, Some((alike, on)));
            }
            self.pass(&mut at, &alike, alike.count);
        }
        let (mut at, on) = found;
        if let Some((alike, on)) = on {
            self.pass(&mut at, &alike, on);
        }
        at
    }
}

/// A place in a track's tables.
#[derive(Debug, Clone, Copy, Default)]
struct At {
    sample: u32,
    decode: i64,
    /// Where the sample is in the file; `u64::MAX` past the last chunk.
    place: u64,
    /// Entries, and how many of their samples are passed.
    length: (usize, u32),
    shift: (usize, u32),
    key: usize,
    run: usize,
    chunk: u32,
    in_chunk: u32,
}

/// What samples in a row have in common.
#[derive(Debug, Clone, Copy)]
struct Alike {
    count: u32,
    duration: u32,
    shift: i32,
    key: bool,
}

/// A sample, its data yet to be read, and where that is and its length.
type Sample = (Coded, u64, u32);

/// A track read.
#[derive(Debug)]
struct Lane {
    /// As fragments name it: its id, its timescale, its edit.
    track: fragments::Track,
    tables: Tables,
    /// The media time its edit ends at, where it says.
    until: Option<i64>,
    at: At,
}

impl Lane {
    /// Goes to the sample decoding must start at to show the media's
    /// `time`, or its edit's last.
    fn go(&mut self, time: i64) {
        let last = self.until.map_or(i64::MAX, |until| until - 1);
        self.at = self.tables.find(time.min(last));
    }

    /// Goes on beside another track shown from `time` microseconds: from
    /// there, or past the last sample.
    fn beside(&mut self, time: i64) {
        let time = self.ticks(time);
        if time < self.tables.end() {
            self.go(time);
        } else {
            self.at = At {
                sample: self.tables.sizes.count(),
                ..At::default()
            };
        }
    }

    /// How long the presentation is by this track, in its timescale.
    fn length(&self) -> i64 {
        let end = self.tables.end();
        end.min(self.until.unwrap_or(end))
            .saturating_sub(self.track.edit)
    }

    /// The next sample of the tables, its data yet to be read, and where
    /// that is.
    fn next(&mut self) -> Result<Option<Sample>, Error> {
        let Some(alike) = self.tables.alike(&mut self.at) else {
            return Ok(None);
        };
        let track = &self.track;
        let ticks = |time: i64| micros(time.saturating_sub(track.edit), track.scale);
        let decode = self.at.decode;
        let shown = decode.saturating_add(i64::from(alike.shift));
        // Up to then, one shown later may be needed to decode one shown.
        if alike.key && self.until.is_some_and(|until| shown >= until) {
            return Ok(None);
        }
        let from = ticks(decode)?;
        let coded = Coded {
            track: track.id,
            decode: from,
            time: ticks(shown)?,
            duration: ticks(decode.saturating_add(i64::from(alike.duration)))? - from,
            key: alike.key,
            data: Vec::new(),
        };
        Ok(Some((
            coded,
            self.at.place,
            self.tables.sizes.of(self.at.sample),
        )))
    }

    fn pass(&mut self) {
        if let Some(alike) = self.tables.alike(&mut self.at) {
            self.tables.pass(&mut self.at, &alike, 1);
        }
    }

    /// The last of the media's ticks that is `time` microseconds of the
    /// presentation or less, rounded down as [`micros`] does.
    fn ticks(&self, time: i64) -> i64 {
        let ticks = (i128::from(time) + 1) * i128::from(self.track.scale) - 1;
        let ticks = ticks.div_euclid(1_000_000);
        i64::try_from(ticks)
            .unwrap_or(i64::MAX)
            .saturating_add(self.track.edit)
    }
}

/// A fragment read: where it starts, when each track's samples do in it,
/// and when the first picture decoding can start at is shown.
#[derive(Debug, Clone)]
struct Kept {
    place: u64,
    nexts: Vec<Option<i64>>,
    key: Option<i64>,
}

/// A whole file's reader.
pub(crate) struct Reader {
    stream: MediaSourceStream<'static>,
    lanes: Vec<Lane>,
    /// Whether samples may follow in fragments.
    fragmented: bool,
    /// Where the next box of the file is, past those read.
    next_box: u64,
    /// The samples of the fragment being read.
    samples: VecDeque<Sample>,
    /// The samples the fragments read in a row named, less the bytes passed
    /// from each fragment to the next, and where the last one is.
    owed: (u64, u64),
    kept: Vec<Kept>,
    /// What the file's own index says: when a fragment is shown, in
    /// microseconds, and where it, or a further index, is.
    index: Vec<(i64, u64)>,
    /// Whether the index at the file's end was looked for.
    end_read: bool,
    /// The track a fragment's keyframes are looked for in.
    lead: u32,
    /// Where what the index says of ends.
    index_end: i64,
    /// The file's length in microseconds: its tracks' samples' and edits',
    /// or what a file in fragments says.
    pub(crate) duration: Option<i64>,
}

impl Reader {
    /// Reads the file's `moov` for `tracks`, as symphonia found them.
    pub(crate) fn open(
        stream: MediaSourceStream<'static>,
        tracks: &[Track],
    ) -> Result<Reader, Error> {
        Ok(Self::read(stream, Some(tracks))?.0)
    }

    /// Without symphonia: its tracks as this crate alone reads them.
    pub(crate) fn open_alone(
        stream: MediaSourceStream<'static>,
    ) -> Result<(Reader, Vec<Track>), Error> {
        let (reader, tracks) = Self::read(stream, None)?;
        if tracks.is_empty() {
            return Err(Error::Unsupported("no sound or picture track".to_owned()));
        }
        Ok((reader, tracks))
    }

    fn read(
        mut stream: MediaSourceStream<'static>,
        given: Option<&[Track]>,
    ) -> Result<(Reader, Vec<Track>), Error> {
        let mut at = 0;
        let (moov, after) = loop {
            let (kind, body, end) =
                header(&mut stream, at)?.ok_or_else(|| malformed("an MP4 without a moov"))?;
            if &kind == b"moov" {
                if end - body > MAX_MOOV_BYTES {
                    return Err(Error::TooLarge("an MP4 header".to_owned()));
                }
                break (read(&mut stream, body, (end - body) as usize)?, end);
            }
            at = end;
        };
        let (scale, length) = match inner(&moov, b"mvhd")? {
            Some(body) => clock(body)?,
            None => return Err(malformed("an MP4 without a clock")),
        };
        let own = match given {
            Some(_) => Vec::new(),
            None => own_tracks(&moov)?,
        };
        let tracks = given.unwrap_or(&own);
        let mut lanes: Vec<Lane> = Vec::new();
        let mut defaults = Vec::new();
        let mut fragmented = false;
        let mut whole = None;
        // What a file in fragments says each track's length is.
        let mut said = 0;
        for part in boxes(&moov) {
            let (kind, body) = part?;
            if &kind == b"trak"
                && let Some(found) = trak(body)?
                && let Some(track) = tracks.iter().find(|t| t.id == found.id)
                && lanes.iter().all(|l| l.track.id != found.id)
            {
                let tables = Tables::read(found.stbl)?;
                let edit = &found.edit;
                let ticks = |length: u64| {
                    let ticks = i128::from(length) * i128::from(found.scale);
                    i64::try_from(ticks / i128::from(scale.max(1))).unwrap_or(i64::MAX)
                };
                // A copy goes with each fragment read: without its setup.
                let mut kind = track.kind.clone();
                match &mut kind {
                    TrackKind::Sound { setup, .. } | TrackKind::Picture { setup, .. } => {
                        *setup = Vec::new();
                    }
                }
                // Shown so much later.
                let empty = ticks(edit.empty);
                if let Some(length) = known(found.length) {
                    said = said.max(micros(length.saturating_add(empty), found.scale)?);
                }
                lanes.push(Lane {
                    until: edit.shown.map(|l| edit.start.saturating_add(ticks(l))),
                    at: tables.start(),
                    tables,
                    track: fragments::Track {
                        id: found.id,
                        scale: found.scale,
                        edit: edit.start.saturating_sub(empty),
                        kind: Some(kind),
                        defaults: Defaults::default(),
                        next: Some(0),
                    },
                });
            } else if &kind == b"mvex" {
                fragmented = true;
                (whole, defaults) = fragments::mvex(body)?;
            }
        }
        for lane in &mut lanes {
            if let Some((_, found)) = defaults.iter().find(|(id, _)| *id == lane.track.id) {
                lane.track.defaults = *found;
            }
            // An edit's length does not end what fragments go on with.
            lane.until = lane.until.filter(|_| !fragmented);
        }
        let lead = tracks.iter().find(|t| t.is_picture());
        let lead = lead.or(tracks.first()).map_or(0, |t| t.id);
        let movie = |length: u64| micros(known(length)?, scale).ok();
        let duration = if fragmented {
            // Chrome's recordings count a track's in the movie's own ticks.
            let said = movie(length).unwrap_or(0).max(said);
            whole.and_then(movie).or((said > 0).then_some(said))
        } else {
            let lengths = lanes.iter().map(|l| micros(l.length(), l.track.scale));
            lengths.flatten().max().filter(|length| *length > 0)
        };
        let mut reader = Reader {
            stream,
            lanes,
            fragmented,
            next_box: 0,
            samples: VecDeque::new(),
            owed: (0, 0),
            kept: Vec::new(),
            index: Vec::new(),
            end_read: false,
            index_end: 0,
            lead,
            duration: duration.or(movie(length)),
        };
        if fragmented {
            reader.indexes(after);
            let end = reader.index_end;
            reader.duration = reader.duration.or((end > 0).then_some(end));
        }
        reader.rewind();
        Ok((reader, own))
    }

    pub(crate) fn has(&self, track: u32) -> bool {
        self.lanes.iter().any(|l| l.track.id == track)
    }

    /// Back to the file's start, a picture track to the keyframe its edit
    /// starts after.
    fn rewind(&mut self) {
        for lane in &mut self.lanes {
            let picture = matches!(lane.track.kind, Some(TrackKind::Picture { .. }));
            if picture {
                lane.go(lane.track.edit);
            } else {
                lane.at = lane.tables.start();
            }
        }
        self.read_from(0, None);
    }

    /// Reads fragments from the box at `place` on, the tracks' samples from
    /// the times `nexts`.
    fn read_from(&mut self, place: u64, nexts: Option<&[Option<i64>]>) {
        self.samples.clear();
        self.owed = (0, place);
        self.next_box = place;
        for (n, lane) in self.lanes.iter_mut().enumerate() {
            lane.track.next = nexts
                .and_then(|nexts| nexts.get(n).copied())
                .unwrap_or_else(|| Some(lane.tables.length()));
        }
    }

    /// The next frame, the one decoded first of all tracks', its data yet to
    /// be read, and the lane whose tables it is of; none at the file's end.
    fn peek(&mut self) -> Result<Option<(Option<usize>, Sample)>, Error> {
        let mut first: Option<(Option<usize>, Sample)> = None;
        for (n, lane) in self.lanes.iter_mut().enumerate() {
            if let Some(next) = lane.next()?
                && first
                    .as_ref()
                    .is_none_or(|(_, f)| next.0.decode < f.0.decode)
            {
                first = Some((Some(n), next));
            }
        }
        while first.is_none() && self.samples.is_empty() {
            if self.fragment()?.is_none() {
                return Ok(None);
            }
        }
        Ok(first.or_else(|| Some((None, self.samples.front()?.clone()))))
    }

    /// The next frame, passed.
    pub(crate) fn next(&mut self) -> Result<Option<Coded>, Error> {
        let Some((lane, (mut coded, place, size))) = self.peek()? else {
            return Ok(None);
        };
        match lane {
            Some(n) => self.lanes[n].pass(),
            None => drop(self.samples.pop_front()),
        }
        if size as usize > MAX_PACKET_BYTES {
            return Err(Error::TooLarge("a packet".to_owned()));
        }
        coded.data = read(&mut self.stream, place, size as usize)?;
        Ok(Some(coded))
    }

    /// Reads the next fragment's header; none at the file's end.
    fn fragment(&mut self) -> Result<Option<Kept>, Error> {
        if !self.fragmented {
            return Ok(None);
        }
        loop {
            let place = self.next_box;
            let Some((kind, body, end)) = header(&mut self.stream, place)? else {
                return Ok(None);
            };
            self.next_box = end;
            if &kind != b"moof" {
                continue;
            }
            if end - body > MAX_MOOF_BYTES {
                return Err(Error::TooLarge("an MP4 header".to_owned()));
            }
            // A few bytes name thousands of samples, and each has a byte or
            // an entry of its own, which are before the next fragment or
            // not far. Nothing said of the file's length counts, nor bytes
            // passed that no sample had.
            let (owed, last) = self.owed;
            let owed = owed.saturating_sub(place.saturating_sub(last));
            if owed > MAX_SAMPLES_OWED {
                return Err(malformed("fragments of more than the file"));
            }
            let nexts = self.lanes.iter().map(|l| l.track.next).collect();
            let moof = read(&mut self.stream, body, (end - body) as usize)?;
            let mut tracks: Vec<fragments::Track> =
                self.lanes.iter().map(|l| l.track.clone()).collect();
            let samples = fragments::moof(&moof, &mut tracks, place, end)?;
            for (lane, track) in self.lanes.iter_mut().zip(tracks) {
                lane.track.next = track.next;
            }
            self.owed = (owed + samples.len() as u64, place);
            let samples = samples.into_iter();
            let mut samples: Vec<Sample> = samples
                .filter_map(|s| Some((s.frame?, s.at, s.size)))
                .collect();
            samples.sort_by_key(|(coded, ..)| coded.decode);
            let key = samples
                .iter()
                .find(|(coded, ..)| coded.key && coded.track == self.lead)
                .map(|(coded, ..)| coded.time);
            self.samples = samples.into();
            let kept = Kept { place, nexts, key };
            let room = (self.kept.len() + 1) * self.lanes.len() <= MAX_FRAGMENTS_KEPT;
            if room && self.kept.last().is_none_or(|k| k.place < place) {
                self.kept.push(kept.clone());
            }
            return Ok(Some(kept));
        }
    }

    /// Goes to the frame decoding must start at to show `track` at `time`
    /// microseconds, the other tracks to that frame's time; to the first
    /// frame where nothing is shown by then. The time.
    pub(crate) fn seek(&mut self, time: i64, track: u32) -> Result<i64, Error> {
        let Some(n) = self.lanes.iter().position(|l| l.track.id == track) else {
            return Err(malformed("a seek by no track"));
        };
        // Past the tables' samples, where fragments follow.
        let lane = &self.lanes[n];
        let past = lane.tables.sizes.count() == 0 || lane.ticks(time) >= lane.tables.end();
        if self.fragmented
            && past
            && let Some(shown) = self.seek_fragments(time)?
        {
            self.lanes.iter_mut().for_each(|l| l.beside(shown));
            return Ok(shown);
        }
        let lane = &mut self.lanes[n];
        lane.go(lane.ticks(time));
        if let Some((found, ..)) = lane.next()? {
            for (other, lane) in self.lanes.iter_mut().enumerate() {
                if other != n {
                    lane.beside(found.time);
                }
            }
            self.read_from(0, None);
            return Ok(found.time);
        }
        self.rewind();
        Ok(self.peek()?.map_or(0, |(_, (first, ..))| first.time))
    }

    /// Reads the indexes (`sidx`) from the box at `at` to the first
    /// fragment. One that does not read is left: a seek does without.
    fn indexes(&mut self, mut at: u64) {
        while let Ok(Some((kind, body, end))) = header(&mut self.stream, at) {
            match &kind {
                b"sidx" => drop(self.sidx(body, end)),
                b"moof" | b"mdat" => return,
                _ => {}
            }
            at = end;
        }
    }

    /// The presentation's microseconds at `ticks` of `scale`, as the track
    /// `id` has its edit.
    fn shown(&self, id: u32, ticks: u64, scale: u32) -> Result<i64, Error> {
        let lane = self.lanes.iter().find(|l| l.track.id == id);
        let edit = lane.map_or(Ok(0), |l| micros(l.track.edit, l.track.scale))?;
        let ticks = i64::try_from(ticks).unwrap_or(i64::MAX);
        Ok(micros(ticks, scale)?.saturating_sub(edit))
    }

    /// Reads the `sidx` whose body is from `body` to `end`: where each of
    /// its parts, or an index of those, starts, one after another from its
    /// own end.
    fn sidx(&mut self, body: u64, end: u64) -> Result<(), Error> {
        if end - body > MAX_INDEX_BYTES {
            return Err(Error::TooLarge("an MP4 index".to_owned()));
        }
        let sidx = read(&mut self.stream, body, (end - body) as usize)?;
        let mut fields = Fields(&sidx);
        let width = if full(&mut fields)?.0 == 0 { 4 } else { 8 };
        let (id, scale) = (fields.u32()?, fields.u32()?);
        let mut time = fields.number(width)?;
        let mut place = end.saturating_add(fields.number(width)?);
        fields.u16()?;
        for _ in 0..fields.u16()? {
            let size = fields.u32()? & 0x7FFF_FFFF;
            let length = fields.u32()?;
            fields.u32()?;
            if self.index.len() < MAX_INDEXED {
                self.index.push((self.shown(id, time, scale)?, place));
            }
            time = time.saturating_add(u64::from(length));
            place = place.saturating_add(u64::from(size));
        }
        self.index_end = self.index_end.max(self.shown(id, time, scale)?);
        Ok(())
    }

    /// Reads the index at the file's end (`mfra`), which its last bytes say
    /// the length of.
    fn end_index(&mut self) -> Result<(), Error> {
        if !self.stream.is_seekable() {
            return Ok(());
        }
        let length = self.stream.byte_len().ok_or(Error::Ended)?;
        let at = length.checked_sub(4).ok_or(Error::Ended)?;
        let size = Fields(&read(&mut self.stream, at, 4)?).u32()?;
        let at = length.checked_sub(u64::from(size)).ok_or(Error::Ended)?;
        let Some((kind, body, end)) = header(&mut self.stream, at)? else {
            return Ok(());
        };
        if &kind != b"mfra" || end - body > MAX_INDEX_BYTES {
            return Ok(());
        }
        let mfra = read(&mut self.stream, body, (end - body) as usize)?;
        let lead = self.lanes.iter().find(|l| l.track.id == self.lead);
        let Some(scale) = lead.map(|l| l.track.scale) else {
            return Ok(());
        };
        for part in boxes(&mfra) {
            let (kind, body) = part?;
            let mut fields = Fields(body);
            if &kind != b"tfra" {
                continue;
            }
            let width = if full(&mut fields)?.0 == 1 { 8 } else { 4 };
            if fields.u32()? != self.lead {
                continue;
            }
            let widths = fields.u32()?;
            let rest = (0..3).map(|n| (widths >> (2 * n) & 3) as usize + 1).sum();
            for _ in 0..fields.u32()? {
                let (time, place) = (fields.number(width)?, fields.number(width)?);
                fields.take(rest)?;
                if self.index.len() < MAX_INDEXED {
                    self.index
                        .push((self.shown(self.lead, time, scale)?, place));
                }
            }
        }
        Ok(())
    }

    /// The last fragment the file's index has at `time` or before.
    fn indexed(&mut self, time: i64) -> Option<(i64, u64)> {
        let last = |index: &[(i64, u64)]| index.iter().filter(|(at, _)| *at <= time).max().copied();
        for _ in 0..MAX_INDEX_DEPTH {
            let (_, place) = last(&self.index)?;
            // An index of what is there, its first part's time the same.
            let Ok(Some((kind, body, end))) = header(&mut self.stream, place) else {
                break;
            };
            if &kind != b"sidx" || self.sidx(body, end).is_err() {
                break;
            }
        }
        last(&self.index)
    }

    /// Reads fragments on to the first whose keyframe is shown past `time`.
    /// The last before it, `found` where there is none.
    fn walk(&mut self, time: i64, mut found: Option<Kept>) -> Result<Option<Kept>, Error> {
        while let Some(kept) = self.fragment()? {
            match kept.key {
                Some(key) if key > time => break,
                Some(_) => found = Some(kept),
                None => {}
            }
        }
        Ok(found)
    }

    /// Goes to the last keyframe shown at `time` or before in a fragment,
    /// if one is: by the file's index where it has one that is right, or fragment by
    /// fragment from the last one read.
    fn seek_fragments(&mut self, time: i64) -> Result<Option<i64>, Error> {
        let past = |kept: &Kept| kept.key.is_some_and(|key| key > time);
        let read_past = self.kept.iter().any(past);
        if !read_past && self.index.is_empty() && !self.end_read {
            self.end_read = true;
            let _ = self.end_index();
        }
        let before = |kept: &&Kept| kept.key.is_some_and(|key| key <= time);
        let kept = self.kept.iter().rev().find(before).cloned();
        let mut found = None;
        if let Some((at, place)) = self.indexed(time)
            && kept.as_ref().and_then(|k| k.key).is_none_or(|key| key < at)
        {
            let nexts: Vec<Option<i64>> = self.lanes.iter().map(|l| Some(l.ticks(at))).collect();
            self.read_from(place, Some(&nexts));
            found = self.walk(time, None).unwrap_or(None);
        }
        if found.is_none() {
            match &kept {
                Some(kept) => self.read_from(kept.place, Some(&kept.nexts)),
                None => self.read_from(0, None),
            }
            found = self.walk(time, kept)?;
        }
        let Some(kept) = found else {
            return Ok(None);
        };
        self.read_from(kept.place, Some(&kept.nexts));
        self.fragment()?;
        let lead = self.lead;
        let keys = self.samples.iter().map(|(coded, ..)| coded);
        let mut keys = keys.filter(|c| c.key && c.track == lead && c.time <= time);
        let Some((from, shown)) = keys.next_back().map(|c| (c.decode, c.time)) else {
            return Ok(None);
        };
        self.samples.retain(|(coded, ..)| {
            if coded.track == lead {
                coded.decode >= from
            } else {
                coded.time.saturating_add(coded.duration) > shown
            }
        });
        Ok(Some(shown))
    }
}

/// `length` where it is one: neither nothing nor all ones is.
fn known(length: u64) -> Option<i64> {
    let none = [0, u64::from(u32::MAX)].contains(&length);
    i64::try_from(length).ok().filter(|_| !none)
}

/// The box at `at`: its kind, where its body starts, and where it ends;
/// none at the file's end.
fn header(
    stream: &mut MediaSourceStream<'static>,
    at: u64,
) -> Result<Option<([u8; 4], u64, u64)>, Error> {
    let bytes = match (read(stream, at, 8), stream.byte_len()) {
        (Ok(bytes), _) => bytes,
        // Of a file of no known length, that is where it ends.
        (Err(_), None) => return Ok(None),
        (Err(_), Some(length)) if at.saturating_add(8) > length => return Ok(None),
        (Err(e), _) => return Err(e),
    };
    let mut fields = Fields(&bytes);
    let short = fields.u32()?;
    let kind = fields.take(4)?.try_into().unwrap_or_default();
    let (size, long) = match short {
        // To the file's end.
        0 => (u64::MAX, 8),
        1 => (Fields(&read(stream, at + 8, 8)?).u64()?, 16),
        n => (u64::from(n), 8),
    };
    if size < long {
        return Err(malformed("a box smaller than its header"));
    }
    let end = at.saturating_add(size);
    Ok(Some((kind, at.saturating_add(long), end)))
}

/// The `len` bytes at `at`, no more memory taken than there are bytes. A
/// source gone says it was interrupted, for good: no error is tried again.
fn read(stream: &mut MediaSourceStream<'static>, at: u64, len: usize) -> Result<Vec<u8>, Error> {
    let end = at.checked_add(len as u64).ok_or(Error::Ended)?;
    if end > stream.byte_len().unwrap_or(i64::MAX as u64) {
        return Err(Error::Ended);
    }
    if stream.pos() != at && stream.seek_buffered(at) != at {
        stream.seek(SeekFrom::Start(at)).map_err(|_| Error::Ended)?;
    }
    let mut bytes = Vec::new();
    while bytes.len() < len {
        let had = bytes.len();
        bytes.resize(len.min(had + MAX_READ), 0);
        match stream.read(&mut bytes[had..]) {
            Ok(0) | Err(_) => return Err(Error::Ended),
            Ok(read) => bytes.truncate(had + read),
        }
    }
    Ok(bytes)
}
