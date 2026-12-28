use std::time::Duration;

use super::relay::*;
use super::streams::MAX_UNTAKEN_BYTES;
use super::wire::*;
use crate::ipc::Bytes;

const SITE: &str = "https://a.test";
const OTHER: &str = "https://b.test";
const SECOND: Duration = Duration::from_secs(1);

fn open(stream: u32) -> ToCodec {
    ToCodec::Open {
        stream,
        codec: Codec::H264,
        setup: Bytes(vec![1]),
    }
}

fn packet(stream: u32, bytes: usize) -> ToCodec {
    ToCodec::Packet {
        stream,
        time: 0,
        key: true,
        data: Bytes(vec![0; bytes]),
    }
}

const READY: FromCodec = FromCodec::Ready {
    version: CODEC_VERSION,
};

/// A relay with a clock of its own.
#[derive(Default)]
struct Rig {
    relay: Relay,
    now: Duration,
    seen: Seen,
}

impl Rig {
    fn ask(&mut self, from: (u32, u64, &str), message: ToCodec) -> Vec<Act> {
        self.relay
            .asked(self.now, from, message)
            .expect("no breach")
    }

    /// The process started for what `acts` ask, ready.
    fn begin(&mut self, acts: &[Act]) -> u32 {
        let [Act::Start { process }] = acts else {
            panic!("no process asked for: {acts:?}");
        };
        assert_eq!(self.relay.started(self.now, *process, Ok(())), []);
        self.relay.said(self.now, *process, READY);
        *process
    }

    /// Renderer `from` opens stream `stream`, its process with it.
    fn plays(&mut self, from: (u32, u64, &str), stream: u32) -> u32 {
        let acts = self.ask(from, open(stream));
        let process = self.begin(&acts);
        self.says(process, FromCodec::Opened { stream });
        process
    }

    fn says(&mut self, process: u32, message: FromCodec) -> Vec<Act> {
        self.relay.said(self.now, process, message)
    }

    /// `seconds` go by, a look each.
    fn wait(&mut self, seconds: u32) -> Vec<Act> {
        let mut acts = Vec::new();
        for _ in 0..seconds {
            self.now += SECOND;
            let seen = self.seen;
            acts.extend(self.relay.look(self.now, Some(SECOND), |_| seen));
        }
        acts
    }

    /// Renderer `from`'s next stream has its process end at once; false
    /// if it is refused one.
    fn dies(&mut self, from: (u32, u64, &str), stream: u32) -> bool {
        let acts = self.ask(from, open(stream));
        if let [Act::Ended { why, .. }] = acts[..] {
            assert_eq!(why, CodecEnd::Refused);
            return false;
        }
        let process = self.begin(&acts);
        let renderer = from.0;
        assert_eq!(
            self.relay.ended(self.now, process),
            [died(renderer, stream)]
        );
        true
    }
}

fn died(renderer: u32, last: u32) -> Act {
    let why = CodecEnd::Died;
    Act::Ended {
        renderer,
        last,
        why,
    }
}

#[test]
fn a_process_starts_with_the_first_stream_and_each_hears_its_own() {
    let mut rig = Rig::default();
    let acts = rig.ask((1, 1, SITE), open(1));
    assert_eq!(acts, [Act::Start { process: 1 }]);
    // One closed before the process was ready never reaches it.
    assert_eq!(rig.ask((1, 1, SITE), open(2)), []);
    assert_eq!(rig.ask((1, 1, SITE), ToCodec::Close { stream: 2 }), []);
    assert_eq!(rig.relay.started(rig.now, 1, Ok(())), []);
    let tell = |renderer, message| Act::Tell { renderer, message };
    assert_eq!(
        rig.says(1, READY),
        [
            tell(1, READY),
            Act::Send {
                process: 1,
                message: open(1)
            }
        ]
    );
    let opened = FromCodec::Opened { stream: 1 };
    assert_eq!(rig.says(1, opened.clone()), [tell(1, opened)]);
    let second = rig.plays((2, 1, SITE), 1);
    assert_eq!(second, 2);
    assert_eq!(
        rig.ask((2, 1, SITE), packet(1, 4)),
        [Act::Send {
            process: 2,
            message: packet(1, 4)
        }]
    );
    let taken = FromCodec::Taken { stream: 1 };
    assert_eq!(rig.says(2, taken.clone()), [tell(2, taken)]);
    // What no one sent the first is a breach of its process's.
    let taken = FromCodec::Taken { stream: 1 };
    assert_eq!(
        rig.says(1, taken),
        [Act::Kill { process: 1 }, died(1, 2)],
        "the process ends, its renderer lives"
    );
    assert_eq!(rig.relay.ended(rig.now, 1), []);
    assert_eq!(rig.relay.renderer_of(2), Some(2));
}

#[test]
fn a_renderer_that_breaks_a_rule_is_a_breach_and_no_one_elses() {
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    rig.plays((2, 1, SITE), 1);
    let from = (1, 1, SITE);
    let early = rig.relay.asked(rig.now, from, open(2));
    assert!(early.is_ok());
    let broke = |rig: &mut Rig, message| {
        let acts = rig.relay.asked(rig.now, from, message);
        acts.expect_err("a breach").0
    };
    assert_eq!(
        broke(&mut rig, packet(2, 1)),
        "a packet before its stream was opened"
    );
    // As many bytes as may be, then one more.
    for _ in 0..4 {
        rig.ask(from, packet(1, MAX_UNTAKEN_BYTES / 4));
    }
    assert_eq!(broke(&mut rig, packet(1, 1)), "too many bytes of packets");
    assert_eq!(
        rig.relay.gone(rig.now, 1),
        [Act::Kill { process: 1 }],
        "it goes with its renderer"
    );
    assert!(!rig.ask((2, 1, SITE), packet(1, 1)).is_empty());
}

#[test]
fn eight_have_a_decoder_four_of_a_tab_and_the_rest_wait_in_turn() {
    let mut rig = Rig::default();
    for renderer in 1..=4 {
        rig.plays((renderer, 1, SITE), 1);
    }
    // The tab's fifth waits; another tab's does not.
    assert_eq!(rig.ask((5, 1, SITE), open(1)), []);
    for renderer in 6..=9 {
        rig.plays((renderer, 2, SITE), 1);
    }
    assert_eq!(rig.relay.processes(), MAX_DECODERS);
    assert_eq!(rig.ask((10, 3, SITE), open(1)), []);
    // One that gave up waiting is passed over.
    assert_eq!(rig.ask((11, 3, SITE), open(1)), []);
    assert_eq!(rig.ask((11, 3, SITE), ToCodec::Close { stream: 1 }), []);
    // A place is free once the process that had it has ended.
    assert_eq!(rig.relay.gone(rig.now, 9), [Act::Kill { process: 8 }]);
    assert_eq!(rig.wait(1), []);
    assert_eq!(rig.relay.ended(rig.now, 8), [Act::Start { process: 9 }]);
    assert_eq!(rig.relay.renderer_of(9), Some(10));
    assert_eq!(rig.relay.gone(rig.now, 1), [Act::Kill { process: 1 }]);
    assert_eq!(rig.relay.ended(rig.now, 1), [Act::Start { process: 10 }]);
    assert_eq!(rig.relay.renderer_of(10), Some(5));
}

#[test]
fn a_renderer_gone_while_its_decoder_starts_gets_none() {
    let mut rig = Rig::default();
    rig.ask((1, 1, SITE), open(1));
    assert_eq!(rig.relay.gone(rig.now, 1), []);
    assert_eq!(
        rig.relay.started(rig.now, 1, Ok(())),
        [Act::Kill { process: 1 }]
    );
    assert_eq!(rig.says(1, READY), []);
    assert_eq!(rig.relay.ended(rig.now, 1), []);
    assert!(rig.relay.quiet());
}

#[test]
fn one_that_hangs_is_ended_and_one_that_waits_or_works_is_not() {
    let hung = |process, renderer| [Act::Kill { process }, died(renderer, 1)];
    // Owed nothing: it may be still for as long as it likes.
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    assert_eq!(rig.wait(60), []);
    // Owed a packet's answer, no processor time used.
    rig.ask((1, 1, SITE), packet(1, 1));
    assert_eq!(rig.wait(5), []);
    assert_eq!(rig.wait(1), hung(1, 1));
    // An answer begins the wait again.
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    for _ in 0..10 {
        rig.ask((1, 1, SITE), packet(1, 1));
        rig.ask((1, 1, SITE), packet(1, 1));
        assert_eq!(rig.wait(4), []);
        rig.says(1, FromCodec::Taken { stream: 1 });
        rig.says(1, FromCodec::Taken { stream: 1 });
    }
    // At work: to the cap.
    rig.ask((1, 1, SITE), packet(1, 1));
    let mut acts = Vec::new();
    for second in 1..=16 {
        assert_eq!(acts, [], "after {second} s");
        rig.seen.cpu = Some(WORKING * second);
        acts = rig.wait(1);
    }
    assert_eq!(acts, hung(1, 1));
    // Why is said once, and what it was owed.
    assert_eq!(
        rig.relay.take_ends(),
        [
            "decoder 1 is gone: at work without an answer, 0.2 s of processor time in all; \
             stream 1 (H264) a packet, for 15.0 s"
        ]
    );
    assert_eq!(rig.relay.ended(rig.now, 1), []);
    assert_eq!(rig.relay.take_ends(), [""; 0]);
    // Its renderer reads nothing: the clock stands still, and goes on.
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    rig.ask((1, 1, SITE), packet(1, 1));
    assert_eq!(rig.wait(4), []);
    rig.seen.held = true;
    assert_eq!(rig.wait(60), []);
    rig.seen.held = false;
    assert_eq!(rig.wait(1), []);
    // The machine slept: what was waited is let go.
    let asleep = rig.relay.look(rig.now, None, |_| Seen::default());
    assert_eq!(asleep, []);
    assert_eq!(rig.wait(5), []);
    assert_eq!(rig.wait(1), hung(1, 1));
}

#[test]
fn one_never_ready_is_ended_and_one_with_no_stream_rests() {
    let mut rig = Rig::default();
    rig.ask((1, 1, SITE), open(1));
    // No container, or a slow start: not the process's fault.
    assert_eq!(rig.wait(60), []);
    rig.relay.started(rig.now, 1, Ok(()));
    assert_eq!(rig.wait(9), []);
    assert_eq!(rig.wait(1), [Act::Kill { process: 1 }, died(1, 1)]);
    rig.relay.ended(rig.now, 1);
    // Its last stream closed: ten seconds, and it goes, which is no fault.
    rig.plays((1, 1, SITE), 2);
    rig.ask((1, 1, SITE), ToCodec::Close { stream: 2 });
    assert_eq!(rig.wait(9), []);
    let why = CodecEnd::Idle;
    let rests = Act::Ended {
        renderer: 1,
        last: 2,
        why,
    };
    assert_eq!(rig.wait(1), [Act::Kill { process: 2 }, rests]);
    // What crossed that is late, and a new stream has a new process.
    assert_eq!(rig.ask((1, 1, SITE), ToCodec::Close { stream: 2 }), []);
    rig.relay.ended(rig.now, 2);
    assert_eq!(rig.plays((1, 1, SITE), 3), 3);
}

#[test]
fn what_crosses_an_end_is_late_and_a_stream_opened_since_is_the_next_ones() {
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    assert_eq!(rig.relay.ended(rig.now, 1), [died(1, 1)]);
    // The renderer has yet to hear.
    for message in [
        packet(1, 4),
        ToCodec::Flush { stream: 1 },
        ToCodec::Close { stream: 1 },
    ] {
        assert_eq!(rig.ask((1, 1, SITE), message), []);
    }
    let acts = rig.ask((1, 1, SITE), open(2));
    assert_eq!(acts, [Act::Start { process: 2 }]);
}

#[test]
fn a_site_whose_decoders_end_ten_times_has_none_for_five_minutes() {
    let mut rig = Rig::default();
    // In tabs and renderers of its own each time: a reload helps nothing.
    for at in 0..MAX_ENDS as u32 {
        assert!(rig.dies((at + 1, u64::from(at), SITE), 1));
        rig.wait(1);
    }
    assert!(!rig.dies((50, 50, SITE), 1));
    // Another site plays on, in one of those tabs too.
    assert!(rig.dies((51, 0, OTHER), 1));
    // The first of the ten is five minutes ago, then the next.
    rig.wait(ENDS_WINDOW.as_secs() as u32 - MAX_ENDS as u32 - 1);
    assert!(!rig.dies((52, 50, SITE), 1));
    rig.wait(1);
    assert!(rig.dies((53, 50, SITE), 1));
    assert!(!rig.dies((54, 50, SITE), 1));
}

#[test]
fn a_tab_whose_decoders_end_ten_times_has_none_and_the_other_tabs_do() {
    let mut rig = Rig::default();
    for at in 0..MAX_ENDS as u32 {
        assert!(rig.dies((at + 1, 1, &format!("https://{at}.test")), 1));
    }
    assert!(!rig.dies((50, 1, SITE), 1));
    assert!(rig.dies((51, 2, SITE), 1));
    assert!(rig.dies((52, 3, "https://0.test"), 1));
    // Those that wait for a place as the tenth ends are told too.
    let mut rig = Rig::default();
    for renderer in 1..=4 {
        rig.plays((renderer, 1, SITE), 1);
    }
    for at in 0..MAX_ENDS as u32 - 1 {
        assert!(rig.dies((10 + at, 2 + u64::from(at), SITE), 1));
    }
    assert_eq!(rig.ask((5, 1, SITE), open(1)), []);
    let why = CodecEnd::Refused;
    let refused = Act::Ended {
        renderer: 5,
        last: 1,
        why,
    };
    let ended = rig.relay.renderer_of(1).expect("whose it is");
    assert_eq!(rig.relay.ended(rig.now, 1), [died(ended, 1), refused]);
    // The three that play are not stopped by it.
    assert_eq!(rig.wait(2), []);
    assert!(!rig.ask((2, 1, SITE), packet(1, 1)).is_empty());
}

#[test]
fn no_free_container_is_waited_for_and_none_at_all_is_off() {
    let mut rig = Rig::default();
    rig.ask((1, 1, SITE), open(1));
    rig.ask((2, 2, SITE), open(1));
    assert_eq!(rig.relay.started(rig.now, 1, Err(NoStart::Busy)), []);
    assert_eq!(rig.relay.started(rig.now, 2, Err(NoStart::Busy)), []);
    // Asked for again at the next look, and no one is blamed.
    let mut first = 3;
    for _ in 0..2 * MAX_ENDS {
        let two = [first, first + 1].map(|process| Act::Start { process });
        assert_eq!(rig.wait(1), two);
        for number in [first, first + 1] {
            let busy = Err(NoStart::Busy);
            assert_eq!(rig.relay.started(rig.now, number, busy), []);
        }
        first += 2;
    }
    rig.wait(1);
    rig.plays((3, 3, SITE), 1);
    let off = |renderer| Act::Ended {
        renderer,
        last: 1,
        why: CodecEnd::Off,
    };
    let never = Err(NoStart::Never);
    let told = rig.relay.started(rig.now, first, never);
    let ended = rig.relay.started(rig.now, first + 1, never);
    assert_eq!([told, ended].concat().len(), 2);
    assert_eq!(rig.ask((4, 4, SITE), open(1)), [off(4)]);
    // The one that runs plays on.
    assert!(!rig.ask((3, 3, SITE), packet(1, 1)).is_empty());
}

#[test]
fn no_more_sites_and_tabs_are_kept_than_may_be() {
    let mut rig = Rig::default();
    for at in 0..2 * MAX_ENDED as u32 {
        assert!(rig.dies((at + 1, u64::from(at), &format!("https://{at}.test")), 1));
        rig.now += Duration::from_millis(1);
        rig.relay.gone(rig.now, at + 1);
    }
    let (sites, tabs) = rig.relay.kept();
    assert_eq!((sites, tabs), (MAX_ENDED, MAX_ENDED));
    // Their time up, all go.
    rig.now += ENDS_WINDOW;
    rig.ask((1, 1, SITE), open(1));
    assert_eq!(rig.relay.kept(), (0, 0));
}

#[test]
fn why_a_decoder_ended_is_said_and_one_put_away_says_nothing() {
    let owed = |ask: fn(&mut Rig)| {
        let mut rig = Rig::default();
        rig.plays((1, 1, SITE), 1);
        ask(&mut rig);
        rig.wait(6);
        rig.relay.take_ends()
    };
    let hung = |what: &str| {
        [format!(
            "decoder 1 is gone: no answer and no work; {what}, for 5.0 s"
        )]
    };
    let opens = owed(|rig| drop(rig.ask((1, 1, SITE), open(2))));
    assert_eq!(opens, hung("stream 2 (H264) its opening"));
    let packet = owed(|rig| drop(rig.ask((1, 1, SITE), packet(1, 1))));
    assert_eq!(packet, hung("stream 1 (H264) a packet"));
    let flush = owed(|rig| drop(rig.ask((1, 1, SITE), ToCodec::Flush { stream: 1 })));
    assert_eq!(flush, hung("stream 1 (H264) a flush"));
    let end = owed(|rig| drop(rig.ask((1, 1, SITE), ToCodec::Drain { stream: 1 })));
    assert_eq!(end, hung("stream 1 (H264) its end"));
    // By itself, and by a rule broken.
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    rig.relay.ended(rig.now, 1);
    assert_eq!(
        rig.relay.take_ends(),
        ["decoder 1 is gone: it ended by itself"]
    );
    rig.plays((1, 1, SITE), 2);
    rig.says(2, FromCodec::Taken { stream: 9 });
    let [why] = &rig.relay.take_ends()[..] else {
        panic!("one end, one line");
    };
    assert!(why.starts_with("decoder 2 is gone: it broke a rule, "));
    // Not ready in time.
    let mut rig = Rig::default();
    rig.ask((1, 1, SITE), open(1));
    rig.relay.started(rig.now, 1, Ok(()));
    rig.wait(10);
    assert_eq!(
        rig.relay.take_ends(),
        ["decoder 1 is gone: not ready in 10 s"]
    );
    // Its last stream closed, or its renderer gone: no fault, no line.
    let mut rig = Rig::default();
    rig.plays((1, 1, SITE), 1);
    rig.ask((1, 1, SITE), ToCodec::Close { stream: 1 });
    rig.wait(10);
    rig.plays((2, 1, SITE), 1);
    rig.relay.gone(rig.now, 2);
    rig.relay.ended(rig.now, 2);
    assert_eq!(rig.relay.take_ends(), [""; 0]);
}
