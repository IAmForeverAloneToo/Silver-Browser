//! What a renderer and its decoder process may say to each other, and
//! when. The renderer and the browser between them each keep a
//! [`Streams`] of their own and put every message through it: the
//! browser trusts neither end, the renderer not the decoder.
//!
//! A renderer's decoder process may end, and another start: what was open
//! is gone ([`Streams::end`]), and the numbers go on.
//!
//! Messages cross: a stream closed at one end, or failed at the other,
//! may still be spoken of by the end that has yet to hear. Such a message
//! is [`Verdict::Late`], and dropped. Anything else out of place is
//! [`Breach`], after which its sender is ended.

use std::collections::{BTreeMap, VecDeque};

use super::wire::{CODEC_VERSION, Codec, FromCodec, ToCodec};

/// The streams a renderer may have open.
pub const MAX_STREAMS: usize = 16;
/// The longest setup: an `avcC` of a few parameter sets.
pub const MAX_SETUP_BYTES: usize = 64 << 10;
/// The longest coded frame.
pub const MAX_PACKET_BYTES: usize = 8 << 20;
/// The packets a stream may have in flight, not yet [`FromCodec::Taken`].
pub const MAX_UNTAKEN: usize = 16;
/// The bytes of packets a renderer's streams may have so in flight,
/// together: what the browser may be made to hold for it.
pub const MAX_UNTAKEN_BYTES: usize = 32 << 20;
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
    /// The packets in flight, by their bytes, the oldest first.
    untaken: VecDeque<usize>,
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

impl Stream {
    /// The answer the decoder owes it, by name.
    fn owed(&self) -> Option<&'static str> {
        if !self.opened {
            return Some("its opening");
        }
        if self.flushing {
            return Some("a flush");
        }
        // One with all its output out waits on the renderer.
        if self.unused >= Streams::ahead(self.codec) {
            return None;
        }
        if !self.untaken.is_empty() {
            return Some("a packet");
        }
        self.draining.then_some("its end")
    }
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

    /// Whether a packet of `stream`, of `bytes`, may be sent now.
    pub fn takes_packet(&self, stream: u32, bytes: usize) -> bool {
        self.untaken_bytes() + bytes <= MAX_UNTAKEN_BYTES
            && self.open.get(&stream).is_some_and(|s| {
                s.opened && s.untaken.len() < MAX_UNTAKEN && !s.flushing && !s.draining
            })
    }

    /// Whether `stream`'s end may be asked for now.
    pub fn takes_end(&self, stream: u32) -> bool {
        let stream = self.open.get(&stream);
        stream.is_some_and(|s| s.opened && !s.flushing && !s.draining)
    }

    /// Whether it may be flushed now.
    pub fn takes_flush(&self, stream: u32) -> bool {
        self.open.get(&stream).is_some_and(|s| !s.flushing)
    }

    /// The bytes of packets in flight, of all the streams.
    pub fn untaken_bytes(&self) -> usize {
        self.open.values().flat_map(|s| &s.untaken).sum()
    }

    /// Whether the process said it is ready.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// The highest number a stream was opened with.
    pub fn last(&self) -> Option<u32> {
        self.last
    }

    /// The process ended, with the streams up to `last`: they are gone,
    /// and what is still said of them is late. Those after it are the
    /// next process's.
    pub fn end(&mut self, last: u32) {
        self.ready = false;
        self.open.retain(|number, _| *number > last);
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

    /// Whether the decoder owes some stream an answer.
    pub fn owed(&self) -> bool {
        self.open.values().any(|stream| stream.owed().is_some())
    }

    /// The streams it owes one: what a watch for a process that hangs
    /// waits on, and what one that ended may have ended of.
    pub fn owing(&self) -> impl Iterator<Item = u32> + '_ {
        let owed = self
            .open
            .iter()
            .filter(|(_, stream)| stream.owed().is_some());
        owed.map(|(number, _)| *number)
    }

    /// What it owes stream `number`, for people to read.
    pub fn owed_to(&self, number: u32) -> Option<String> {
        let stream = self.open.get(&number)?;
        let owed = stream.owed()?;
        Some(format!("stream {number} ({:?}) {owed}", stream.codec))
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
                    untaken: VecDeque::new(),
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
        let bytes = self.untaken_bytes();
        let Some(stream) = self.find(message.stream())? else {
            return Ok(Verdict::Late);
        };
        match message {
            ToCodec::Open { .. } => {}
            ToCodec::Packet { data, .. } => {
                if !stream.opened {
                    return Err(Breach("a packet before its stream was opened"));
                }
                if stream.flushing || stream.draining {
                    return Err(Breach("a packet before the flush or the end was answered"));
                }
                if stream.untaken.len() >= MAX_UNTAKEN {
                    return Err(Breach("too many packets"));
                }
                if bytes + data.0.len() > MAX_UNTAKEN_BYTES {
                    return Err(Breach("too many bytes of packets"));
                }
                stream.untaken.push_back(data.0.len());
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
        let Some(number) = message.stream() else {
            return Err(Breach("ready twice"));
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
                if stream.untaken.pop_front().is_none() {
                    return Err(Breach("a packet taken that was never sent"));
                }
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
                stream.untaken.clear();
                stream.unused = 0;
            }
            FromCodec::Drained { .. } => {
                if !stream.draining || !stream.untaken.is_empty() {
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
