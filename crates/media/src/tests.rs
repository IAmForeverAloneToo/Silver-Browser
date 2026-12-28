//! The crate against the reference browser's clips (`fixtures/`).

use crate::*;

const CLIP_WEBM: &[u8] = include_bytes!("../fixtures/clip.webm");
const CLIP_VIDEO: &[u8] = include_bytes!("../fixtures/clip-video.webm");
const CLIP_AUDIO: &[u8] = include_bytes!("../fixtures/clip-audio.webm");
/// The media_demux fuzz target's input of CI run 47854655870: a WebM
/// whose sound track decoded to samples that are no finite numbers.
const NONFINITE_SOUND: &[u8] = include_bytes!("../fixtures/nonfinite-sound.webm");
const CLIP_OGG: &[u8] = include_bytes!("../fixtures/clip.opus.ogg");
const CLIP_MP4: &[u8] = include_bytes!("../fixtures/clip.mp4");
/// 7,980,000 packets of Opus, a byte each and that `FF`, which is no packet.
const SHARED: &[u8] = include_bytes!("../fixtures/shared-chunks.mp4");
const TONE_WAV: &[u8] = include_bytes!("../fixtures/tone.wav");

fn open(bytes: &[u8]) -> Demuxer {
    Demuxer::open(Box::new(Bytes::new(bytes.to_vec())), &Hint::default()).expect("it opens")
}

/// Every picture of `bytes`'s picture track.
fn pictures(bytes: &[u8]) -> Vec<Picture> {
    let mut demuxer = open(bytes);
    let track = demuxer.first_picture().expect("a picture track").clone();
    let mut decoder = PictureDecoder::new(&track).unwrap();
    let mut out = Vec::new();
    while let Some(packet) = demuxer.next_packet().unwrap() {
        if packet.track == track.id {
            out.extend(decoder.decode(&packet).unwrap());
        }
    }
    out.extend(decoder.drain().unwrap());
    out
}

fn near(a: [u8; 4], b: [u8; 3]) -> bool {
    a[..3].iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3) && a[3] == 255
}

#[test]
fn the_clips_tracks_and_durations_are_read_from_each_container() {
    for (bytes, sound, picture, duration) in [
        (CLIP_WEBM, true, true, 2.1),
        (CLIP_VIDEO, false, true, 2.0),
        (CLIP_AUDIO, true, false, 2.02),
        (CLIP_OGG, true, false, 2.0065),
        (CLIP_MP4, true, true, 2.02),
        (TONE_WAV, true, false, 1.0),
    ] {
        let demuxer = open(bytes);
        assert_eq!(demuxer.first_sound().is_some(), sound, "{demuxer:?}");
        assert_eq!(demuxer.first_picture().is_some(), picture, "{demuxer:?}");
        let got = demuxer.duration().expect("a duration");
        assert!(
            (got - duration).abs() < 0.03,
            "{got} for {duration}: {demuxer:?}"
        );
        if let Some(track) = demuxer.first_picture() {
            assert!(
                matches!(
                    track.kind,
                    TrackKind::Picture {
                        codec: PictureCodec::Av1,
                        width: 160,
                        height: 120,
                        ..
                    }
                ),
                "{track:?}"
            );
        }
        if let Some(track) = demuxer.first_sound() {
            assert!(
                matches!(
                    track.kind,
                    TrackKind::Sound {
                        channels: 2,
                        rate: 48_000,
                        ..
                    }
                ),
                "{track:?}"
            );
        }
    }
}

#[test]
fn av1_pictures_are_the_colours_of_their_times_as_the_reference_shows_them() {
    for bytes in [CLIP_WEBM, CLIP_VIDEO, CLIP_MP4] {
        let pictures = pictures(bytes);
        assert_eq!(pictures.len(), 20);
        for (i, p) in pictures.iter().enumerate() {
            assert!((p.time - i as f64 / 10.0).abs() < 1e-6, "{p:?}");
            assert_eq!((p.width, p.height), (160, 120));
            // The reference reads red as 255, 1, 0 and green as 0, 255, 1.
            let want = if i < 10 { [255, 1, 0] } else { [0, 255, 1] };
            assert!(near(p.pixel(80, 60), want), "{i}: {:?}", p.pixel(80, 60));
            assert!(near(p.pixel(0, 0), want) && near(p.pixel(159, 119), want));
        }
    }
}

#[test]
fn a_seek_lands_on_the_keyframe_before_and_decodes_to_its_time() {
    let mut demuxer = open(CLIP_VIDEO);
    let track = demuxer.first_picture().unwrap().clone();
    let at = demuxer.seek(1.5, track.id).unwrap();
    assert!(at <= 1.5 + 1e-9, "{at}");
    let mut decoder = PictureDecoder::new(&track).unwrap();
    let mut shown = None;
    while let Some(packet) = demuxer.next_packet().unwrap() {
        for p in decoder.decode(&packet).unwrap() {
            if p.time <= 1.5 + 1e-9 {
                shown = Some(p);
            }
        }
    }
    let shown = shown.expect("a picture at or before 1.5 s");
    assert!((shown.time - 1.5).abs() < 1e-6, "{shown:?}");
    assert!(near(shown.pixel(80, 60), [0, 255, 1]));
}

#[test]
fn a_container_read_to_its_end_seeks_back() {
    for bytes in [CLIP_WEBM, CLIP_VIDEO, CLIP_AUDIO, CLIP_OGG, CLIP_MP4] {
        let mut demuxer = open(bytes);
        let track = demuxer.first_picture().or(demuxer.first_sound());
        let track = track.expect("a track").id;
        for to in [0.2, 1.5, 0.0] {
            while demuxer.next_packet().unwrap().is_some() {}
            let mut fresh = open(bytes);
            let at = demuxer.seek(to, track).expect("a seek back");
            assert_eq!(at, fresh.seek(to, track).unwrap());
            let next = |d: &mut Demuxer| d.next_packet().unwrap().expect("a packet").time;
            assert_eq!(next(&mut demuxer), next(&mut fresh));
        }
    }
}

/// The left channel's peak and the right's, and the left's sample 100.
fn tone(samples: &[f32]) -> (f32, f32, f32) {
    let left = samples.iter().step_by(2).fold(0f32, |m, s| m.max(s.abs()));
    let right = samples
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0f32, |m, s| m.max(s.abs()));
    (left, right, samples[200])
}

#[test]
fn opus_decodes_to_the_reference_browsers_samples_its_pre_skip_trimmed() {
    // The reference: 2 channels at 48 kHz, 96,000 frames from the Ogg
    // (its granule positions trim the end), left peak 0.5175, right
    // silent, left[100] -0.24600.
    let (rate, channels, samples) = decode_all(CLIP_OGG, 1 << 24).unwrap();
    assert_eq!((rate, channels), (48_000, 2));
    assert_eq!(samples.len() / 2, 96_000);
    let (left, right, at100) = tone(&samples);
    assert!((left - 0.5175).abs() < 0.002, "{left}");
    assert!(right < 1e-3, "{right}");
    assert!((at100 + 0.246).abs() < 0.002, "{at100}");
    // The WebM has no end trim: the reference gives 96,648 frames.
    let (_, _, webm) = decode_all(CLIP_AUDIO, 1 << 24).unwrap();
    assert_eq!(webm.len() / 2, 96_648);
    assert_eq!(&webm[..2000], &samples[..2000]);
    let (_, _, mp4) = decode_all(CLIP_MP4, 1 << 24).unwrap();
    assert_eq!(&mp4[..2000], &samples[..2000]);
}

#[test]
fn pcm_decodes_to_the_reference_browsers_samples() {
    let (rate, channels, wav) = decode_all(TONE_WAV, 1 << 24).unwrap();
    assert_eq!((rate, channels, wav.len()), (48_000, 2, 96_000));
    let (left, right, at100) = tone(&wav);
    assert!(
        (left - 0.49997).abs() < 1e-4 && right == 0.0,
        "{left} {right}"
    );
    // The reference: -0.24997.
    assert!((at100 + 0.24997).abs() < 1e-4, "{at100}");
}

#[test]
fn what_is_not_media_is_an_error_not_a_panic() {
    for bytes in [
        &b""[..],
        b"not media at all",
        &[0u8; 4096],
        &CLIP_WEBM[..200],
        &TONE_WAV[..30],
    ] {
        let result = Demuxer::open(Box::new(Bytes::new(bytes.to_vec())), &Hint::default());
        if let Ok(mut demuxer) = result {
            while let Ok(Some(_)) = demuxer.next_packet() {}
        }
        assert!(decode_all(bytes, 1 << 20).is_err());
    }
    // A decoded bound is kept.
    assert_eq!(
        decode_all(TONE_WAV, 1000),
        Err(Error::TooLarge("the decoded sound".to_owned()))
    );
}

#[test]
fn damaged_av1_packets_fail_or_decode_but_never_panic() {
    let mut demuxer = open(CLIP_VIDEO);
    let track = demuxer.first_picture().unwrap().clone();
    let mut decoder = PictureDecoder::new(&track).unwrap();
    let mut n = 0u32;
    while let Some(mut packet) = demuxer.next_packet().unwrap() {
        n += 1;
        for (i, b) in packet.data.iter_mut().enumerate() {
            if (i as u32 + n).is_multiple_of(7) {
                *b ^= 0x5A;
            }
        }
        let result = decoder.decode(&packet);
        assert_ne!(result.as_ref().err(), Some(&Error::Panicked));
    }
}

#[test]
fn can_play_type_answers_as_the_reference_for_what_both_play() {
    use CanPlay::*;
    for (text, want) in [
        ("video/webm", Maybe),
        ("video/webm; codecs=\"av01.0.04M.08, opus\"", Probably),
        ("video/webm; codecs=\"vp9, opus\"", No),
        ("video/webm; codecs=\"vp8, vorbis\"", No),
        ("video/mp4", Maybe),
        ("video/mp4; codecs=\"av01.0.04M.08, opus\"", Probably),
        ("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"", No),
        ("video/mp4; codecs=\"flac\"", Probably),
        ("audio/ogg", Maybe),
        ("audio/ogg; codecs=\"opus\"", Probably),
        ("audio/ogg; codecs=\"vorbis\"", Probably),
        ("audio/ogg; codecs=\"flac\"", Probably),
        ("audio/mpeg", Probably),
        ("audio/mp3", Probably),
        ("audio/wav", Maybe),
        ("audio/wav; codecs=\"1\"", Probably),
        ("audio/wave", No),
        ("audio/x-wav", Maybe),
        ("audio/flac", Probably),
        ("audio/x-flac", No),
        ("audio/aac", No),
        ("audio/mp4", Maybe),
        ("audio/webm", Maybe),
        ("audio/webm; codecs=\"opus\"", Probably),
        ("video/ogg", Maybe),
        ("video/ogg; codecs=\"theora\"", No),
        ("application/ogg", Maybe),
        ("video/x-matroska", Maybe),
        ("audio/x-matroska", Maybe),
        ("video/quicktime", No),
        ("text/plain", No),
        ("", No),
        ("video/webm; codecs=\"bogus\"", No),
        ("audio/opus", No),
        ("audio/mpeg; codecs=\"mp3\"", Probably),
        ("VIDEO/WEBM; CODECS=\"OPUS\"", Probably),
    ] {
        assert_eq!(can_play_type(text, false), want, "{text}");
        if !text.contains("avc1") {
            assert_eq!(can_play_type(text, true), want, "{text}");
        }
    }
}

#[test]
fn h264_and_aac_are_said_to_play_where_windows_decodes_them() {
    use CanPlay::*;
    for (codecs, video, audio) in [
        ("avc1.42E01E, mp4a.40.2", Probably, No),
        // What YouTube asks of.
        ("avc1.42001E, mp4a.40.2", Probably, No),
        ("avc1.4D401F", Probably, No),
        ("AVC1.640034", Probably, No),
        ("avc3.64001f", Probably, No),
        ("avc1", Maybe, No),
        ("avc1, mp4a.40.2", Maybe, No),
        ("mp4a.40.2", Probably, Probably),
        ("mp4a.40.5", Probably, Probably),
        ("mp4a.40.29", Probably, Probably),
        ("mp4a.67", Probably, Probably),
        ("mp4a.40", Maybe, Maybe),
        ("mp4a.69", Probably, Probably),
        ("avc1.42E01E, av01.0.04M.08", Probably, No),
        // High 10, High 4:2:2 and Extended; a level past 5.2; none at all.
        ("avc1.6E001F", No, No),
        ("avc1.7A001F", No, No),
        ("avc1.58001F", No, No),
        ("avc1.64003C", No, No),
        ("avc1.640000", No, No),
        ("avc1.64001", No, No),
        ("avc1.64001F0", No, No),
        ("avc1.zz001F", No, No),
        ("avc1.6\u{e9}01F", No, No),
        ("avc1.", No, No),
        // Main and scalable AAC, and xHE-AAC.
        ("mp4a.40.1", No, No),
        ("mp4a.40.3", No, No),
        ("mp4a.40.42", No, No),
        ("avc1.42E01E, vp9", No, No),
        ("hvc1.1.6.L93.B0", No, No),
    ] {
        for (kind, want) in [("video/mp4", video), ("audio/mp4", audio)] {
            let text = format!("{kind}; codecs=\"{codecs}\"");
            assert_eq!(can_play_type(&text, true), want, "{text}");
            if !codecs.starts_with("mp4a.69") {
                assert_eq!(can_play_type(&text, false), No, "{text}");
            }
        }
        for kind in ["video/webm", "audio/ogg", "audio/mpeg"] {
            let text = format!("{kind}; codecs=\"{codecs}\"");
            let without = can_play_type(&text, false);
            assert_eq!(can_play_type(&text, true), without, "{text}");
        }
    }
}

#[test]
fn resampling_keeps_a_tone_and_gives_the_frames_the_ratio_says() {
    let sine: Vec<f32> = (0..48_000)
        .flat_map(|i| {
            let s = 0.5 * (2.0 * std::f64::consts::PI * 440.0 * f64::from(i) / 48_000.0).sin();
            [s as f32, 0.0]
        })
        .collect();
    let out = resample(&sine, 2, 48_000, 44_100);
    assert_eq!(out.len(), 44_100 * 2);
    for i in (1_000..43_000).step_by(997) {
        let want = 0.5 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 44_100.0).sin();
        assert!(
            (f64::from(out[i * 2]) - want).abs() < 0.002,
            "{i}: {} {want}",
            out[i * 2]
        );
        assert!(out[i * 2 + 1].abs() < 1e-6);
    }
    // Fed in pieces, the same.
    let mut r = Resampler::new(48_000.0, 44_100.0, 2);
    let mut pieces = Vec::new();
    for chunk in sine.chunks(2 * 333) {
        pieces.extend(r.process(chunk));
    }
    pieces.extend(r.flush());
    assert_eq!(&pieces[..out.len()], &out[..]);
}

#[test]
fn units_that_made_rav1d_panic_fail_or_decode_but_never_panic() {
    // M40's fuzzing: with one frame context, rav1d 1.1.0 unwrapped a frame
    // header its error cleanup had dropped (the first three); a Golomb
    // code of 32 zeros took one from nothing, which dav1d's unsigned
    // arithmetic wraps (the fourth, step 10); a motion vector's residual
    // took its 16-bit component past its range, which dav1d's C wraps
    // (the fifth, CI's nightly fuzzing); a T.35 block with nothing in it
    // took its payload's length below zero (the sixth, the same). The fuzz
    // target's format: each unit a little-endian 16-bit length and its
    // bytes.
    for input in [
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-cleanup-1")[..],
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-cleanup-2")[..],
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-cleanup-3")[..],
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-golomb")[..],
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-mv-residual")[..],
        &include_bytes!("../../../fuzz/seeds/av1_decode/rav1d-t35")[..],
    ] {
        let mut decoder = PictureDecoder::av1().unwrap();
        let mut rest = input;
        let mut timestamp = 0;
        while rest.len() >= 2 {
            let len = usize::from(u16::from_le_bytes([rest[0], rest[1]])).min(rest.len() - 2);
            timestamp += 1;
            let result = decoder.decode_bytes(&rest[2..2 + len], timestamp);
            assert_ne!(result.err(), Some(Error::Panicked));
            rest = &rest[2 + len..];
        }
        assert_ne!(decoder.drain().err(), Some(Error::Panicked));
    }
}

#[test]
fn a_sound_its_container_says_is_too_long_is_refused_before_decoding() {
    // WPT's decodeAudioData-oversized-resample, whose FLAC says it holds
    // 44,759,405 samples at 8 kHz: here a WAV whose data chunk says so
    // and holds 64 bytes of them. Refused by its length, not decoded to
    // find it.
    let wav = |said: u32| {
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + said * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for field in [16u32, 1 | 1 << 16, 8_000, 16_000, 2 | 16 << 16] {
            wav.extend_from_slice(&field.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(said * 2).to_le_bytes());
        wav.extend_from_slice(&[0; 64]);
        wav
    };
    let total: u32 = 683 * 65_535;
    let seen = std::cell::Cell::new(0usize);
    let fits = |rate: u32, samples: usize| {
        seen.set(seen.get().max(samples));
        rate == 8_000 && samples < 1 << 20
    };
    let error = decode_all_within(&wav(total), &fits).unwrap_err();
    assert_eq!(error, Error::TooLarge("the decoded sound".to_owned()));
    assert_eq!(seen.get(), total as usize);
    // One that says the 32 samples it holds decodes.
    let (_, _, samples) = decode_all_within(&wav(32), &fits).unwrap();
    assert_eq!(samples.len(), 32);
    // What is decoded is held to it too, whatever the container said.
    let said_alone = |_, samples: usize| samples == total as usize || samples <= 16;
    let error = decode_all_within(&wav(total), &said_alone).unwrap_err();
    assert_eq!(error, Error::TooLarge("the decoded sound".to_owned()));
}

#[test]
fn a_sound_nothing_decodes_of_ends_and_one_not_waited_for_too() {
    let asked = std::cell::Cell::new(0);
    let fits = |most: usize| {
        asked.set(0);
        let asked = &asked;
        move |_: u32, _: usize| {
            asked.set(asked.get() + 1);
            asked.get() <= most
        }
    };
    let barren = decode_all_within(SHARED, &fits(usize::MAX));
    assert_eq!(barren, Err(Error::Malformed("no sound decoded".to_owned())));
    // Once for what the container says, then for each.
    assert_eq!(asked.get(), MAX_BARREN_PACKETS + 1);
    let ended = decode_all_within(SHARED, &fits(10));
    assert_eq!(ended, Err(Error::TooLarge("the decoded sound".to_owned())));
    assert_eq!(asked.get(), 11);
}

#[test]
fn a_sound_decoder_gives_finite_samples_whatever_the_bytes() {
    // CI 47854655870: the fuzz target found samples that were no finite
    // numbers, which the mixer and `decodeAudioData()` would have taken.
    let mut demuxer = Demuxer::open(
        Box::new(Bytes::new(NONFINITE_SOUND.to_vec())),
        &Hint::default(),
    )
    .unwrap();
    let tracks = demuxer.tracks().to_vec();
    let mut sounds: Vec<(u32, SoundDecoder)> = tracks
        .iter()
        .filter(|t| t.is_sound() && t.decodable())
        .filter_map(|t| SoundDecoder::new(t).ok().map(|d| (t.id, d)))
        .collect();
    assert!(!sounds.is_empty(), "its sound track decodes");
    let mut decoded = 0;
    while let Ok(Some(packet)) = demuxer.next_packet() {
        for (id, decoder) in &mut sounds {
            if *id == packet.track
                && let Ok(sound) = decoder.decode(&packet)
            {
                decoded += sound.samples.len();
                assert!(sound.samples.iter().all(|s| s.is_finite()));
            }
        }
    }
    assert!(decoded > 0, "some sound came of it");
    if let Ok((_, _, samples)) = decode_all(NONFINITE_SOUND, 1 << 24) {
        assert!(samples.iter().all(|s| s.is_finite()));
    }
}

/// The published crate wrote a log file for each packet it decoded; ours
/// has that taken out (vendor/README.md), and nothing of it may reach
/// the system again, a new release's copy included.
#[test]
fn the_vendored_opus_decoder_reaches_no_file_and_no_system() {
    fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/opus-decoder/src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 20, "{} files", files.len());
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for word in ["fs", "env", "net", "process", "os", "io", "thread"] {
                let used = line.contains(&format!("std::{word}"));
                assert!(!used, "{}:{}: {line}", file.display(), i + 1);
            }
            for word in [
                "std::{",
                "env!(",
                "/Users/",
                ".log\"",
                "extern \"",
                "print!(",
                "println!(",
            ] {
                assert!(!line.contains(word), "{}:{}: {line}", file.display(), i + 1);
            }
        }
    }
}

/// The vendored Opus decoder's transform, ours (vendor/README.md).
#[path = "../../../vendor/opus-decoder/src/celt/kiss_fft.rs"]
#[allow(dead_code, warnings, clippy::all)]
mod opus_fft;

/// The published crate's transform: every term summed, its angles by the
/// 32-bit pi.
fn published_fft(input: &[f32], output: &mut [f32], n: usize) {
    for k in 0..n {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for j in 0..n {
            let pi = f64::from(std::f32::consts::PI);
            let (sin, cos) = (-2.0 * pi * k as f64 * j as f64 / n as f64).sin_cos();
            let (a, b) = (f64::from(input[2 * j]), f64::from(input[2 * j + 1]));
            re += a * cos - b * sin;
            im += a * sin + b * cos;
        }
        (output[2 * k], output[2 * k + 1]) = (re as f32, im as f32);
    }
}

/// How far `got` is from `want`, in decibels below `want`'s own power.
fn below(got: &[f32], want: &[f32]) -> f64 {
    let power = |v: f64| v * v;
    let error: f64 = got
        .iter()
        .zip(want)
        .map(|(a, b)| power(f64::from(a - b)))
        .sum();
    let signal: f64 = want.iter().map(|b| power(f64::from(*b))).sum();
    if error == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (signal / error).log10()
    }
}

/// A short block's size and the long blocks' (60 to 480 values): next to
/// the exact sum the error is that of rounding to 32 bits, and what lies
/// between ours and the published one is the latter's coarser pi.
#[test]
fn the_opus_transform_is_the_sum_it_stands_for() {
    let mut seed = 1u32;
    for n in [60usize, 120, 240, 480] {
        for turn in 0..40 {
            let input: Vec<f32> = (0..2 * n)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = (seed as f32 / u32::MAX as f32 - 0.5) * 65_536.0;
                    // Noise, then one value alone, then a few low bands.
                    match turn % 3 {
                        0 => noise,
                        1 => f32::from(u8::from(i == turn * 2 % (2 * n))) * 32_768.0,
                        _ => noise / (1 + i * i) as f32,
                    }
                })
                .collect();
            let mut exact = vec![0.0f32; 2 * n];
            for k in 0..n {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for j in 0..n {
                    let turn = (k * j % n) as f64 / n as f64;
                    let (sin, cos) = (-2.0 * std::f64::consts::PI * turn).sin_cos();
                    let (a, b) = (f64::from(input[2 * j]), f64::from(input[2 * j + 1]));
                    re += a * cos - b * sin;
                    im += a * sin + b * cos;
                }
                (exact[2 * k], exact[2 * k + 1]) = (re as f32, im as f32);
            }
            let (mut ours, mut published) = (vec![0.0f32; 2 * n], vec![0.0f32; 2 * n]);
            opus_fft::flat_fft_forward(&input, &mut ours, n);
            published_fft(&input, &mut published, n);
            let (to_sum, to_published) = (below(&ours, &exact), below(&ours, &published));
            assert!(to_sum >= 130.0, "{n}, input {turn}: {to_sum:.1} dB below");
            assert!(
                to_published >= 85.0,
                "{n}, input {turn}: {to_published:.1} dB below"
            );
        }
    }
}

/// `packets` decoded to `channels`: the samples, and their FNV-1a. Each
/// packet is a length, its final range and itself.
fn opus_samples(packets: &[u8], channels: usize) -> (usize, u64) {
    let mut rest = packets;
    let mut decoder = opus_decoder::OpusDecoder::new(48_000, channels).unwrap();
    let mut frame = vec![0; decoder.max_frame_size_per_channel() * channels];
    let (mut samples, mut hash) = (0, 0xcbf2_9ce4_8422_2325_u64);
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let (range, after) = after.split_first_chunk::<4>().unwrap();
        let (packet, after) = after.split_at(u32::from_be_bytes(*length) as usize);
        rest = after;
        let decoded = decoder.decode(packet, &mut frame, false).unwrap() * channels;
        assert_eq!(decoder.final_range(), u32::from_be_bytes(*range));
        samples += decoded;
        for byte in frame[..decoded].iter().flat_map(|s| s.to_le_bytes()) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    (samples, hash)
}

/// Speech whose packets change between mono and stereo.
const MONO_AND_STEREO: &[u8] = include_bytes!("../fixtures/mono-and-stereo.opus-packets");

/// Speech decoded to one channel is the packets' middle channel, whether
/// or not they hold a side, and goes on through each change between the
/// two: the same samples as the reference decoder's.
#[test]
fn opus_speech_in_one_channel_is_the_references_through_mono_and_stereo() {
    let decoded = opus_samples(MONO_AND_STEREO, 1);
    assert_eq!(decoded, (57_600, 0x0bb5_c740_d382_e48d));
}

/// In two channels too: the side begins afresh where stereo packets do,
/// and the right channel's filter goes on for a frame where they end.
#[test]
fn opus_speech_in_two_channels_is_the_references_through_mono_and_stereo() {
    let decoded = opus_samples(MONO_AND_STEREO, 2);
    assert_eq!(decoded, (115_200, 0x24cd_e316_4187_629f));
}
