//! The messages with the decoder process, from a renderer through the
//! browser and back. One process serves one renderer, so no message
//! names it. What a message may say, and when, is
//! [`super::streams::Streams`]'s to check.

use crate::ipc::{Bytes, wire_enum, wire_unit_enum};

/// The messages' version, which [`FromCodec::Ready`] carries.
pub const CODEC_VERSION: u32 = 1;

/// A stream's codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Aac,
}

wire_unit_enum!(Codec { 0 => Codec::H264, 1 => Codec::Aac });

/// Why the browser says a renderer's decoder process is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecEnd {
    /// It crashed, hung or broke a rule. Another starts when asked.
    Died,
    /// It had nothing to do.
    Idle,
    /// The site's decoders, or the tab's, ended too often: it gets none
    /// for some minutes.
    Refused,
    /// The codecs are off: none will come.
    Off,
}

wire_unit_enum!(CodecEnd {
    0 => CodecEnd::Died,
    1 => CodecEnd::Idle,
    2 => CodecEnd::Refused,
    3 => CodecEnd::Off,
});

/// The matrix a picture's colours were made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

wire_unit_enum!(Matrix { 0 => Matrix::Bt601, 1 => Matrix::Bt709, 2 => Matrix::Bt2020 });

wire_enum! {
    /// What a renderer asks of its decoder process. A stream's number is
    /// the renderer's, each higher than the last, none used again.
    #[derive(Debug, Clone, PartialEq)]
    pub enum ToCodec {
        /// Opens a stream: `setup` is H.264's `avcC` or AAC's
        /// AudioSpecificConfig.
        200 => Open { stream: u32, codec: Codec, setup: Bytes },
        /// A coded frame, at `time` in units of 100 ns.
        201 => Packet { stream: u32, time: i64, key: bool, data: Bytes },
        /// A picture or a block of sound of the stream's was used, and
        /// another may come.
        202 => Used { stream: u32 },
        /// Forget what the stream holds: a seek. `Flushed` answers it.
        203 => Flush { stream: u32 },
        /// Give what the stream still holds: its end. `Drained` answers.
        204 => Drain { stream: u32 },
        205 => Close { stream: u32 },
    }
}

wire_enum! {
    /// What a decoder process says.
    #[derive(Debug, Clone, PartialEq)]
    pub enum FromCodec {
        /// Its doors are closed and its decoders loaded: first, and once.
        250 => Ready { version: u32 },
        251 => Opened { stream: u32 },
        /// The stream's oldest packet unanswered went into its decoder, and
        /// all it gave for it was said.
        252 => Taken { stream: u32 },
        /// A picture: `width` by `height` of luma, then half as many rows
        /// of the two chromas interleaved (NV12), with no padding.
        253 => Picture {
            stream: u32,
            time: i64,
            width: u32,
            height: u32,
            matrix: Matrix,
            full_range: bool,
            data: Bytes,
        },
        /// A block of sound: `f32`s, little-endian, interleaved.
        254 => Sound { stream: u32, time: i64, rate: u32, channels: u16, data: Bytes },
        255 => Flushed { stream: u32 },
        256 => Drained { stream: u32 },
        /// The stream could not be opened or decoded further; it is gone.
        257 => Failed { stream: u32 },
    }
}

impl FromCodec {
    /// The stream it is of; none for the process's own.
    pub fn stream(&self) -> Option<u32> {
        match self {
            FromCodec::Ready { .. } => None,
            FromCodec::Opened { stream }
            | FromCodec::Taken { stream }
            | FromCodec::Picture { stream, .. }
            | FromCodec::Sound { stream, .. }
            | FromCodec::Flushed { stream }
            | FromCodec::Drained { stream }
            | FromCodec::Failed { stream } => Some(*stream),
        }
    }
}

impl ToCodec {
    pub fn stream(&self) -> u32 {
        match self {
            ToCodec::Open { stream, .. }
            | ToCodec::Packet { stream, .. }
            | ToCodec::Used { stream }
            | ToCodec::Flush { stream }
            | ToCodec::Drain { stream }
            | ToCodec::Close { stream } => *stream,
        }
    }
}
