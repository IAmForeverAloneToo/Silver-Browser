//! The renderers' sound in the browser (M40 step 4): a renderer's blocks
//! reach the output through the service, made safe to play, and the
//! renderer hears what was played; a block no renderer may send kills
//! it.

use std::sync::Arc;

use super::AudioService;
use super::network::{FrameGrant, Grants, Standing};
use super::process::Serve;
use crate::audio_output::MAX_AUDIO_BLOCK_FRAMES;
use crate::ipc::{Bytes, Sender, ToBrowser, ToRenderer, pipe, read_message};
use crate::renderer::BrowserSink;
use crate::renderer::link::Link;
use crate::testing::Capture;
use crate::{AudioOutput, AudioSink};

/// An output whose every source is one capture.
struct Captured(Arc<Capture>);

impl AudioOutput for Captured {
    fn source(&self) -> Arc<dyn AudioSink> {
        self.0.clone()
    }
}

#[test]
fn a_renderers_sound_reaches_the_output_and_it_hears_what_was_played() {
    let capture = Arc::new(Capture::default());
    let service = AudioService::new(Arc::new(Captured(capture.clone())), Grants::new());
    let (to_browser, mut from_renderer) = pipe();
    let link = Link::new(Sender::new(to_browser));
    let sink = BrowserSink(link.clone());
    sink.write(&[0.5, -0.5, 2.0, f32::NAN, -3.0, 0.25]);
    let message: ToBrowser = read_message(&mut from_renderer).unwrap().unwrap();
    let (to_renderer, mut from_browser) = pipe();
    let reply = Sender::new(to_renderer);
    assert!(service.serve(7, message, &reply).unwrap().is_none());
    assert_eq!(
        *capture.samples.lock().unwrap(),
        [0.5, -0.5, 1.0, 0.0, -1.0, 0.25]
    );
    let played: ToRenderer = read_message(&mut from_browser).unwrap().unwrap();
    assert!(
        matches!(played, ToRenderer::AudioPlayed { frames: 3 }),
        "{played:?}"
    );
    assert!(link.route(played).unwrap().is_none());
    assert_eq!(sink.played(), 3);
    // An empty block asks, and is answered.
    sink.write(&[]);
    let ask: ToBrowser = read_message(&mut from_renderer).unwrap().unwrap();
    assert!(service.serve(7, ask, &reply).unwrap().is_none());
    let again: ToRenderer = read_message(&mut from_browser).unwrap().unwrap();
    assert!(
        matches!(again, ToRenderer::AudioPlayed { frames: 3 }),
        "{again:?}"
    );
}

#[test]
fn a_block_no_renderer_may_send_is_refused() {
    let service = AudioService::new(Arc::new(Captured(Arc::default())), Grants::new());
    let (to_renderer, _from_browser) = pipe();
    let reply = Sender::new(to_renderer);
    let block = |bytes: usize| ToBrowser::Audio {
        samples: Bytes(vec![0; bytes]),
    };
    // Half a frame.
    assert!(service.serve(1, block(12), &reply).is_err());
    // Longer than a block may be.
    assert!(
        service
            .serve(1, block((MAX_AUDIO_BLOCK_FRAMES + 1) * 8), &reply)
            .is_err()
    );
    assert!(
        service
            .serve(1, block(MAX_AUDIO_BLOCK_FRAMES * 8), &reply)
            .unwrap()
            .is_none()
    );
    // Not the service's.
    let other = ToBrowser::CancelFetch { id: 1 };
    assert!(matches!(
        service.serve(1, other, &reply).unwrap(),
        Some(ToBrowser::CancelFetch { .. })
    ));
}

/// A renderer's sink, the browser's service and the way between them.
struct Way {
    sink: BrowserSink,
    link: Arc<Link>,
    from_renderer: Box<dyn std::io::Read>,
    reply: Sender<ToRenderer>,
    from_browser: Box<dyn std::io::Read>,
}

impl Way {
    fn new() -> Way {
        let (to_browser, from_renderer) = pipe();
        let (to_renderer, from_browser) = pipe();
        let link = Link::new(Sender::new(to_browser));
        Way {
            sink: BrowserSink(link.clone()),
            link,
            from_renderer: Box::new(from_renderer),
            reply: Sender::new(to_renderer),
            from_browser: Box::new(from_browser),
        }
    }

    /// Sends `frames` frames as renderer `number`; how many it heard were
    /// played of all it sent.
    fn send(&mut self, service: &AudioService, number: u32, frames: usize) -> u64 {
        self.sink.write(&vec![0.25; frames * 2]);
        let block: ToBrowser = read_message(&mut self.from_renderer).unwrap().unwrap();
        assert!(service.serve(number, block, &self.reply).unwrap().is_none());
        // What ends the answers, if there is none.
        let end = ToRenderer::AudioPlayed { frames: u64::MAX };
        self.reply.send(&end).unwrap();
        loop {
            let told: ToRenderer = read_message(&mut self.from_browser).unwrap().unwrap();
            if matches!(told, ToRenderer::AudioPlayed { frames: u64::MAX }) {
                return self.sink.played();
            }
            assert!(self.link.route(told).unwrap().is_none());
        }
    }
}

/// An output whose every source is a new one that plays at once, let go
/// as soon as another renderer writes.
#[derive(Default)]
struct Each(std::sync::Mutex<Vec<Arc<Capture>>>);

impl AudioOutput for Each {
    fn source(&self) -> Arc<dyn AudioSink> {
        let source = Arc::new(Capture::default());
        self.0.lock().unwrap().push(source.clone());
        source
    }

    fn idle(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

/// `renderers`, each with a frame 7.
fn granted(renderers: std::ops::RangeInclusive<u32>) -> (Arc<Grants>, FrameGrant) {
    let page = crate::Url::parse("http://a.test/").unwrap();
    let grant = FrameGrant {
        top: page.origin(),
        cross_site: false,
    };
    let grants = Grants::new();
    for renderer in renderers {
        grants.grant_frame(renderer, 7, grant.clone());
    }
    (grants, grant)
}

#[test]
fn what_a_renderer_wrote_while_all_its_frames_went_is_unheard_and_counts() {
    for standing in [Standing::Leaving, Standing::Over] {
        let (grants, grant) = granted(1..=1);
        let output = Arc::new(Each::default());
        let service = AudioService::new(output.clone(), grants.clone());
        let mut way = Way::new();
        assert_eq!(way.send(&service, 1, 1440), 1440);
        grants.stand(1, &[7], standing);
        assert_eq!(way.send(&service, 1, 480), 1920);
        grants.grant_frame(1, 7, grant);
        assert_eq!(way.send(&service, 1, 1440), 3360);
        // Given to the output all the same, which plays it at its pace.
        let sources = output.0.lock().unwrap();
        assert_eq!(sources.len(), 1);
        let heard = sources[0].samples.lock().unwrap();
        let loud: Vec<bool> = heard.chunks(960).map(|part| part != [0.0; 960]).collect();
        assert_eq!(loud, [true, true, true, false, true, true, true]);
    }
}

#[test]
fn a_renderers_count_goes_on_though_its_source_was_let_go() {
    let (grants, _) = granted(1..=2);
    let output = Arc::new(Each::default());
    let service = AudioService::new(output.clone(), grants.clone());
    let (mut one, mut other) = (Way::new(), Way::new());
    for turn in 1..=3 {
        assert_eq!(one.send(&service, 1, 1440), turn * 1440);
        // Of its own sound alone.
        assert_eq!(other.send(&service, 2, 480), turn * 480);
    }
    assert_eq!(output.0.lock().unwrap().len(), 6);
    // Nothing is kept of one that has gone.
    grants.forget(1);
    assert_eq!(other.send(&service, 2, 480), 4 * 480);
    assert_eq!(service.kept(), 1);
}

/// An output that plays nothing of what it is given, let go of as [`Each`].
struct Still;

impl AudioSink for Still {
    fn write(&self, _: &[f32]) {}

    fn played(&self) -> u64 {
        0
    }
}

impl AudioOutput for Still {
    fn source(&self) -> Arc<dyn AudioSink> {
        Arc::new(Still)
    }

    fn idle(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

#[test]
fn what_a_source_let_go_had_still_to_play_counts() {
    // As after the machine slept: the source is let go with sound queued.
    let (grants, _) = granted(1..=2);
    let service = AudioService::new(Arc::new(Still), grants);
    let (mut one, mut other) = (Way::new(), Way::new());
    for turn in 1..=3 {
        assert_eq!(one.send(&service, 1, 1440), (turn - 1) * 1440);
        other.send(&service, 2, 480);
        assert_eq!(one.send(&service, 1, 0), turn * 1440);
    }
}
