# Media fixtures

The clips the `media` crate's tests and the engine's media tests play
(M40, `docs/design/audio-video.md`). Their content is known:

- the pictures: 160 by 120, ten frames a second for two seconds, red
  (`#ff0000`) for the first second and green (`#00ff00`) for the second,
  a keyframe at each second, AV1 (`av01.0.04M.08`);
- the sound: Opus at 48 kHz in stereo, 96 kb/s, two seconds of a 440 Hz
  sine of amplitude 0.5 on the left channel and silence on the right;
  its encoder's pre-skip is 312 frames.

Both were encoded by the reference browser itself (Chrome 155, its
WebCodecs `VideoEncoder` and `AudioEncoder`), and muxed into

- `clip.webm`: AV1 and Opus in WebM, with cues;
- `clip-video.webm`: the AV1 alone;
- `clip-audio.webm`: the Opus alone;
- `clip.opus.ogg`: the Opus in Ogg;
- `clip.mp4`: AV1 (`av01`, `av1C`) and Opus (`Opus`, `dOps`) in MP4.

`tone.wav` (16-bit PCM) holds one second of the same sine at 48 kHz,
amplitude 16383 of 32767, the right channel silent; it was written
directly, not encoded by the reference.

`sound-longer.mp4` and `picture-longer.mp4` are `clip.mp4`'s own bytes
with other tables, which repeat them: two seconds of picture and thirty
of sound; and thirty of picture, the sound in the first two and again
from the sixth to the eighth. `late-sound.webm` is `clip.webm` with each
block of its sound a second later.

`shared-chunks.mp4` is no sound: 1,900 chunks of 4,200 samples of a
byte, all of the chunks at one place, so that 12 KB say they hold eight
million packets of Opus. Each is the byte `FF`, which does not decode; a
test that wants packets that do writes `08` over them, from byte 24 on.

`mono-and-stereo.opus-packets` is speech-like sound of our own (a gliding
tone's harmonics in syllables, with noise), coded by libopus 1.6.1's
`opus_demo` in mono and in stereo, at 8, 12 and 16 kHz; its 85 packets
change between the two 26 times. Each is its length and its final range,
32 bits each with the highest byte first, then its bytes.

`opus-vectors.sha256` lists the files of the official Opus test vectors
(RFC 8251), which are not here for their size: `vendor/README.md`.

The reference plays each of the first five and the WAV as made:
`duration` 2.1, 2.0, 2.02, 2.0065, 2.02 and 1 seconds, the pictures red
at 0.5 s and green at 1.5 s, the sound's left peak 0.5175 and its right
silent. There is no FLAC fixture: no FLAC encoder is at hand, and a
file written here was refused by the reference's demuxer and by
symphonia's alike.
