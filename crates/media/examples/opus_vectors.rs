//! The Opus decoder on the official test vectors (RFC 8251), mono and
//! stereo: `cargo run --release -p media --example opus_vectors -- <folder>`.
//! `vendor/README.md` says where they are and when to run it. It ends with
//! an error if one of them fails, by the official comparison (the crate's
//! port of `opus_compare.c`), or if a packet's final range is not the one
//! the vector says.

#![forbid(unsafe_code)]

use std::path::Path;

#[path = "../../../vendor/opus-decoder/src/compare.rs"]
#[allow(warnings, clippy::all)]
mod compare;

const RATE: u32 = 48_000;

/// A vector's packets, each with its final range: both lengths and ranges
/// are 32 bits, the highest byte first.
fn packets(bytes: &[u8]) -> Vec<(&[u8], u32)> {
    let mut rest = bytes;
    let mut packets = Vec::new();
    while let Some((head, after)) = rest.split_first_chunk::<8>() {
        let [a, b, c, d, e, f, g, h] = *head;
        let length = u32::from_be_bytes([a, b, c, d]) as usize;
        packets.push((&after[..length], u32::from_be_bytes([e, f, g, h])));
        rest = &after[length..];
    }
    packets
}

fn samples(path: &Path) -> Vec<i16> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let pairs = bytes.as_chunks::<2>().0.iter();
    pairs.map(|pair| i16::from_le_bytes(*pair)).collect()
}

fn main() {
    let folder = std::env::args().nth(1).expect("the vectors' folder");
    let folder = Path::new(&folder);
    let mut failed = 0;
    for vector in 1..=12 {
        let name = format!("testvector{vector:02}");
        let bytes = std::fs::read(folder.join(format!("{name}.bit"))).expect("a vector");
        let packets = packets(&bytes);
        // The two outputs the standard has for each: one of them is to fit.
        let official = ["", "m"].map(|kind| samples(&folder.join(format!("{name}{kind}.dec"))));
        for channels in [1, 2] {
            let mut decoder = opus_decoder::OpusDecoder::new(RATE, channels).expect("a decoder");
            let mut frame = vec![0; decoder.max_frame_size_per_channel() * channels];
            let (mut sound, mut wrong) = (Vec::new(), 0);
            for (packet, range) in &packets {
                match decoder.decode(packet, &mut frame, false) {
                    Ok(length) => sound.extend_from_slice(&frame[..length * channels]),
                    Err(_) => wrong += 1,
                }
                wrong += usize::from(!packet.is_empty() && decoder.final_range() != *range);
            }
            let qualities = official.each_ref().map(|official| {
                compare::compare_quality(official, &sound, 2, channels, RATE)
                    .map_or(f32::NEG_INFINITY, |result| result.quality_percent)
            });
            let quality = qualities[0].max(qualities[1]);
            let passes = quality >= 0.0 && wrong == 0;
            failed += usize::from(!passes);
            let verdict = if passes { "passes" } else { "FAILS" };
            println!("{name} {channels} ch: {verdict}, {quality:.1}%, {wrong} packets wrong");
        }
    }
    println!("{failed} of 24 failed");
    std::process::exit(i32::from(failed > 0));
}
