//! The packets a pipeline read before their decoder had room for them.
//! A container holds its tracks' packets as they come: one whose sound
//! ends before its picture, or the other way about, is read on for the
//! one while the other waits here, not decoded, by the bytes it takes.

use std::collections::VecDeque;

use media::Packet;

/// The most bytes of packets that wait: past them, no more is read until
/// some are decoded.
pub(crate) const MAX_PACKETS_AHEAD: usize = 16 << 20;
/// What a packet that waits takes besides its bytes, counted with them.
const PACKET: usize = size_of::<Packet>();

/// The packets of one track that wait.
#[derive(Default)]
pub(super) struct Waiting(VecDeque<Packet>);

impl Waiting {
    pub(super) fn first(&self) -> Option<&Packet> {
        self.0.front()
    }
}

pub(super) struct Ahead {
    pub(super) sound: Waiting,
    pub(super) picture: Waiting,
    bytes: usize,
    /// The most of those, [`MAX_PACKETS_AHEAD`].
    most: usize,
    /// Whether the resource gave its last packet.
    pub(super) ended: bool,
}

impl Ahead {
    pub(super) fn new(most: usize) -> Ahead {
        Ahead {
            sound: Waiting::default(),
            picture: Waiting::default(),
            bytes: 0,
            most,
            ended: false,
        }
    }

    /// Whether the next packet may be read.
    pub(super) fn reads(&self) -> bool {
        !self.ended && self.bytes < self.most
    }

    pub(super) fn put(&mut self, sound: bool, packet: Packet) {
        self.bytes += packet.data.len() + PACKET;
        let track = if sound {
            &mut self.sound
        } else {
            &mut self.picture
        };
        track.0.push_back(packet);
    }

    /// Gives `send` the track's next packet, which is gone once it says
    /// that it went, whatever it left of it; none where none waits.
    pub(super) fn send<E>(
        &mut self,
        sound: bool,
        send: impl FnOnce(&mut Packet) -> Result<bool, E>,
    ) -> Option<Result<bool, E>> {
        let track = if sound {
            &mut self.sound
        } else {
            &mut self.picture
        };
        let packet = track.0.front_mut()?;
        let bytes = packet.data.len() + PACKET;
        let sent = send(packet);
        if matches!(sent, Ok(true)) {
            track.0.pop_front();
            self.bytes -= bytes;
        }
        Some(sent)
    }

    pub(super) fn take(&mut self, sound: bool) -> Option<Packet> {
        let track = if sound {
            &mut self.sound
        } else {
            &mut self.picture
        };
        let packet = track.0.pop_front()?;
        self.bytes -= packet.data.len() + PACKET;
        Some(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_more_is_read_once_what_waits_is_past_the_most() {
        let clip = include_bytes!("../../../media/fixtures/picture-longer.mp4");
        let source = Box::new(media::Bytes::new(clip.as_slice()));
        let mut demuxer = media::Demuxer::open(source, &media::Hint::default()).expect("a file");
        let most = 4_000;
        let mut ahead = Ahead::new(most);
        let (mut bytes, mut packets) = (0, 0);
        while ahead.reads() {
            let packet = demuxer.next_packet().expect("reads").expect("a packet");
            bytes += packet.data.len();
            packets += 1;
            ahead.put(packets % 2 == 0, packet);
        }
        // Each one counts for more than its bytes: those of none do too.
        assert_eq!(ahead.bytes, bytes + packets * PACKET);
        assert!(packets > 2 && ahead.bytes >= most);
        while ahead.take(true).is_some() || ahead.take(false).is_some() {}
        assert!(ahead.reads() && ahead.bytes == 0);
        // One sent counts no more, though its bytes were taken; one that
        // was not stays.
        let packet = demuxer.next_packet().expect("reads").expect("a packet");
        let len = packet.data.len();
        ahead.put(true, packet);
        let kept = |_: &mut Packet| Ok::<bool, ()>(false);
        assert_eq!(ahead.send(true, kept), Some(Ok(false)));
        assert_eq!(ahead.bytes, len + PACKET);
        let gone = |packet: &mut Packet| {
            packet.data.clear();
            Ok::<bool, ()>(true)
        };
        assert_eq!(ahead.send(true, gone), Some(Ok(true)));
        assert_eq!((ahead.bytes, ahead.send(true, gone)), (0, None));
        ahead.ended = true;
        assert!(!ahead.reads());
    }
}
