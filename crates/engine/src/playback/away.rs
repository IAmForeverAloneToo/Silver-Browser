//! A track decoded in the renderer's decoder process (H.264, AAC): what a
//! pipeline sends of it and hears back, which comes later.

use media::{Packet, PictureCodec, Sound, SoundCodec, Track, TrackKind};

use super::ahead::Waiting;
use crate::codec::client::{Failed, Next, Stream, Video};
use crate::codec::streams::samples;
use crate::codec::wire::{Codec, FromCodec, Matrix};

/// The decoder process's ticks in a second.
const TICKS: f64 = 1e7;

/// What came of a turn.
pub(super) enum Heard {
    /// A packet went, or an end was asked for.
    Nothing,
    Picture(media::Picture),
    Sound(Sound),
    /// All of it is out.
    Over,
    /// The process ended: the track starts again from a keyframe.
    Lost,
}

pub(super) struct Away {
    codec: Codec,
    setup: Vec<u8>,
    /// The track's rate, which its packets' trims are in.
    rate: f64,
    /// None until the client gives one, or once it was lost.
    stream: Option<Stream>,
    /// Whether nothing was sent since it was opened or flushed.
    fresh: bool,
    /// Whether its end was asked for, and whether that came.
    ending: bool,
    over: bool,
}

impl Away {
    /// For a track the decoder process takes.
    pub(super) fn of(track: &Track) -> Option<Away> {
        let (codec, setup, rate) = match &track.kind {
            TrackKind::Picture {
                codec: PictureCodec::H264,
                setup,
                ..
            } => (Codec::H264, setup, 1),
            TrackKind::Sound {
                codec: SoundCodec::Aac,
                setup,
                rate,
                ..
            } => (Codec::Aac, setup, *rate),
            _ => return None,
        };
        Some(Away {
            codec,
            setup: setup.clone(),
            rate: f64::from(rate.max(1)),
            stream: None,
            fresh: true,
            ending: false,
            over: false,
        })
    }

    /// Asks for a stream if it has none; it may have to wait.
    pub(super) fn open(&mut self, video: &Video) -> Result<(), Failed> {
        if self.stream.is_none() {
            self.stream = video.open(self.codec, &self.setup)?;
        }
        Ok(())
    }

    /// Whether all of it is out.
    pub(super) fn over(&self) -> bool {
        self.over
    }

    /// Whether it waits for its decoder: for a place, or an answer.
    pub(super) fn waits(&self) -> bool {
        !self.over && self.stream.as_ref().is_none_or(Stream::busy)
    }

    /// Whether [`Away::turn`] would do something, with these packets still
    /// to go, `ended` if no more come.
    pub(super) fn can(&self, waiting: &Waiting, ended: bool) -> bool {
        let Some(stream) = &self.stream else {
            return false;
        };
        !self.over
            && (stream.has_next()
                || match waiting.first() {
                    Some(packet) => stream.takes(packet.data.len()),
                    None => ended && !self.ending && stream.takes_end(),
                })
    }

    /// Hears the next output there is; none to hear is none.
    pub(super) fn hear(&mut self) -> Result<Option<Heard>, Failed> {
        let Some(next) = self.stream.as_ref().and_then(Stream::next) else {
            return Ok(None);
        };
        Ok(Some(match next {
            Next::Output(FromCodec::Picture {
                time,
                width,
                height,
                matrix,
                full_range,
                data,
                ..
            }) => {
                let matrix = match matrix {
                    Matrix::Bt601 => media::Nv12Matrix::Bt601,
                    Matrix::Bt709 => media::Nv12Matrix::Bt709,
                    Matrix::Bt2020 => media::Nv12Matrix::Bt2020,
                };
                let time = time as f64 / TICKS;
                let size = (width, height);
                // The rules saw to its size.
                media::Picture::from_nv12(time, size, &data.0, matrix, full_range)
                    .map(Heard::Picture)
                    .ok_or(Failed::Decode)?
            }
            Next::Output(FromCodec::Sound {
                time,
                rate,
                channels,
                data,
                ..
            }) => Heard::Sound(Sound {
                time: time as f64 / TICKS,
                rate,
                channels,
                samples: samples(&data.0),
            }),
            Next::Output(_) => Heard::Nothing,
            Next::Drained => {
                self.over = true;
                Heard::Over
            }
            Next::Lost => {
                self.stream = None;
                Heard::Lost
            }
            Next::Failed => return Err(Failed::Decode),
        }))
    }

    /// Sends `packet`, whose bytes it takes; false where it has to wait.
    pub(super) fn send(&mut self, packet: &mut Packet) -> Result<bool, Failed> {
        let Some(stream) = &self.stream else {
            return Ok(false);
        };
        // What is trimmed comes before the time the packet has.
        let time = packet.time - f64::from(packet.trim_start) / self.rate;
        let time = (time * TICKS).round() as i64;
        let sent = stream.put(time, self.fresh, &mut packet.data)?;
        self.fresh &= !sent;
        Ok(sent)
    }

    /// Asks for all it still holds.
    pub(super) fn end(&mut self) {
        if !self.ending {
            self.ending = self.stream.as_ref().is_some_and(Stream::drain);
        }
    }

    /// Forgets what it was sent: a seek.
    pub(super) fn reset(&mut self) {
        // One that is gone has nothing to forget: another is opened.
        self.stream.take_if(|stream| stream.gone());
        if let Some(stream) = &self.stream {
            stream.flush();
        }
        (self.fresh, self.ending, self.over) = (true, false, false);
    }
}
