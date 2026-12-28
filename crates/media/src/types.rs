//! `canPlayType()` (HTML 4.8.11.3): what a MIME type and its `codecs`
//! say this crate plays. The answers are the reference browser's for what
//! both play (probe p1), and `""` for VP8, VP9 and Theora; H.264 and AAC
//! are Windows' decoders' to play, where there are any.

/// `canPlayType()`'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanPlay {
    No,
    Maybe,
    Probably,
}

impl CanPlay {
    pub fn as_str(self) -> &'static str {
        match self {
            CanPlay::No => "",
            CanPlay::Maybe => "maybe",
            CanPlay::Probably => "probably",
        }
    }
}

/// The containers, and the codecs each carries here.
fn container(essence: &str) -> Option<(&'static [&'static str], bool)> {
    // (codecs, whether the type alone is certain)
    const WEBM_VIDEO: &[&str] = &["opus", "vorbis", "av01"];
    const WEBM_AUDIO: &[&str] = &["opus", "vorbis"];
    const MP4_VIDEO: &[&str] = &["opus", "flac", "mp3", "mp4a.69", "mp4a.6b", "av01"];
    const MP4_AUDIO: &[&str] = &["opus", "flac", "mp3", "mp4a.69", "mp4a.6b"];
    const OGG: &[&str] = &["opus", "vorbis", "flac"];
    const WAV: &[&str] = &["1"];
    const MP3: &[&str] = &["mp3"];
    const FLAC: &[&str] = &["flac"];
    Some(match essence {
        "video/webm" | "video/x-matroska" => (WEBM_VIDEO, false),
        "audio/webm" | "audio/x-matroska" => (WEBM_AUDIO, false),
        "video/mp4" => (MP4_VIDEO, false),
        "audio/mp4" => (MP4_AUDIO, false),
        "audio/ogg" | "application/ogg" | "video/ogg" => (OGG, false),
        "audio/wav" | "audio/x-wav" => (WAV, false),
        "audio/mpeg" | "audio/mp3" => (MP3, true),
        "audio/flac" => (FLAC, true),
        _ => return None,
    })
}

/// Whether `codec`, as a `codecs` parameter names it, is one of `known`:
/// AV1 by its `av01.P.LLT.DD` prefix (a profile of 0, 1 or 2, any level
/// and depth), the others whole, case aside.
fn codec_known(codec: &str, known: &[&str]) -> bool {
    let codec = codec.trim().to_ascii_lowercase();
    known.iter().any(|k| {
        if *k == "av01" {
            let mut parts = codec.split('.');
            parts.next() == Some("av01")
                && parts.next().is_some_and(|p| matches!(p, "0" | "1" | "2"))
                && parts.next().is_some_and(|l| l.len() == 3)
                && parts
                    .next()
                    .is_some_and(|d| matches!(d, "08" | "10" | "12"))
        } else {
            codec == *k
        }
    })
}

/// What an H.264 or AAC codec string says of its being played by Windows'
/// decoders: none for one of another codec.
///
/// H.264: the Baseline, Main and High profiles, to level 5.2; AAC: LC,
/// with SBR and with PS. A name that leaves its profile out may be any.
fn coded(codec: &str) -> Option<CanPlay> {
    let codec = codec.trim().to_ascii_lowercase();
    let (name, rest) = match codec.split_once('.') {
        Some((name, rest)) => (name, Some(rest)),
        None => (codec.as_str(), None),
    };
    match (name, rest) {
        ("avc1" | "avc3" | "mp4a", None) | ("mp4a", Some("40")) => Some(CanPlay::Maybe),
        ("avc1" | "avc3", Some(profile)) => {
            let byte = |at| {
                let two = profile.get(at..at + 2)?;
                u8::from_str_radix(two, 16).ok()
            };
            let known = profile.len() == 6
                && matches!(byte(0), Some(66 | 77 | 100))
                && byte(2).is_some()
                && matches!(byte(4), Some(9..=52));
            Some(if known {
                CanPlay::Probably
            } else {
                CanPlay::No
            })
        }
        ("mp4a", Some("40.2" | "40.02" | "40.5" | "40.05" | "40.29" | "67")) => {
            Some(CanPlay::Probably)
        }
        _ => None,
    }
}

/// Whether an MP4 of type `essence` may carry `codec`: no picture in one
/// said to be of sound.
fn carries(essence: &str, codec: &str) -> bool {
    match essence {
        "video/mp4" => true,
        "audio/mp4" => codec.trim().to_ascii_lowercase().starts_with("mp4a"),
        _ => false,
    }
}

/// `canPlayType(type)`; `system` says whether Windows' decoders play
/// H.264 and AAC for us.
pub fn can_play_type(text: &str, system: bool) -> CanPlay {
    let mut parts = text.split(';');
    let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let Some((known, certain)) = container(&essence) else {
        return CanPlay::No;
    };
    let mut codecs = None;
    for param in parts {
        let Some((name, value)) = param.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("codecs") {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            codecs = Some(value.to_owned());
        }
    }
    match codecs {
        None => {
            if certain {
                CanPlay::Probably
            } else {
                CanPlay::Maybe
            }
        }
        Some(list) => {
            let all = list.split(',').filter(|c| !c.trim().is_empty());
            // The least sure of them; `None` while there is none.
            let mut least = None;
            for codec in all {
                let coded = if system && carries(&essence, codec) {
                    coded(codec)
                } else {
                    None
                };
                let one = match coded {
                    Some(one) => one,
                    None if codec_known(codec, known) => CanPlay::Probably,
                    None => CanPlay::No,
                };
                match one {
                    CanPlay::No => return CanPlay::No,
                    CanPlay::Maybe => least = Some(CanPlay::Maybe),
                    CanPlay::Probably => least = least.or(Some(CanPlay::Probably)),
                }
            }
            least.unwrap_or(CanPlay::Maybe)
        }
    }
}
