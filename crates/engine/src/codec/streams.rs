//! What a renderer and its decoder process may say to each other, and
//! when. The renderer and the browser between them each keep a
//! [`Streams`] of their own and put every message through it: the
//! browser trusts neither end, the renderer not the decoder.
//!
//! Messages cross: a stream closed at one end, or failed at the other,
//! may still be spoken of by the end that has yet to hear. Such a message
//! is [`Verdict::Late`], and dropped. Anything else out of place is
//! [`Breach`], after which its sender is ended.

use std::collections::BTreeMap;

use super::wire::{CODEC_VERSION, Codec, FromCodec, ToCodec};

/// The streams a renderer may have open.
pub const MAX_STREAMS: usize = 16;
/// The longest setup: an `avcC` of a few parameter sets.
pub const MAX_SETUP_BYTES: usize = 64 << 10;
/// The longest coded frame.
pub const MAX_PACKET_BYTES: usize = 8 << 20;
/// The packets a stream may have in flight, not yet [`FromCodec::Taken`].
pub const MAX_UNTAKEN: usize = 16;
/// The pictures a stream may have out, not yet [`ToCodec::Used`].
pub const MAX_PICTURES: usize = 8;
/// The blocks of sound it may, 20 ms each or so.
pub const MAX_SOUNDS: usize = 64;
/// The sizes of picture the system's decoder documents.
pub const MIN_SIDE: u32 = 48;
pub const MAX_WIDTH: u32 = 4096;
pub const MAX_HEIGHT: u32 = 2304;
/// The most channels it gives.
pub const MAX_CHANNELS: u16 = 6;
/// The rates of sound it gives.
pub const MIN_RATE: u32 = 8_000;
pub const MAX_RATE: u32 = 48_000;
/// The most samples a channel in a block: AAC's frame has 1,024, or
/// 2,048 with SBR.
pub const MAX_BLOCK: usize = 8_192;

// The largest picture fits in a message.
const _: () = assert!(
    (MAX_WIDTH as usize * MAX_HEIGHT as usize) / 2 * 3 + 64 <= crate::ipc::MAX_MESSAGE
        && MAX_PACKET_BYTES + 64 <= crate::ipc::MAX_MESSAGE
);

/// What to do with a message that broke no rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Carry it out, or pass it on.
    Good,
    /// Of a stream that is gone, or of before its flush: drop it.
    Late,
}

/// The rule a message broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breach(pub &'static str);

impl std::fmt::Display for Breach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// A stream open at both ends, as far as the messages said.
#[derive(Debug)]
struct Stream {
    codec: Codec,
    opened: bool,
    untaken: usize,
    unused: usize,
    flushing: bool,
    draining: bool,
}

/// The streams of a renderer in its decoder process.
#[derive(Debug, Default)]
pub struct Streams {
    ready: bool,
    open: BTreeMap<u32, Stream>,
    /// The highest number a stream was opened with.
    last: Option<u32>,
}

impl Streams {
    pub fn new() -> Streams {
        Streams::default()
    }

    /// How many are open.
    pub fn len(&self) -> usize {
        self.open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Whether another packet of `stream` may be sent now.
    pub fn takes_packet(&self, stream: u32) -> bool {
        self.open
            .get(&stream)
            .is_some_and(|s| s.untaken < MAX_UNTAKEN && !s.flushing && !s.draining)
    }

    /// Whether the decoder may give more of `stream` now.
    pub fn takes_output(&self, stream: u32) -> bool {
        self.open
            .get(&stream)
            .is_some_and(|s| s.opened && s.unused < Self::ahead(s.codec))
    }

    /// Whether `stream`'s end was asked for and is not given yet.
    pub fn draining(&self, stream: u32) -> bool {
        self.open.get(&stream).is_some_and(|s| s.draining)
    }

    /// The streams the decoder owes an answer: what a watch for one that
    /// hangs waits on.
    pub fn owed(&self) -> bool {
        self.open.values().any(|s| {
            !s.opened || s.flushing || {
                // One with all its output out waits on the renderer.
                s.unused < Self::ahead(s.codec) && (s.untaken > 0 || s.draining)
            }
        })
    }

    fn ahead(codec: Codec) -> usize {
        match codec {
            Codec::H264 => MAX_PICTURES,
            Codec::Aac => MAX_SOUNDS,
        }
    }

    /// The stream `number`; `None` for one that is gone.
    fn find(&mut self, number: u32) -> Result<Option<&mut Stream>, Breach> {
        if self.last.is_none_or(|last| number > last) {
            return Err(Breach("a stream never opened"));
        }
        Ok(self.open.get_mut(&number))
    }

    /// A message of the renderer's.
    pub fn sent(&mut self, message: &ToCodec) -> Result<Verdict, Breach> {
        if let ToCodec::Open {
            stream,
            codec,
            setup,
        } = message
        {
            if self.last.is_some_and(|last| *stream <= last) {
                return Err(Breach("a stream's number used again"));
            }
            if self.open.len() >= MAX_STREAMS {
                return Err(Breach("too many streams"));
            }
            if setup.0.is_empty() || setup.0.len() > MAX_SETUP_BYTES {
                return Err(Breach("a setup of a wrong size"));
            }
            self.last = Some(*stream);
            self.open.insert(
                *stream,
                Stream {
                    codec: *codec,
                    opened: false,
                    untaken: 0,
                    unused: 0,
                    flushing: false,
                    draining: false,
                },
            );
            return Ok(Verdict::Good);
        }
        if let ToCodec::Packet { data, .. } = message
            && (data.0.is_empty() || data.0.len() > MAX_PACKET_BYTES)
        {
            return Err(Breach("a packet of a wrong size"));
        }
        let Some(stream) = self.find(message.stream())? else {
            return Ok(Verdict::Late);
        };
        match message {
            ToCodec::Open { .. } => {}
            ToCodec::Packet { .. } => {
                if stream.flushing || stream.draining {
                    return Err(Breach("a packet before the flush or the end was answered"));
                }
                if stream.untaken >= MAX_UNTAKEN {
                    return Err(Breach("too many packets"));
                }
                stream.untaken += 1;
            }
            ToCodec::Used { .. } => {
                if stream.flushing {
                    return Err(Breach("a picture used after a flush"));
                }
                if stream.unused == 0 {
                    return Err(Breach("a picture used that never came"));
                }
                stream.unused -= 1;
            }
            ToCodec::Flush { .. } => {
                if stream.flushing {
                    return Err(Breach("a flush in a flush"));
                }
                stream.flushing = true;
            }
            ToCodec::Drain { .. } => {
                if stream.flushing || stream.draining {
                    return Err(Breach("an end before the flush or the end was answered"));
                }
                stream.draining = true;
            }
            ToCodec::Close { stream } => {
                self.open.remove(stream);
            }
        }
        Ok(Verdict::Good)
    }

    /// A message of the decoder process's.
    pub fn received(&mut self, message: &FromCodec) -> Result<Verdict, Breach> {
        if let FromCodec::Ready { version } = message {
            if self.ready {
                return Err(Breach("ready twice"));
            }
            if *version != CODEC_VERSION {
                return Err(Breach("another version"));
            }
            self.ready = true;
            return Ok(Verdict::Good);
        }
        if !self.ready {
            return Err(Breach("a message before it was ready"));
        }
        well_formed(message)?;
        let number = match message {
            FromCodec::Ready { .. } => return Err(Breach("ready twice")),
            FromCodec::Opened { stream }
            | FromCodec::Taken { stream }
            | FromCodec::Picture { stream, .. }
            | FromCodec::Sound { stream, .. }
            | FromCodec::Flushed { stream }
            | FromCodec::Drained { stream }
            | FromCodec::Failed { stream } => *stream,
        };
        let Some(stream) = self.find(number)? else {
            return Ok(Verdict::Late);
        };
        if !stream.opened && !matches!(message, FromCodec::Opened { .. } | FromCodec::Failed { .. })
        {
            return Err(Breach("a message of a stream not opened yet"));
        }
        match message {
            FromCodec::Ready { .. } => {}
            FromCodec::Opened { .. } => {
                if stream.opened {
                    return Err(Breach("a stream opened twice"));
                }
                stream.opened = true;
            }
            FromCodec::Taken { .. } => {
                if stream.untaken == 0 {
                    return Err(Breach("a packet taken that was never sent"));
                }
                stream.untaken -= 1;
            }
            FromCodec::Picture { .. } | FromCodec::Sound { .. } => {
                let picture = matches!(message, FromCodec::Picture { .. });
                if picture != (stream.codec == Codec::H264) {
                    return Err(Breach("a picture of sound, or sound of pictures"));
                }
                if stream.unused >= Self::ahead(stream.codec) {
                    return Err(Breach("too much ahead"));
                }
                stream.unused += 1;
                if stream.flushing {
                    return Ok(Verdict::Late);
                }
            }
            FromCodec::Flushed { .. } => {
                if !stream.flushing {
                    return Err(Breach("a flush no one asked for"));
                }
                // What was in flight is forgotten at both ends.
                (stream.flushing, stream.draining) = (false, false);
                (stream.untaken, stream.unused) = (0, 0);
            }
            FromCodec::Drained { .. } => {
                if !stream.draining || stream.untaken > 0 {
                    return Err(Breach("an end no one asked for, or before its packets"));
                }
                stream.draining = false;
                if stream.flushing {
                    return Ok(Verdict::Late);
                }
            }
            FromCodec::Failed { .. } => {
                self.open.remove(&number);
            }
        }
        Ok(Verdict::Good)
    }
}

/// Whether what a picture or a block of sound says of itself holds.
pub(super) fn well_formed(message: &FromCodec) -> Result<(), Breach> {
    match message {
        FromCodec::Picture {
            width,
            height,
            data,
            ..
        } => {
            if !(MIN_SIDE..=MAX_WIDTH).contains(width) || !(MIN_SIDE..=MAX_HEIGHT).contains(height)
            {
                return Err(Breach("a picture of a size no decoder gives"));
            }
            let (width, height) = (*width as usize, *height as usize);
            let chroma = width.div_ceil(2) * 2 * height.div_ceil(2);
            if data.0.len() != width * height + chroma {
                return Err(Breach("a picture's bytes, not as many as its size"));
            }
        }
        FromCodec::Sound {
            rate,
            channels,
            data,
            ..
        } => {
            if !(1..=MAX_CHANNELS).contains(channels) || !(MIN_RATE..=MAX_RATE).contains(rate) {
                return Err(Breach("sound no decoder gives"));
            }
            let frame = usize::from(*channels) * size_of::<f32>();
            if data.0.is_empty()
                || !data.0.len().is_multiple_of(frame)
                || data.0.len() / frame > MAX_BLOCK
            {
                return Err(Breach("a block of sound of a wrong size"));
            }
        }
        _ => {}
    }
    Ok(())
}

/// A block's samples, one that is no number silent: the mixer adds them
/// to every other sound.
pub fn samples(data: &[u8]) -> Vec<f32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .map(|sample| if sample.is_finite() { sample } else { 0.0 })
        .collect()
}
