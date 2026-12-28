# Video on real sites: H.264, AAC and media source extensions

Goal: YouTube, X, Reddit and Plex video plays in Silver on Windows (G193,
D36). Written 2026-12-24, before the code; "measured" is by throwaway probes
of that day, on Windows 10. What plays today is in `audio-video.md`.

## The decoder process

- **What.** `--codec`: H.264 and AAC by Media Foundation, in software. Codec
  packets go in; NV12 pictures and float sound come out. Containers stay in
  Rust in the renderer; AV1, Opus and the rest stay where they are.
- **Sandbox, tighter than the GPU process's.** Its token and job, inside a
  less-privileged AppContainer with no capability. Then, before anything opens:
  no dynamic code, Microsoft-signed DLLs only, System32 only, no extension
  points, strict handles. Then the two decoder DLLs are loaded, integrity drops
  to untrusted, and only then is a packet read. `MFStartup` is never called: it
  is refused there and not needed. If any of these fails, the process ends and
  the codecs are off. `--check-processes` tests each closed door.
- **A container for each decoder**, eight fixed names of the product's, each
  with a profile made by the documented call when first needed, then reused.
  Two decoders in one container can take each other over (measured): Windows
  adds the container to the access list of every new thread, whatever list we
  set. With a profile each, the second opens nothing of the first's.
- **A name belongs to one decoder at a time, on the whole machine session.** Two
  Silvers may run at once, so a name is claimed by something the system frees
  if the browser dies, and is given on only after the last process under it has
  ended. No free name: the video waits; it never shares. Tested with two
  browsers.
- **Nothing is left for the next site.** A decoder can write nowhere in its
  profile: not a file, not a hidden stream, not a registry key, before or after
  it drops to untrusted (measured). Our restricted token is what closes it: the
  same container without that token could write. A test keeps it so, streams
  included. The job keeps the global atoms apart.
- **Claiming a name** (measured with real browsers): a mutex a name, `Global\`,
  the user's SID in it, so Windows frees it when the browser dies; then nobody
  may be alive in that name's container, or the next name is tried. Nine
  browsers took eight names and the ninth none; 20 pairs started at the same
  moment never took one name; a killed one's name was free at once.
- **A decoder is started already in its job** (`PROC_THREAD_ATTRIBUTE_JOB_LIST`).
  Made first and put in the job after, as Silver's processes were (G288), a
  browser killed between the two leaves it suspended for good, its name taken:
  20 of 20 in the gap, and 0 of 20 when born in the job. One function starts
  all three kinds of process.
- If a profile cannot be made, or the container does not start, the codecs are
  off: never the weaker setup instead. Tests and probes use other names and
  delete them. `security.md` says how many, what they are called and how to
  remove them; an uninstaller, if there ever is one, removes them.
- **Closed by it (measured):** the network, the user's files, files on other
  drives, ProgramData, our own exe, the registry's user and software keys.
- **win32k is closed too**, by the launch: Windows refuses to close it in a
  running process, and a process made without it cannot load `user32.dll`,
  `gdi32.dll`, `ole32.dll`, `shell32.dll`, `dwmapi.dll` or `uxtheme.dll`
  (measured: the browser's executable, which asked for them as it started,
  ended with 0xC0000142 before its first line). The two decoders need none of
  them. So the executable loads those, and what brings them, at their first
  call, from System32 alone. If it is not closed, there is no decoder.
- **Known risk, left open:** Windows' own files that every app package may read.
  G111 (sockets) stays open for the other processes, not for this one. Goes in
  `security.md`.
- **Relay.** Through the browser, below. Its messages have the tags 200 to 299,
  both ways.
- **Pictures by pipe first:** 0.59 ms a hop at 1080p, two hops, about 4% of a
  core at 30 a second. Shared memory only if measurement asks for it.
- **Bounds.** 1 GiB (job); 16 streams; pictures 48x48 to 4096x2304, sound to 6
  channels and 48 kHz (Windows' documented limits); a packet 8 MiB; 16 packets
  unanswered; 8 pictures ahead. Every size in a reply is checked before use.
- **No false yes.** The browser looks once for the DLLs (Windows N has none);
  without them, or once the codecs are off, every query says no.

### One for all sites, or one a site?

**One for each renderer that plays such media.** The decoder is the likeliest
part to be taken over: old C++ reading bytes any site can choose.

| | One for all | One a renderer |
|---|---|---|
| Taken over by a site | sees and can forge every other site's video and sound, for as long as it lives | sees that renderer's own media, which it already had |
| Crash or hang | stops every video | stops that site's |
| Cost | about 120 MiB once | about 120 MiB for each playing 1080p at once |

Few sites play at once, so the cost is small. It starts at a renderer's first
stream and ends 10 s after its last; at most 8 run, one a name, 4 of them one
tab's, and whoever asks for more waits in turn.

### The relay

What it decides is `codec/relay.rs`, with no thread and no clock, so that tests
and fuzzing drive all of it; `service/media.rs` does it. The renderer's side is
`codec/client.rs`.

- **It trusts neither side.** The same rules (`codec/streams.rs`) hold both, and
  the renderer checks every reply again. A renderer that breaks one is ended. A
  decoder that does is killed.
- **The browser says who asks:** the renderer by its pipe, its tab and its site
  by its lock. A renderer with no document gets no decoder.
- **What may wait:** 32 MiB of packets in flight for a renderer and 16 for a
  stream; no packet before its stream is opened. A renderer that leaves 32 MiB
  of pictures unread has its decoder read no further until it reads, and that
  time is not counted as a hang. Our own client keeps to all this by waiting.
- **A packet is answered last,** after all the decoder gave for it. So where
  nothing is owed nothing is to come, and a decoder that ends or hangs as it
  gives a picture still owes the packet that made it.
- **Ten ends in 5 minutes** for a site, and ten for a tab, whichever comes first;
  then its videos fail until some are that long ago. A reload or a navigation
  resets neither. It was three once: one bad video would have stopped its
  neighbours after two tries.
- **Blame by video.** A renderer's videos share its decoder, so all stop when it
  ends, and the decoder cannot be believed about whose fault it was. Those it
  owed an answer are tried again one after another, each alone, until past what
  they had out. One that ends it again gets `MediaError` 3; the others play on
  from their last keyframe. While it is owed an
  answer, the browser alone ends the trial, by the answer or by ending a decoder
  that hangs: let off by a clock, it would have the others fail with it.
  One at rest, a paused one, is let off a second after its last answer; one
  that has not opened its decoder again, as it waits for data, after five.
- **Known:** the videos of a renderer share one pipe and one thread there, so one
  whose element is busy can hold up the others of its page. No other renderer's.
  And a frame of another site can use up its tab's ten ends or four places: the
  page's own video then fails, or waits.
- **Off** unless the browser is started with `--try-codecs`.

Before it is on for everyone:

- One failed start turns the codecs off until the browser starts again, whatever
  went wrong. Only what cannot come right should; the rest is tried again a few
  times, with a pause.
- Once they are off, a new renderer still answers `canPlayType()` with
  "probably" until its first try fails, and a site takes H.264 where AV1 would
  have played. It is to ask the relay.
- Places and ends kept back for the top page's site, against the frame above,
  and a paused video's decoder gives up its place.
- Tests with hostile streams, and with a hang and a death in mid-video.
- It passes with Windows 11's decoders, not only with Windows 10's:
  `--check-processes codec` times each of their calls and fails at one of 5 s.
- `currentTime` never goes back while a video plays: not as it fails, as its
  decoder is lost, or as its rate changes.
- Pictures and a decoder's release at their normal speed on Windows build 26100
  (Server 2025, Windows 11 24H2): there a small clip took 55 ms a picture and a
  release 12 to 14 s (CI 52260219519).

## MediaSource and SourceBuffer

- **Segments** (`crates/media/src/segments`): our own incremental readers of
  fragmented MP4 and WebM, safe Rust: a page appends pieces cut anywhere, and
  symphonia waits for whole ones.
- **Track buffers:** the standard's frame processing (offsets, append window,
  both modes), removal, eviction, `buffered` by track. A picture's size may
  change inside a buffer without `changeType()`, as YouTube's does (480p, then
  720p): a test case. Quota: 96 MiB a video
  buffer, 12 MiB a sound buffer, 256 MiB a renderer; then frames far behind go,
  then `QuotaExceededError`.
- **Pipeline:** packets come through one trait, from a file as today or from
  track buffers; decoders through another, answered later.
- **Page** (`bootstrap_media.js`): `MediaSource`, `SourceBuffer` and its list,
  `changeType()`, `endOfStream()`, `blob:` URLs, `getVideoPlaybackQuality()`,
  `mediaCapabilities.decodingInfo()` (YouTube asks it for every size).
- **AV1: no, through `MediaSource`.** YouTube takes AV1 when it can: in the
  control load it moved to AV1 at 720p. Our decoder needs about 120 ms a 1080p
  picture, 53 at 720p by pixels; 30 a second allows 33. Plain files keep AV1.
- **Left out:** DRM, HEVC, VP9, MSE in workers, WebCodecs.

## The picture on the screen

Two ways, measured with AV1 at 30 a second, half the CPU's threads and no
sound: drawn in the page, as now but faster, and as a layer of its own with a
control bar and a caption over it.

| Pictures dropped | Quiet page | Page whose scripts keep it busy |
|---|---|---|
| In the page, 1080p | 4 of 2,315 | 194 of 1,485 |
| In the page, 720p | 9 of 1,380 | 233 of 1,664 |
| Layer, 1080p | 0 of 1,390 | 0 of 1,373 |
| Layer, 720p | 0 of 1,321 | 0 of 1,370 |

- **In the page:** integers for the conversion, shared pixels, rows copied when
  a picture is at its own size. It stays for good, for video under a filter, a
  blend, an opacity or a turn.
- **The layer:** the renderer's video thread sends each picture when it is due,
  at the size it shows at. The page is sent with its transparency, a clear hole
  where the video is, cut through every layer below it, and the browser puts
  it over the picture: controls and captions come out right. Measured: no
  picture dropped, 1080p and 720p, quiet and busy.
- **The browser decides where it shows.** It cuts the layer to the page's own
  area and to the view's. A hostile renderer can never draw over the address
  bar, the tabs or another site's frame, nor keep a picture up after its page
  has gone: tests, not notes.
- **From one way to the other** in the middle of a video (a fade starts): no
  flash, no jump, no hole shown.
- **Everything that takes the page's pixels shows the video:** screenshots,
  print to PDF, page capture, `shot` (G270). Full screen, the web engine's, is
  built on it: the interface is agreed with it before any of it is written.
- The clear hole may one day replace the marker colour of other sites' frames.
  Not now; nothing here may rule it out.
- **The bar for turning the codecs on:** at 30 a second with half the CPU and
  with sound, at most 1% dropped at 1080p and none at 720p that is our doing;
  the busy page is reported beside it.

## Sync, seeking, and what goes wrong

- **Clock:** the sound's, as today. Dry: it stops, `waiting` fires, and it goes
  on with a quarter of a second in hand.
- **Seek:** a new run number; older replies are dropped by it. Decoding starts
  at the keyframe before, nothing before the target is shown, and a gap waits.
- **It dies in the middle:** the data is still in the renderer, so a new
  process is fed from the last keyframe and playback goes on after a short
  stop. A video that ends it twice gets `MediaError` 3 ("The relay").
- **It hangs:** a packet unanswered for 5 s of waking time with no CPU used, or
  15 s in any case, ends it; then as above.

## Fuzzing

`mse_segments` (any bytes, any cuts: cut and whole give the same frames),
`mse_buffers` (against a plain model), `codec_wire` (both sides of the
messages), `codec_relay` (renderers and decoders, honest and hostile, in any
order), `codec_setup` (`avcC`, AAC's setup, length prefixes to start codes).
Windows' decoders cannot be instrumented by us: mutated streams run through the
real sandboxed process, checking that the browser and renderer survive. A fault
switch, in test builds only, kills or hangs the decoder at a chosen packet; the
gate checks that the shipped exe does not have it.

## Steps, each with its gate and push

| | Step | What a person can watch |
|---|---|---|
| 1a | The process, the pipeline on it, the faster conversion and drawing in the page. Codecs off | nothing yet but smoother AV1 files |
| 1b | The layer. Then hostile streams, a hang and a death in mid-video all pass; the last push turns the codecs on | an H.264 and AAC MP4 with sound, seeking; pages that name one |
| 2 | Segments, track buffers, `MediaSource` | **YouTube**, to 1080p H.264 with Opus |
| 3 | What each site turns out to need, one at a time | X, Reddit, Plex (a person signs in) |
| 4 | 60 frames, shared memory if needed, AV1 speed | smoother, sharper |
| 5 | Hardware decoding, 4K, each with a note of its own | 4K |

Step 2's readers share no file with step 1, and land beside it.

## Risks

- YouTube with H.264 and no AV1 was tried live once, in Chrome: it plays, and
  goes from 480p to 720p inside one buffer. One video only.
- Nothing is measured with sound yet.
- Not tested: Windows 11, Windows N, 4K.
