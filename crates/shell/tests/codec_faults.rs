//! What becomes of a page whose decoder process ends or hangs in the
//! middle of a video (docs/design/video.md), with the real process and the
//! system's decoders, in a build whose decoder fails where it is told.

#![forbid(unsafe_code)]
#![cfg(windows)]

use std::process::Command;

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// What the check says of two videos in a page, the decoder failing as
/// `fault` at the thirtieth picture of the second, and what went to the
/// log.
fn plays(fault: &str) -> (String, String) {
    let (passed, said, log) = check("codec-page", fault);
    assert!(passed, "{fault}: {said}{log}");
    (said, log)
}

/// Whether `check` passed with two clips, and what it said and logged.
fn check(check: &str, fault: &str) -> (bool, String, String) {
    let clip = |path: &str| format!("{}/../engine/tests/{path}", env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(BROWSER)
        .args(["--check-processes", check, "--fault", fault, "30"])
        .args([
            clip("khronos/resources/red-green.mp4"),
            clip("wpt/media/A4.mp4"),
        ])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let complained = String::from_utf8_lossy(&out.stderr).into_owned();
    println!("{fault}: {said}{complained}");
    (out.status.success(), said, complained)
}

#[test]
fn a_fault_in_one_video_leaves_the_page_and_the_other_playing() {
    for (fault, why) in [
        ("exit", "it ended by itself"),
        ("fault", "it ended by itself"),
        ("hang", "no answer and no work, "),
        ("spin", "at work without an answer, "),
    ] {
        let (said, log) = plays(fault);
        for decoder in [1, 2] {
            let why = format!("silver-browser: decoder {decoder} is gone: {why}");
            assert!(log.contains(&why), "{fault}: {log}");
            // The call it is in is named before it is ended.
            let named = log.lines().any(|line| {
                line.starts_with(&format!("decoder {decoder}: H264 "))
                    && line.ends_with("given a packet is not back after 5s")
            });
            assert!(named || fault != "spin", "{fault}: {log}");
        }
        for line in [
            "canPlayType: probably",
            "video 0: ended at 5.0 s",
            "video 1: error 3",
            "once more: first picture",
            "the page's renderers: 1",
        ] {
            assert!(said.contains(line), "{fault}: {line}: {said}");
        }
        // The first, the one the video is tried in, and one after.
        assert_eq!(said.matches("a decoder starts").count(), 3, "{said}");
        assert!(!said.contains("back from"), "{said}");
    }
}

/// The check without a page fails at a call of the decoders' that never
/// comes back, or late, and names it.
#[test]
fn a_call_that_hangs_or_is_late_fails_the_check_by_its_name() {
    for (fault, named, why) in [
        (
            "spin",
            "H264 3 given a packet is not back after 5s",
            "the decoder says nothing",
        ),
        (
            "slow",
            "s, H264 3 given a packet: 5",
            "a call of the decoders' took too long",
        ),
    ] {
        let (passed, said, log) = check("codec", fault);
        assert!(!passed, "{fault}: {said}{log}");
        assert!(log.contains(named) && log.contains(why), "{fault}: {log}");
        // Each of the calls before it, by its name too.
        assert!(log.contains("H264 1 told its end: "), "{fault}: {log}");
    }
}
