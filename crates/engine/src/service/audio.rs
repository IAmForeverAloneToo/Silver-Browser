//! The renderers' sound in the browser (M40 step 4, D37): each
//! renderer's blocks go to a source of the browser's audio output, and
//! the renderer hears back what was played, by which its mixer keeps
//! time: a count that must go on, whatever becomes of its source or its
//! frames, or the mixer waits for ever for what it wrote to be played. A
//! block is checked as a renderer's lie may be: its length, and samples
//! made safe to play.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use super::network::Grants;
use super::process::Serve;
use crate::audio_output::{MAX_AUDIO_BLOCK_FRAMES, OUTPUT_CHANNELS, clamp_samples};
use crate::ipc::{Sender, ToBrowser, ToRenderer};
use crate::{AudioOutput, AudioSink};

/// What a renderer sent, as the browser counts it.
struct Source {
    /// Its source of the output, let go when it was silent for the output's
    /// [`AudioOutput::idle`].
    sink: Option<Arc<dyn AudioSink>>,
    /// The frames it was given.
    given: u64,
    /// The frames that sources let go were given: what they had not played
    /// by then never is, and the mixer would wait for it.
    before: u64,
    /// When it last sent something.
    last: Instant,
}

pub struct AudioService {
    output: Arc<dyn AudioOutput>,
    sources: Mutex<HashMap<u32, Source>>,
    grants: Arc<Grants>,
}

impl AudioService {
    pub fn new(output: Arc<dyn AudioOutput>, grants: Arc<Grants>) -> Arc<AudioService> {
        Arc::new(AudioService {
            output,
            sources: Mutex::default(),
            grants,
        })
    }

    /// How many renderers something is kept of: for the tests.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        self.sources
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Little-endian `f32` bytes as samples.
fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

impl Serve for AudioService {
    fn serve(
        &self,
        renderer: u32,
        message: ToBrowser,
        reply: &Sender<ToRenderer>,
    ) -> Result<Option<ToBrowser>, String> {
        let ToBrowser::Audio { samples } = message else {
            return Ok(Some(message));
        };
        let frame = 4 * OUTPUT_CHANNELS;
        if samples.0.len() % frame != 0 || samples.0.len() / frame > MAX_AUDIO_BLOCK_FRAMES {
            return Err(format!("a block of sound of {} bytes", samples.0.len()));
        }
        let now = Instant::now();
        let (sink, before) = {
            let mut sources = self.sources.lock().unwrap_or_else(PoisonError::into_inner);
            // The count of a renderer that is there is kept.
            sources.retain(|key, _| *key == renderer || self.grants.knows(*key));
            for (key, source) in sources.iter_mut() {
                if *key != renderer
                    && now.duration_since(source.last) >= self.output.idle()
                    && source.sink.take().is_some()
                {
                    source.before = source.before.saturating_add(source.given);
                    source.given = 0;
                }
            }
            let source = sources.entry(renderer).or_insert_with(|| Source {
                sink: None,
                given: 0,
                before: 0,
                last: now,
            });
            source.last = now;
            source.given = (source.given).saturating_add((samples.0.len() / frame) as u64);
            let sink = source.sink.get_or_insert_with(|| self.output.source());
            (sink.clone(), source.before)
        };
        if !samples.0.is_empty() {
            let mut block = floats(&samples.0);
            clamp_samples(&mut block);
            // No sound of frames that go (G286): silence for as long, which
            // is played at the pace it would have been.
            if self.grants.all_going(renderer) {
                block.fill(0.0);
            }
            sink.write(&block);
        }
        let _ = reply.send(&ToRenderer::AudioPlayed {
            frames: before.saturating_add(sink.played()),
        });
        Ok(None)
    }
}
