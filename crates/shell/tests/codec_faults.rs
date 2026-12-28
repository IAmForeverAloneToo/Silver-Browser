//! What becomes of a page whose decoder process ends or hangs in the
//! middle of a video (docs/design/video.md), with the real process and the
//! system's decoders, in a build whose decoder fails where it is told.

#![forbid(unsafe_code)]
#![cfg(windows)]

use std::process::Command;

const BROWSER: &str = env!("CARGO_BIN_EXE_silver-browser");

/// What the check says of two videos in a page, the decoder failing as
/// `fault` at the thirtieth picture of the second.
fn plays(fault: &str) -> String {
    let clip = |path: &str| format!("{}/../engine/tests/{path}", env!("CARGO_MANIFEST_DIR"));
    let out = Command::new(BROWSER)
        .args(["--check-processes", "codec-page", "--fault", fault, "30"])
        .args([
            clip("khronos/resources/red-green.mp4"),
            clip("wpt/media/A4.mp4"),
        ])
        .output()
        .expect("the check ran");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let complained = String::from_utf8_lossy(&out.stderr);
    println!("{fault}: {said}{complained}");
    assert!(out.status.success(), "{fault}: {said}{complained}");
    said
}

#[test]
fn a_fault_in_one_video_leaves_the_page_and_the_other_playing() {
    for fault in ["exit", "fault", "hang", "spin"] {
        let said = plays(fault);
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
