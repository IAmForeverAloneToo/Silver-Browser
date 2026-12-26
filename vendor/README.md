# Vendored crates

Crates the build takes from here rather than from crates.io, each with
why and until when. `Cargo.toml`'s `[patch.crates-io]` (and the fuzz
crate's) points at them; they are not workspace members, and the
workspace's lints and formatting do not apply to them.

## rav1d 1.1.0

The AV1 decoder (M40, D36, `docs/design/audio-video.md`): crates.io's
`rav1d` 1.1.0, the newest release, as published, with two upstream
commits that no release has yet. The first is 6c6f46378 of 14 September
2026 ("frame_hdr may be None after rav1d_decode_frame_exit",
`src/decode.rs`). Without it, a corrupted keyframe makes the decoder's
error cleanup unwrap a frame header it no longer has: a panic that is
not sound to unwind through (M40's fuzzing). The second is 9d78516f3 of
18 March 2026 ("Fix ITUT T.35 payload_size underflow", `src/obu.rs`).
Without it, a metadata block with nothing in it takes its payload's
length below zero: a build that checks overflow panics, and a release
build does where the block is its last one bit, alone or after the code
0xFF (CI's nightly fuzzing).

And four changes of ours, each marked "Silver:". Two for leaks CI's
LeakSanitizer found (48 bytes a time, an empty ITU-T T.35 list): in
`include/dav1d/picture.rs`, a picture handed to C carries no reference
to an empty list (`dav1d_picture_unref` wrote back an emptied picture
holding one, as did a `dav1d_get_picture` that had no picture, and
nothing released them); in `src/picture.rs`, the default picture
allocator reads only the picture's parameters (it converted the whole
picture, making such a list, and forgot it). Two for overflows
the fuzzers found: in `src/recon.rs`, `read_golomb` subtracts with
wrapping, as dav1d's unsigned C does (a code of 32 zeros left 0, and a
build that checks overflow panicked); and in `src/decode.rs`,
`read_mv_residual` adds a motion vector's residual with wrapping, as
dav1d's C stores the sum into an `int16_t` (CI's nightly fuzzing: a
corrupt stream took a component past its range).

Left out of the published crate: its assembly (`src/**/*.asm`, `*.S`,
built only with the `asm` feature, which this build does not turn on),
its lock file and toolchain file, its scripts, and its `THANKS.md`,
`NEWS.dav1d` and `CONTRIBUTING.md`; in `COPYING`, the copyright sign is
written "(c)" (the repository is ASCII). Added to its `Cargo.toml`:
`[lints.rust] warnings = "allow"`, the cap a registry crate's warnings
get. Dropped once a release of `rav1d` carries these fixes.

## clipboard-win 5.4.3

The clipboard, `arboard`'s on Windows: crates.io's `clipboard-win`
5.4.3 as published, with one change of ours, marked "Silver:", in
`src/sys.rs`: `user32`, `shell32` and `gdi32` are linked as
`raw-dylib`, as every other crate here links them. Linked by the SDK's
library, the import is spelled `USER32.dll`, theirs `user32.dll`; the
executable loads that DLL late (the shell's `build.rs`), and
Microsoft's linker then leaves the first spelling's functions, winit's
among them, out of the table they are loaded by, so that the first
call of one is a crash. The shell's test
`every_late_import_is_in_its_dlls_table` finds that in any crate.

Left out of the published crate: its tests, its lock file and its
`Cargo.toml.orig`.
Added: `LICENSE`, the text of the licence its `Cargo.toml` names, and
in `Cargo.toml` the cap on its warnings. No feature of it, of `arboard`
or of the bindings chooses how it links. To update it: the new release's
`src`, `Cargo.toml` and `README.md` copied here, those changes made
again, and `cargo update -p clipboard-win`. Dropped once a release links
them so.

## opus-decoder 0.1.1

The Opus decoder (M40, D36): crates.io's `opus-decoder` 0.1.1, the
newest release, committed first exactly as published, then changed as
said here. The archive's SHA-256 is the one `Cargo.lock` held for it:
`15ae32c275dabb0cd2c863460bf349e9abc3568ba2abf0f9eb7b7d2edeeed07e`.

Added: `LICENSE-MIT` and `LICENSE-APACHE`, which the archive lacks, from
the author's repository, `TadeuszWolfGang/Rusopus`, at commit
82fe31d5d8e5aa6b94f1fc2e306d39c69f27e6e8, the one the archive says it
was made from (`.cargo_vcs_info.json`). They are the two licences its
`Cargo.toml` names ("MIT OR Apache-2.0").

Six of its files are not plain ASCII, as the repository otherwise is:
`opus-decoder.VENDORED` lists them, each with its SHA-256 (path, a tab,
the digest), and only those bytes may be committed.

Taken out of `src`: its debug logging.
The published `src/celt/mod.rs` tried to open a file in its author's
home folder, `debug-bea564.log`, once or twice for every CELT block it
decoded, and `celt/bands.rs`, `celt/mdct.rs` and more had such
code behind switches that were off. All of it went, with the switches,
counters and values that served it alone, and with the three ignored
tests that read files. 3,978 lines went and ten came:

- `celt/bands.rs`: `alg_unquant(x, k, spread, blocks, dec, gain)`, and
  `silk/mod.rs`: `parse_header(&mut dec, packet_channels as usize,
  internal_frames)`, each without its tracing arguments, on one line.
- `celt/mod.rs`: `postfilter_qg` is declared where it is set.
- `silk/mod.rs`: `decode_core::decode_core(` stands alone, and in
  `silk/decode_core.rs` that function returns nothing (`) {`): its result
  was a trace.
- Five comment lines that named an argument or a result that is gone.

`media`'s test `the_vendored_opus_decoder_reaches_no_file_and_no_system`
keeps it so.

Three changes of ours, each marked "Silver:". In `src/celt/kiss_fft.rs`:
`flat_fft_forward` splits the transform by its length's factors, where
the published one summed all n * n terms with a sine and a cosine for
each. A second of stereo music took 0.2 to 0.3 s to decode, and takes
about 0.01 s. The output differs, since the published one's angles come
of the 32-bit pi and ours of the 64-bit one: its transform lies 91 to
109 dB below the signal from ours, and ours is the exact sum but for
rounding. On the official test vectors (RFC 8251) no 16-bit sample is
more than one step from before and every final range is right. The error
against the official output is smaller or the same on 11 of the 12, and
larger by 0.002% on the twelfth. `media`'s test
`the_opus_transform_is_the_sum_it_stands_for` holds it to both sums.

In `src/silk/mod.rs`, speech decoded to one channel is the packet's
middle channel, as the reference decoder has it, even where the packet
is coded in stereo; the published one made left and right of it and gave
the left. With that, vectors 02 to 06 and 10 pass in mono too, so all 24
do, and the sound of 02 to 04, which are speech alone, is the
reference's to the last bit. Stereo output is as it was, and so is a
stream coded in mono. `media`'s test
`opus_speech_in_one_channel_is_the_references_through_mono_and_stereo`
holds it to that.

In the same file, two rules of the reference decoder's for stereo output,
which the published one lacks: where stereo packets follow mono ones,
the side channel begins afresh; where mono ones follow, the right
channel's filter goes on for a frame. Without them speech was up to 6,556
steps of 32,768 off after such a change. Of the vectors only the tenth's
stereo output is changed by it, in 17 of 1,912 packets, by 17 steps at
most. `opus_speech_in_two_channels_is_the_references_through_mono_and_stereo`
holds it to the reference's samples.

Before a push that changes this crate, all 24 of the official test
vectors (RFC 8251, in mono and in stereo) must pass. They are 75 MB
packed and 121 MB unpacked, so not in the repository:
https://opus-codec.org/static/testvectors/opus_testvectors-rfc8251.tar.gz,
SHA-256 `6b26a22f9ba87b2b836906a9bb7afec5f8e54d49553b1200382520ee6fedfa55`.
In the folder they are unpacked in, `sha256sum -c` with
`crates/media/fixtures/opus-vectors.sha256`; then, in this repository,
`cargo run --release -p media --example opus_vectors -- <that folder>`.

Known: packets of SILK and CELT together ("hybrid") pass with a low
quality only, 20 to 57% on vectors 05, 06, 10 and 12 (G292).

To update it: the new release's files as published in a commit of their
own, `opus-decoder.VENDORED` made again, then these changes.
