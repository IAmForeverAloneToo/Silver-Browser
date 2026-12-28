//! The decoder process's loop: the renderer's messages in, a decoder a
//! stream, its pictures and sound out. The system's decoders are behind
//! [`System`], so that the loop is tested without them.
//!
//! One thread decodes, a packet of each stream in turn, and reads the
//! messages that came between any two. A stream whose output is all out
//! rests until some of it was used.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::sync::mpsc;

use super::streams::{Streams, Verdict, well_formed};
use super::wire::{CODEC_VERSION, Codec, FromCodec, Matrix, ToCodec};
use crate::ipc::{self, Bytes, Sender};

/// A stream that cannot be opened or decoded further.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failed;

/// What a decoder gives.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// As [`FromCodec::Picture`] has it.
    Picture {
        time: i64,
        width: u32,
        height: u32,
        matrix: Matrix,
        full_range: bool,
        data: Vec<u8>,
    },
    /// As [`FromCodec::Sound`] has it.
    Sound {
        time: i64,
        rate: u32,
        channels: u16,
        data: Vec<u8>,
    },
}

/// A stream's decoder.
pub trait Decoder {
    /// Gives it a packet; whether it took it. One that did not has output
    /// to give first.
    fn put(&mut self, time: i64, key: bool, data: &[u8]) -> Result<bool, Failed>;
    /// Its next output, `None` when it wants a packet, or has given all
    /// after [`Decoder::end`].
    fn take(&mut self) -> Result<Option<Output>, Failed>;
    /// No packet follows: what it holds back may come.
    fn end(&mut self) -> Result<(), Failed>;
    /// Forgets every packet it was given.
    fn flush(&mut self) -> Result<(), Failed>;
}

/// The system's decoders.
pub trait System {
    type Decoder: Decoder;
    fn open(&mut self, codec: Codec, setup: &[u8]) -> Result<Self::Decoder, Failed>;
}

struct Stream<D> {
    decoder: D,
    packets: VecDeque<(i64, bool, Bytes)>,
    /// Whether it was told that no packet follows.
    ended: bool,
    /// Whether it may still give some of what it was given last.
    gives: bool,
}

/// What a stream's turn came to.
enum Turn {
    /// Something, and there may be more.
    Worked,
    /// Nothing until a message comes.
    Rests,
}

struct Service<S: System> {
    system: S,
    streams: BTreeMap<u32, Stream<S::Decoder>>,
    /// The rules, kept here too: what the browser lets through is not
    /// taken on trust, nor what the decoders give.
    rules: Streams,
    sender: Sender<FromCodec>,
}

/// Decodes for the messages of `input` until it ends; Err for one that
/// breaks the rules. The process's doors must be closed before.
pub fn run(
    system: impl System,
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    let (to_loop, inputs) = mpsc::channel::<Option<ToCodec>>();
    let closing = to_loop.clone();
    ipc::spawn_reader::<ToCodec, _>(
        "codec-reader",
        input,
        move |message| {
            let _ = to_loop.send(Some(message));
        },
        move |_| {
            let _ = closing.send(None);
        },
    )
    .map_err(|error| format!("no reader thread: {error}"))?;
    let mut service = Service {
        system,
        streams: BTreeMap::new(),
        rules: Streams::new(),
        sender: Sender::new(output),
    };
    let ready = FromCodec::Ready {
        version: CODEC_VERSION,
    };
    if !service.say(ready)? {
        return Ok(());
    }
    // Whether some stream may have work left.
    let mut busy = false;
    loop {
        let message = if busy {
            match inputs.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
            }
        } else {
            Some(inputs.recv().unwrap_or(None))
        };
        let going = match message {
            Some(None) => return Ok(()),
            Some(Some(message)) => {
                busy = true;
                service.handle(message)?
            }
            None => {
                let (going, worked) = service.turns()?;
                busy = worked;
                going
            }
        };
        if !going {
            return Ok(());
        }
    }
}

impl<S: System> Service<S> {
    /// Sends `message`; false when the browser is gone. Err for one that
    /// breaks the rules, which a decoder's strange output may.
    fn say(&mut self, message: FromCodec) -> Result<bool, String> {
        match self.rules.received(&message) {
            Ok(Verdict::Good) => Ok(self.sender.send(&message).is_ok()),
            Ok(Verdict::Late) => Ok(true),
            Err(breach) => Err(format!("its own message: {breach}")),
        }
    }

    fn fail(&mut self, stream: u32) -> Result<bool, String> {
        self.streams.remove(&stream);
        self.say(FromCodec::Failed { stream })
    }

    /// Carries out a message; false when the browser is gone.
    fn handle(&mut self, message: ToCodec) -> Result<bool, String> {
        match self.rules.sent(&message) {
            Ok(Verdict::Good) => {}
            // Of a stream that failed, which the renderer has yet to hear.
            Ok(Verdict::Late) => return Ok(true),
            Err(breach) => return Err(format!("the renderer's message: {breach}")),
        }
        let number = message.stream();
        if let ToCodec::Open { codec, setup, .. } = message {
            return match self.system.open(codec, &setup.0) {
                Ok(decoder) => {
                    let stream = Stream {
                        decoder,
                        packets: VecDeque::new(),
                        ended: false,
                        gives: false,
                    };
                    self.streams.insert(number, stream);
                    self.say(FromCodec::Opened { stream: number })
                }
                Err(Failed) => self.fail(number),
            };
        }
        let Some(stream) = self.streams.get_mut(&number) else {
            return Err("a stream the rules have and the process has not".to_owned());
        };
        match message {
            ToCodec::Packet {
                time, key, data, ..
            } => stream.packets.push_back((time, key, data)),
            ToCodec::Flush { .. } => {
                stream.packets.clear();
                (stream.ended, stream.gives) = (false, false);
                return match stream.decoder.flush() {
                    Ok(()) => self.say(FromCodec::Flushed { stream: number }),
                    Err(Failed) => self.fail(number),
                };
            }
            ToCodec::Close { .. } => {
                self.streams.remove(&number);
            }
            // The rules keep count of both.
            ToCodec::Open { .. } | ToCodec::Used { .. } | ToCodec::Drain { .. } => {}
        }
        Ok(true)
    }

    /// A turn for every stream: whether the browser is there, and
    /// whether any did something.
    fn turns(&mut self) -> Result<(bool, bool), String> {
        let mut worked = false;
        let numbers: Vec<u32> = self.streams.keys().copied().collect();
        for number in numbers {
            let going = match self.turn(number) {
                Ok((Turn::Rests, _)) => continue,
                Ok((Turn::Worked, None)) => true,
                Ok((Turn::Worked, Some(message))) => self.say(message)?,
                Err(Failed) => self.fail(number)?,
            };
            if !going {
                return Ok((false, false));
            }
            worked = true;
        }
        Ok((true, worked))
    }

    /// One thing of a stream's: an output, a packet, or its end.
    fn turn(&mut self, number: u32) -> Result<(Turn, Option<FromCodec>), Failed> {
        let Some(stream) = self.streams.get_mut(&number) else {
            return Ok((Turn::Rests, None));
        };
        if !self.rules.takes_output(number) {
            return Ok((Turn::Rests, None));
        }
        if stream.gives {
            if let Some(output) = stream.decoder.take()? {
                let message = said(number, output);
                // A size no side takes: a stream that asks for it fails alone.
                well_formed(&message).map_err(|_| Failed)?;
                return Ok((Turn::Worked, Some(message)));
            }
            stream.gives = false;
            // Only now: where no answer is owed, nothing is to come. And a
            // decoder that ends or hangs as it gives still owes one.
            let all = if std::mem::take(&mut stream.ended) {
                FromCodec::Drained { stream: number }
            } else {
                FromCodec::Taken { stream: number }
            };
            return Ok((Turn::Worked, Some(all)));
        }
        if let Some((time, key, data)) = stream.packets.front() {
            if !stream.decoder.put(*time, *key, &data.0)? {
                // Neither gives nor takes: it would never do either.
                return Err(Failed);
            }
            stream.packets.pop_front();
            stream.gives = true;
            return Ok((Turn::Worked, None));
        }
        if !self.rules.draining(number) {
            return Ok((Turn::Rests, None));
        }
        stream.decoder.end()?;
        (stream.ended, stream.gives) = (true, true);
        Ok((Turn::Worked, None))
    }
}

fn said(stream: u32, output: Output) -> FromCodec {
    match output {
        Output::Picture {
            time,
            width,
            height,
            matrix,
            full_range,
            data,
        } => FromCodec::Picture {
            stream,
            time,
            width,
            height,
            matrix,
            full_range,
            data: Bytes(data),
        },
        Output::Sound {
            time,
            rate,
            channels,
            data,
        } => FromCodec::Sound {
            stream,
            time,
            rate,
            channels,
            data: Bytes(data),
        },
    }
}
