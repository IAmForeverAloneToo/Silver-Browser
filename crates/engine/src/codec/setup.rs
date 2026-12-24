//! What a file says of its H.264 or AAC before the first packet, read
//! into what the system's decoders want. A page chose every byte of it:
//! this is the part of the decoder process that is ours to get right.

/// Before each unit of an H.264 stream as the decoder reads it.
const START: [u8; 4] = [0, 0, 0, 1];
/// The most parameter sets of a kind an `avcC` may name.
const MAX_SETS: usize = 32;

/// H.264's setup, an `avcC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Avc {
    /// The bytes of a unit's length in a packet: 1, 2 or 4.
    length: usize,
    /// The parameter sets, each after a start code.
    sets: Vec<u8>,
}

impl Avc {
    /// Reads an `avcC`; `None` for one that is broken, or has no set of
    /// either kind.
    pub fn read(setup: &[u8]) -> Option<Avc> {
        let (head, mut rest) = setup.split_first_chunk::<6>()?;
        if head[0] != 1 {
            return None;
        }
        let length = usize::from(head[4] & 3) + 1;
        if length == 3 {
            return None;
        }
        let mut sets = Vec::with_capacity(setup.len() + 8);
        let mut take = |count: usize, rest: &mut &[u8]| {
            if count == 0 || count > MAX_SETS {
                return None;
            }
            for _ in 0..count {
                let (size, after) = rest.split_first_chunk::<2>()?;
                let (set, after) =
                    after.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
                if set.is_empty() {
                    return None;
                }
                sets.extend_from_slice(&START);
                sets.extend_from_slice(set);
                *rest = after;
            }
            Some(())
        };
        take(usize::from(head[5] & 31), &mut rest)?;
        let (count, after) = rest.split_first()?;
        rest = after;
        take(usize::from(*count), &mut rest)?;
        // What a high profile may add after says nothing the sets do not.
        Some(Avc { length, sets })
    }

    /// The packet as the decoder reads it: a start code for each length,
    /// the parameter sets first with a keyframe. `None` for a length past
    /// the packet's end, or a packet of nothing.
    pub fn packet(&self, data: &[u8], key: bool) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(data.len() + self.sets.len() + 64);
        if key {
            out.extend_from_slice(&self.sets);
        }
        let (sets, mut rest) = (out.len(), data);
        while !rest.is_empty() {
            let (size, after) = rest.split_at_checked(self.length)?;
            let size = size
                .iter()
                .fold(0, |size, byte| size << 8 | usize::from(*byte));
            let (unit, after) = after.split_at_checked(size)?;
            if !unit.is_empty() {
                out.extend_from_slice(&START);
                out.extend_from_slice(unit);
            }
            rest = after;
        }
        (out.len() > sets).then_some(out)
    }
}

/// AAC's setup, an AudioSpecificConfig, as far as the decoder has to be
/// told of it beside its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aac {
    /// The rate its frames are coded at, before SBR doubles it.
    pub rate: u32,
    pub channels: u16,
}

const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

impl Aac {
    /// Reads an AudioSpecificConfig; `None` for one that is broken or
    /// that the system's decoder does not play: other than AAC-LC with
    /// or without SBR and PS, more than 5.1, a rate it does not list.
    pub fn read(setup: &[u8]) -> Option<Aac> {
        const LC: u32 = 2;
        const SBR: u32 = 5;
        const PS: u32 = 29;
        let mut bits = Bits { data: setup, at: 0 };
        let mut kind = bits.take(5)?;
        let rate = bits.rate()?;
        let channels = bits.take(4)?;
        if kind == SBR || kind == PS {
            // SBR's own rate, then the kind of the frames under it.
            bits.rate()?;
            kind = bits.take(5)?;
        }
        if kind != LC || !(1..=6).contains(&channels) {
            return None;
        }
        if !(super::streams::MIN_RATE..=super::streams::MAX_RATE).contains(&rate) {
            return None;
        }
        Some(Aac {
            rate,
            channels: channels as u16,
        })
    }
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    fn rate(&mut self) -> Option<u32> {
        match self.take(4)? {
            15 => self.take(24),
            index => RATES.get(index as usize).copied(),
        }
    }
}
