//! Media Source Extensions' byte streams: the initialization and media
//! segments a page appends to a `SourceBuffer`, in pieces cut anywhere,
//! read into tracks and coded frames as soon as their bytes are there.
//! `Demuxer` reads whole files and waits for bytes; this never waits.
//!
//! What a segment gives does not depend on where it was cut, a frame's
//! bytes are never given twice, and nothing here is larger than what was
//! appended but by the bounds below (the `mse_segments` fuzz target).

pub(crate) mod mp4;
pub(crate) mod reader;
#[cfg(test)]
pub(crate) mod tests;
mod webm;

use crate::{Error, TrackKind};

/// The most bytes of a segment's headers (`moov`, `moof`, `Tracks`) held
/// while they are read whole.
pub const MAX_HEADER_BYTES: usize = 16 << 20;
/// The most frames one `moof` may name.
pub const MAX_FRAMES: usize = 1 << 16;

/// The byte stream formats read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    WebM,
}

/// A track an initialization segment names.
#[derive(Debug, Clone, PartialEq)]
pub struct InitTrack {
    pub id: u32,
    pub kind: TrackKind,
}

/// An initialization segment.
#[derive(Debug, Clone, PartialEq)]
pub struct Init {
    /// The presentation's length in microseconds, when it says.
    pub duration: Option<i64>,
    /// Its sound and picture tracks; others are left out.
    pub tracks: Vec<InitTrack>,
}

/// A coded frame, its times in microseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coded {
    pub track: u32,
    /// When it is decoded, and when it is shown.
    pub decode: i64,
    pub time: i64,
    pub duration: i64,
    /// Whether decoding can start at it.
    pub key: bool,
    pub data: Vec<u8>,
}

/// What appended bytes gave.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Init(Init),
    Frame(Coded),
}

#[derive(Debug)]
enum Format {
    Mp4(mp4::Reader),
    WebM(webm::Reader),
}

/// A `SourceBuffer`'s reader.
#[derive(Debug)]
pub struct SegmentReader {
    format: Format,
    failed: Option<Error>,
}

impl SegmentReader {
    pub fn new(container: Container) -> SegmentReader {
        SegmentReader {
            format: match container {
                Container::Mp4 => Format::Mp4(mp4::Reader::default()),
                Container::WebM => Format::WebM(webm::Reader::default()),
            },
            failed: None,
        }
    }

    /// Reads `bytes`, the stream's next, putting in `out` what they
    /// complete. What came before an error is in `out` too; after one,
    /// every append gives it again until a [`reset`](Self::reset).
    pub fn append(&mut self, bytes: &[u8], out: &mut Vec<Piece>) -> Result<(), Error> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let read = match &mut self.format {
            Format::Mp4(reader) => reader.append(bytes, out),
            Format::WebM(reader) => reader.append(bytes, out),
        };
        if let Err(error) = &read {
            self.failed = Some(error.clone());
        }
        read
    }

    /// Forgets a segment half read (the standard's "reset parser state");
    /// the tracks stay, so that a media segment may come next.
    pub fn reset(&mut self) {
        self.failed = None;
        match &mut self.format {
            Format::Mp4(reader) => reader.reset(),
            Format::WebM(reader) => reader.reset(),
        }
    }

    /// Whether a media segment is half read (the standard's
    /// PARSING_MEDIA_SEGMENT).
    pub fn in_media_segment(&self) -> bool {
        match &self.format {
            Format::Mp4(reader) => reader.in_media(),
            Format::WebM(reader) => reader.in_media(),
        }
    }
}

/// `ticks` of `1/scale` seconds as whole microseconds, rounded down.
pub(crate) fn micros(ticks: i64, scale: u32) -> Result<i64, Error> {
    if scale == 0 {
        return Err(Error::Malformed("a timescale of nothing".to_owned()));
    }
    i64::try_from((i128::from(ticks) * 1_000_000).div_euclid(i128::from(scale)))
        .map_err(|_| Error::TooLarge("a time".to_owned()))
}
