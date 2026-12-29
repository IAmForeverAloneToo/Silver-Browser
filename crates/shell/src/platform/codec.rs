//! The decoder process's doors, and Windows' H.264 and AAC decoders
//! behind them (docs/design/video.md, "The decoder process").
//!
//! The decoders are old C++ that reads bytes any site chose: what they
//! give is checked before a slice is made of it, and nothing here takes
//! their word for a size. They are made by their DLLs' own factories,
//! without COM's registry and without `MFStartup`, neither of which is
//! to be had in here. No Media Foundation function is linked: an edition
//! of Windows without it would not start Silver at all.

use std::ffi::{CStr, c_void};
use std::mem::ManuallyDrop;

use ::windows::Win32::Foundation::E_POINTER;
use ::windows::Win32::Media::MediaFoundation::{
    CLSID_MSAACDecMFT, CLSID_MSH264DecoderMFT, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MFAudioFormat_AAC, MFAudioFormat_Float,
    MFMediaType_Audio, MFMediaType_Video, MFNominalRange_0_255, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_MixedInterlaceOrProgressive, MFVideoTransferMatrix_BT601,
    MFVideoTransferMatrix_BT709,
};
use ::windows::Win32::System::Com::IClassFactory;
use ::windows::core::{GUID, HRESULT, IUnknown, Interface};
use engine::codec::process::{Decoder, Failed, Output, System};
use engine::codec::setup::{Aac, Avc};
use engine::codec::streams::{MAX_HEIGHT, MAX_WIDTH};
use engine::codec::wire::{Codec, Matrix};
use windows_sys::Win32::Security::Isolation::GetAppContainerRegistryLocation;
use windows_sys::Win32::Security::{TOKEN_ADJUST_DEFAULT, TOKEN_QUERY, WinUntrustedLabelSid};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_VOLATILE, RegCreateKeyExW, RegDeleteKeyW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, PROCESS_MITIGATION_POLICY,
    ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
    ProcessSignaturePolicy, ProcessStrictHandleCheckPolicy, ProcessSystemCallDisablePolicy,
    SetProcessMitigationPolicy,
};

use super::launch::{last_error, left_open, own_token, set_integrity};

/// The door closed before the process began, by its launch, as Windows
/// closes it in no other way: the kernel's graphics calls (win32k).
const NO_GRAPHICS_CALLS: (PROCESS_MITIGATION_POLICY, u32) = (ProcessSystemCallDisablePolicy, 1);

/// The doors, in the order they close, each with its flags: no code made
/// at run time; DLLs only of Microsoft's; none from another machine or
/// of low integrity, System32's before any other; no extension points;
/// a wrong handle ends the process, for good.
const DOORS: [(&str, PROCESS_MITIGATION_POLICY, u32); 5] = [
    ("code", ProcessDynamicCodePolicy, 1),
    ("signature", ProcessSignaturePolicy, 1),
    ("image", ProcessImageLoadPolicy, 7),
    ("extension", ProcessExtensionPointDisablePolicy, 1),
    ("handles", ProcessStrictHandleCheckPolicy, 3),
];

// SAFETY: types alone, called in `Maker::make` and nowhere else: these
// functions' signatures as their documentation has them.
type Make = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type MakeSized = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type GetClass = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// What is asked of `mfplat.dll`, looked up once.
#[derive(Clone, Copy)]
struct Platform {
    media_type: Make,
    memory: MakeSized,
    sample: Make,
}

/// The system's decoders, their DLLs loaded.
pub(crate) struct Decoders {
    platform: Platform,
    video: IClassFactory,
    sound: IClassFactory,
}

/// Closes the process's doors for good and loads the decoders, in the
/// order the design has: nothing of a page's may be read before this
/// returned, or at all if it fails.
pub(crate) fn close_doors() -> std::io::Result<Decoders> {
    if !closed(NO_GRAPHICS_CALLS) && !left_open("graphics") {
        return Err(std::io::Error::other("the graphics calls are open"));
    }
    for (name, door, flags) in DOORS {
        if left_open(name) {
            continue;
        }
        // SAFETY: each of these policies is a `u32` of flags, alive for
        // the call, its size given.
        let closed = unsafe {
            SetProcessMitigationPolicy(door, (&raw const flags).cast(), size_of::<u32>())
        };
        if closed == 0 {
            return Err(last_error());
        }
    }
    #[cfg(feature = "codec-faults")]
    if left_open("started") {
        starts_media()?;
    }
    let decoders = Decoders::load()?;
    if !left_open("integrity") {
        lower_integrity()?;
    }
    #[cfg(feature = "codec-faults")]
    if std::env::args().any(|argument| argument.starts_with("--left-open=")) {
        let graphics = ("graphics", NO_GRAPHICS_CALLS.0, NO_GRAPHICS_CALLS.1);
        let doors = DOORS.into_iter().chain([graphics]);
        let open = doors.filter(|(_, door, flags)| !closed((*door, *flags)));
        let open: Vec<&str> = open.map(|(name, ..)| name).collect();
        eprintln!("open by the system's word: {open:?}");
    }
    Ok(decoders)
}

/// `MFStartup`, for the comparison of `--left-open=started`.
#[cfg(feature = "codec-faults")]
fn starts_media() -> std::io::Result<()> {
    // SAFETY: a type alone, as `mfapi.h` declares the function.
    type Start = unsafe extern "system" fn(u32, u32) -> HRESULT;
    let start = function("mfplat.dll", c"MFStartup")?;
    // SAFETY: not null, and given the signature its documentation has. It
    // takes no pointer: the version of Windows 7 and later, no sockets.
    let started = unsafe { std::mem::transmute::<*const c_void, Start>(start)(0x0002_0070, 1) };
    eprintln!("MFStartup: {started:?}");
    Ok(())
}

/// What Windows answers to the three questions its decoder seems to ask
/// for ever in our container on build 26100: a feature's setting, all of
/// them at once, and to be told of a change. Each status, and the time of
/// one. Asked in a start of its own (`--ask`), which decodes nothing and
/// ends at once: no decoder finds what they leave behind.
#[cfg(feature = "codec-faults")]
pub(crate) fn asks() {
    // SAFETY: types alone, the signatures these functions' callers use.
    type Query = unsafe extern "system" fn(u32, u32, *mut u64, *mut [u32; 3]) -> i32;
    type All = unsafe extern "system" fn(u32, *const u64, u32, *mut u64, u32, *mut u32) -> i32;
    // SAFETY: types alone, and a function that does nothing.
    type Told = unsafe extern "system" fn(*mut c_void);
    type Tell = unsafe extern "system" fn(Told, *mut c_void, *mut u64, *mut *mut c_void) -> i32;
    unsafe extern "system" fn told(_: *mut c_void) {}
    const TIMES: u32 = 20;
    /// `SystemFeatureConfigurationSectionInformation`.
    const SECTIONS: u32 = 211;
    let said = |name: &str, status: i32, began: std::time::Instant| {
        let each = began.elapsed().as_secs_f64() * 1e6 / f64::from(TIMES);
        println!("asked, {name}: {status:#010x}, {each:.1} us each");
    };
    let find = |name| function("ntdll.dll", name);
    if let Ok(query) = find(c"RtlQueryFeatureConfiguration") {
        let (mut stamp, mut found, mut status) = (0, [0; 3], 0);
        let began = std::time::Instant::now();
        for _ in 0..TIMES {
            // SAFETY: not null, and given the signature its callers use;
            // any number is a feature's; both results are ours to write.
            status = unsafe {
                std::mem::transmute::<*const c_void, Query>(query)(7, 1, &mut stamp, &mut found)
            };
        }
        said("one feature", status, began);
    }
    if let Ok(all) = find(c"NtQuerySystemInformationEx") {
        let (asked, mut found, mut length, mut status) = ([0u64; 3], [0u64; 10], 0, 0);
        let began = std::time::Instant::now();
        for _ in 0..TIMES {
            // SAFETY: not null, with its documented signature; both
            // buffers are of the sizes given. The sections it may give
            // stay open: a check's process ends soon.
            status = unsafe {
                std::mem::transmute::<*const c_void, All>(all)(
                    SECTIONS,
                    asked.as_ptr(),
                    24,
                    found.as_mut_ptr(),
                    80,
                    &mut length,
                )
            };
        }
        said("the sections", status, began);
    }
    if let Ok(tell) = find(c"RtlRegisterFeatureConfigurationChangeNotification") {
        let (mut stamp, mut handle, mut status) = (0, std::ptr::null_mut(), 0);
        let began = std::time::Instant::now();
        for _ in 0..TIMES {
            // SAFETY: not null, and given the signature its callers use;
            // `told` does nothing and lives as long as the process; both
            // results are ours to write.
            status = unsafe {
                std::mem::transmute::<*const c_void, Tell>(tell)(
                    told,
                    std::ptr::null_mut(),
                    &mut stamp,
                    &mut handle,
                )
            };
        }
        said("told of changes", status, began);
    }
}

/// One worker thread for `decoder`, for the comparison of
/// `--left-open=workers`: what the setting was, and what it is.
#[cfg(feature = "codec-faults")]
fn one_worker(decoder: &IMFTransform) {
    use ::windows::Win32::Media::MediaFoundation::CODECAPI_AVDecNumWorkerThreads as THREADS;
    // SAFETY: a live interface, its own attributes, a constant GUID.
    unsafe {
        let Ok(attributes) = decoder.GetAttributes() else {
            return eprintln!("worker threads: no attributes");
        };
        let before = attributes.GetUINT32(&THREADS);
        let set = attributes.SetUINT32(&THREADS, 1);
        let after = attributes.GetUINT32(&THREADS);
        eprintln!("worker threads: {before:?}, set to 1: {set:?}, now {after:?}");
    }
}

/// This process's integrity, down to untrusted: from here on it can
/// write to nothing the system labels.
fn lower_integrity() -> std::io::Result<()> {
    let own = own_token(TOKEN_ADJUST_DEFAULT | TOKEN_QUERY)?;
    set_integrity(&own, WinUntrustedLabelSid)
}

/// Whether a door is closed, as the system says.
fn closed((door, flags): (PROCESS_MITIGATION_POLICY, u32)) -> bool {
    let mut now = 0u32;
    // SAFETY: the pseudo-handle needs no closing; each policy is a
    // `u32`, ours to write, its size given.
    let read = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            door,
            (&raw mut now).cast(),
            size_of::<u32>(),
        )
    };
    read != 0 && now & flags == flags
}

/// The function `name` of a DLL of System32's; never null.
fn function(library: &str, name: &CStr) -> std::io::Result<*const c_void> {
    let library: Vec<u16> = library.encode_utf16().chain([0]).collect();
    // SAFETY: two NUL-terminated names we own; the DLL is searched for in
    // System32 alone, asked only if it is there, and never unloaded.
    let found = unsafe {
        let library = LoadLibraryExW(
            library.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if library.is_null() {
            None
        } else {
            GetProcAddress(library, name.as_ptr().cast())
        }
    };
    found
        .map(|function| function as *const c_void)
        .ok_or_else(last_error)
}

/// A function of the system's that makes an object, with what it takes.
#[derive(Clone, Copy)]
enum Maker {
    Plain(Make),
    Sized(MakeSized, u32),
    Class(GetClass, &'static GUID),
}

impl Maker {
    /// The object made, which the system itself is asked whether it is a
    /// `T`.
    fn make<T: Interface>(self) -> ::windows::core::Result<T> {
        let mut object = std::ptr::null_mut();
        // SAFETY: `Decoders::load` gave each function its signature;
        // `object` is ours to write, the GUIDs constants. An object of a
        // call that succeeded is counted once for us, and every one is an
        // `IUnknown`, which releases it.
        let object = unsafe {
            match self {
                Maker::Plain(make) => make(&mut object),
                Maker::Sized(make, size) => make(size, &mut object),
                Maker::Class(get, class) => get(class, &IUnknown::IID, &mut object),
            }
            .ok()?;
            if object.is_null() {
                return Err(E_POINTER.into());
            }
            IUnknown::from_raw(object)
        };
        object.cast()
    }
}

impl Decoders {
    fn load() -> std::io::Result<Decoders> {
        let media_type = function("mfplat.dll", c"MFCreateMediaType")?;
        let memory = function("mfplat.dll", c"MFCreateMemoryBuffer")?;
        let sample = function("mfplat.dll", c"MFCreateSample")?;
        let video = function("msmpeg2vdec.dll", c"DllGetClassObject")?;
        let sound = function("MSAudDecMFT.dll", c"DllGetClassObject")?;
        // SAFETY: none is null, and each is given the signature its
        // documentation has.
        let (platform, video, sound) = unsafe {
            let platform = Platform {
                media_type: std::mem::transmute::<*const c_void, Make>(media_type),
                memory: std::mem::transmute::<*const c_void, MakeSized>(memory),
                sample: std::mem::transmute::<*const c_void, Make>(sample),
            };
            let video = std::mem::transmute::<*const c_void, GetClass>(video);
            let sound = std::mem::transmute::<*const c_void, GetClass>(sound);
            (platform, video, sound)
        };
        let factory = |get, class| {
            Maker::Class(get, class)
                .make::<IClassFactory>()
                .map_err(std::io::Error::other)
        };
        Ok(Decoders {
            platform,
            video: factory(video, &CLSID_MSH264DecoderMFT)?,
            sound: factory(sound, &CLSID_MSAACDecMFT)?,
        })
    }
}

/// A buffer of Media Foundation's, its bytes in place: unlocked as this
/// goes, whatever failed before.
struct Locked<'b> {
    buffer: &'b IMFMediaBuffer,
    bytes: *mut u8,
    room: usize,
    length: usize,
}

impl<'b> Locked<'b> {
    fn new(buffer: &'b IMFMediaBuffer) -> Result<Locked<'b>, Failed> {
        let (mut bytes, mut room, mut length) = (std::ptr::null_mut(), 0, 0);
        // SAFETY: a live buffer; the three are ours to write.
        unsafe { buffer.Lock(&mut bytes, Some(&mut room), Some(&mut length)) }
            .map_err(|_| Failed)?;
        // Made before it is judged, so that one refused is unlocked too.
        let locked = Locked {
            buffer,
            bytes,
            room: room as usize,
            length: length as usize,
        };
        if locked.bytes.is_null() || locked.length > locked.room {
            return Err(Failed);
        }
        Ok(locked)
    }

    /// What the buffer says it holds.
    fn held(&self) -> &[u8] {
        // SAFETY: the pointer and the length are the decoder's word: not
        // null, and no more than the room the buffer says it has (`new`).
        // That it wrote all it says it holds, and writes none of it while
        // it is locked, is its word too: the process's doors are there for
        // one that lies. It stays locked while the slice lives, which
        // borrows this.
        unsafe { std::slice::from_raw_parts(self.bytes, self.length) }
    }

    /// Copies `data` in; refused if there is not the room.
    fn write(&mut self, data: &[u8]) -> Result<(), Failed> {
        if data.len() > self.room {
            return Err(Failed);
        }
        // SAFETY: the page's bytes, their length checked against the room
        // just above, into a buffer of our own making that is locked and
        // no part of `data`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.bytes, data.len()) };
        Ok(())
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: a live buffer, locked once in `new`; what was read of it
        // borrowed this, and is gone.
        let _ = unsafe { self.buffer.Unlock() };
    }
}

impl Platform {
    /// A sample with a buffer of `size` bytes: empty, for a decoder to
    /// fill, or holding a packet at its time.
    fn sample(self, size: u32, packet: Option<(&[u8], i64)>) -> Result<IMFSample, Failed> {
        let buffer: IMFMediaBuffer = Maker::Sized(self.memory, size).make().map_err(|_| Failed)?;
        let sample: IMFSample = Maker::Plain(self.sample).make().map_err(|_| Failed)?;
        if let Some((data, _)) = packet {
            Locked::new(&buffer)?.write(data)?;
        }
        // SAFETY: both are live and nobody else's yet; the buffer checks
        // the length against its own room; the sample counts the buffer.
        unsafe {
            match packet {
                Some((data, time)) => buffer
                    .SetCurrentLength(data.len() as u32)
                    .and_then(|()| sample.SetSampleTime(time)),
                None => Ok(()),
            }
            .and_then(|()| sample.AddBuffer(&buffer))
        }
        .map_err(|_| Failed)?;
        Ok(sample)
    }

    /// A sample that holds a copy of `data`.
    fn holding(self, data: &[u8], time: i64) -> Result<IMFSample, Failed> {
        let size = u32::try_from(data.len()).map_err(|_| Failed)?;
        self.sample(size, Some((data, time)))
    }

    /// A media type that says `values`.
    fn kind(self, values: &[(&GUID, Value)]) -> Result<IMFMediaType, Failed> {
        let kind: IMFMediaType = Maker::Plain(self.media_type).make().map_err(|_| Failed)?;
        for (key, value) in values {
            // SAFETY: a live type; the key and what is set are alive for
            // the call, which copies them.
            unsafe {
                match value {
                    Value::Id(id) => kind.SetGUID(*key, *id),
                    Value::Number(number) => kind.SetUINT32(*key, *number),
                    Value::Bytes(bytes) => kind.SetBlob(*key, bytes),
                }
            }
            .map_err(|_| Failed)?;
        }
        Ok(kind)
    }
}

/// What a media type may be told of a key.
enum Value<'a> {
    Id(&'a GUID),
    Number(u32),
    Bytes(&'a [u8]),
}

/// How a picture lies in the decoder's buffer, and what of it is shown.
#[derive(Clone, Copy)]
struct Shape {
    stride: usize,
    rows: usize,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    matrix: Matrix,
    full_range: bool,
}

#[derive(Clone, Copy)]
enum Given {
    Picture(Shape),
    Sound { rate: u32, channels: u16 },
}

/// One stream's decoder.
pub(crate) struct Transform {
    platform: Platform,
    transform: IMFTransform,
    /// H.264's setup; none for sound.
    avc: Option<Avc>,
    /// What its output is now, none before it says.
    given: Option<Given>,
    ended: bool,
}

/// How often in a row a decoder may say that its output changed.
const MAX_CHANGES: usize = 4;
/// The largest output buffer a decoder may ask for: the largest picture,
/// with room around it.
const MAX_OUTPUT: u32 = 32 << 20;

impl System for Decoders {
    type Decoder = Transform;

    fn open(&mut self, codec: Codec, setup: &[u8]) -> Result<Transform, Failed> {
        let (factory, avc, input) = match codec {
            Codec::H264 => {
                let avc = Avc::read(setup).ok_or(Failed)?;
                let either = MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32;
                let input = self.platform.kind(&[
                    (&MF_MT_MAJOR_TYPE, Value::Id(&MFMediaType_Video)),
                    (&MF_MT_SUBTYPE, Value::Id(&MFVideoFormat_H264)),
                    (&MF_MT_INTERLACE_MODE, Value::Number(either)),
                ])?;
                (&self.video, Some(avc), input)
            }
            Codec::Aac => {
                let aac = Aac::read(setup).ok_or(Failed)?;
                let channels = u32::from(aac.channels);
                // What follows `wfx` in a `HEAACWAVEINFO`: raw frames, no
                // level said, then the config itself.
                let mut data = vec![0, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                data.extend_from_slice(setup);
                let input = self.platform.kind(&[
                    (&MF_MT_MAJOR_TYPE, Value::Id(&MFMediaType_Audio)),
                    (&MF_MT_SUBTYPE, Value::Id(&MFAudioFormat_AAC)),
                    (&MF_MT_AAC_PAYLOAD_TYPE, Value::Number(0)),
                    (&MF_MT_AUDIO_BITS_PER_SAMPLE, Value::Number(16)),
                    (&MF_MT_AUDIO_SAMPLES_PER_SECOND, Value::Number(aac.rate)),
                    (&MF_MT_AUDIO_NUM_CHANNELS, Value::Number(channels)),
                    (&MF_MT_USER_DATA, Value::Bytes(&data)),
                ])?;
                (&self.sound, None, input)
            }
        };
        // SAFETY: a live factory, asked for one object, not aggregated; a
        // live type.
        let transform: ::windows::core::Result<IMFTransform> = unsafe {
            factory
                .CreateInstance(None)
                .inspect(|_made: &IMFTransform| {
                    #[cfg(feature = "codec-faults")]
                    if codec == Codec::H264 && left_open("workers") {
                        one_worker(_made);
                    }
                })
                .and_then(|made: IMFTransform| made.SetInputType(0, &input, 0).map(|()| made))
        };
        let mut opened = Transform {
            platform: self.platform,
            transform: transform.map_err(|_| Failed)?,
            avc,
            given: None,
            ended: false,
        };
        opened.settle()?;
        opened.tell(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
        opened.tell(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
        Ok(opened)
    }
}

impl Transform {
    fn tell(
        &self,
        message: ::windows::Win32::Media::MediaFoundation::MFT_MESSAGE_TYPE,
    ) -> Result<(), Failed> {
        // SAFETY: a live interface; none of the messages used has a
        // parameter.
        unsafe { self.transform.ProcessMessage(message, 0) }.map_err(|_| Failed)
    }

    /// Takes the first output type offered that is ours: NV12, or
    /// samples as `f32`.
    fn settle(&mut self) -> Result<(), Failed> {
        let wanted = if self.avc.is_some() {
            MFVideoFormat_NV12
        } else {
            MFAudioFormat_Float
        };
        for index in 0..64 {
            // SAFETY: a live interface, which errs past its last type; the
            // GUID is a constant.
            let (offered, kind) = unsafe {
                self.transform
                    .GetOutputAvailableType(0, index)
                    .and_then(|offered| offered.GetGUID(&MF_MT_SUBTYPE).map(|kind| (offered, kind)))
            }
            .map_err(|_| Failed)?;
            if kind != wanted {
                continue;
            }
            // SAFETY: a live interface, and a type it offered.
            unsafe { self.transform.SetOutputType(0, &offered, 0) }.map_err(|_| Failed)?;
            self.given = Some(if self.avc.is_some() {
                Given::Picture(shape(&offered)?)
            } else {
                Given::Sound {
                    rate: number(&offered, &MF_MT_AUDIO_SAMPLES_PER_SECOND)
                        .and_then(|rate| rate.try_into().ok())
                        .ok_or(Failed)?,
                    channels: number(&offered, &MF_MT_AUDIO_NUM_CHANNELS)
                        .and_then(|channels| channels.try_into().ok())
                        .ok_or(Failed)?,
                }
            });
            return Ok(());
        }
        Err(Failed)
    }

    /// The decoder's next sample; `None` when it wants a packet.
    fn sample(&mut self) -> Result<Option<IMFSample>, Failed> {
        for _ in 0..=MAX_CHANGES {
            // SAFETY: a live interface.
            let info = unsafe { self.transform.GetOutputStreamInfo(0) }.map_err(|_| Failed)?;
            let own = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            // Neither decoder asks for its buffer to be aligned (measured,
            // Windows 10): one that did would be given what it did not ask.
            if info.cbSize > MAX_OUTPUT || info.cbAlignment > 1 {
                return Err(Failed);
            }
            let room = if own {
                None
            } else {
                Some(self.platform.sample(info.cbSize.max(1), None)?)
            };
            let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(room),
                ..Default::default()
            }];
            let mut status = 0;
            // SAFETY: one stream's buffer, with a sample of the size the
            // decoder asked for or none where it gives its own; both out
            // values are ours.
            let result = unsafe { self.transform.ProcessOutput(0, &mut outputs, &mut status) };
            // Ours again before anything can fail: these two are the only
            // objects that no drop would release.
            let [output] = outputs;
            let sample = ManuallyDrop::into_inner(output.pSample);
            drop(ManuallyDrop::into_inner(output.pEvents));
            match result {
                Ok(()) => return Ok(sample),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.settle()?,
                Err(_) => return Err(Failed),
            }
        }
        Err(Failed)
    }
}

impl Decoder for Transform {
    fn put(&mut self, time: i64, key: bool, data: &[u8]) -> Result<bool, Failed> {
        let sample = match &self.avc {
            Some(avc) => {
                let data = avc.packet(data, key).ok_or(Failed)?;
                self.platform.holding(&data, time)?
            }
            None => self.platform.holding(data, time)?,
        };
        if self.ended {
            self.tell(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
            self.ended = false;
        }
        // SAFETY: a live interface, and a sample nothing else writes.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(true),
            Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
            Err(_) => Err(Failed),
        }
    }

    fn take(&mut self) -> Result<Option<Output>, Failed> {
        let Some(sample) = self.sample()? else {
            return Ok(None);
        };
        let given = self.given.ok_or(Failed)?;
        // SAFETY: a live sample, which only this thread has.
        let (time, buffer) =
            unsafe { (sample.GetSampleTime(), sample.ConvertToContiguousBuffer()) };
        let time = time.map_err(|_| Failed)?;
        let buffer = buffer.map_err(|_| Failed)?;
        let locked = Locked::new(&buffer)?;
        let data = locked.held();
        Ok(Some(match given {
            Given::Picture(shape) => Output::Picture {
                time,
                width: shape.width as u32,
                height: shape.height as u32,
                matrix: shape.matrix,
                full_range: shape.full_range,
                data: shape.shown(data)?,
            },
            Given::Sound { rate, channels } => Output::Sound {
                time,
                rate,
                channels,
                data: data.to_vec(),
            },
        }))
    }

    fn end(&mut self) -> Result<(), Failed> {
        self.ended = true;
        self.tell(MFT_MESSAGE_NOTIFY_END_OF_STREAM)?;
        self.tell(MFT_MESSAGE_COMMAND_DRAIN)
    }

    fn flush(&mut self) -> Result<(), Failed> {
        self.tell(MFT_MESSAGE_COMMAND_FLUSH)
    }
}

/// A number an output type says, of 32 bits or of 64.
fn number(kind: &IMFMediaType, key: &GUID) -> Option<u64> {
    // SAFETY: a live type, which errs for a value of another kind; the
    // GUID is a constant.
    unsafe {
        kind.GetUINT32(key)
            .map(u64::from)
            .or_else(|_| kind.GetUINT64(key))
    }
    .ok()
}

/// The `MFVideoArea` an output type says is shown: two offsets, each a
/// fraction and a whole, then the size.
fn shown_area(kind: &IMFMediaType) -> Option<[u8; 16]> {
    let (mut area, mut length) = ([0u8; 16], 0);
    // SAFETY: a live type; the buffer is ours and its length goes with it:
    // a longer value is an error, not written.
    let said = unsafe {
        kind.GetBlob(
            &MF_MT_MINIMUM_DISPLAY_APERTURE,
            &mut area,
            Some(&mut length),
        )
    };
    (said.is_ok() && length as usize == area.len()).then_some(area)
}

/// What an output type says of its pictures.
fn shape(kind: &IMFMediaType) -> Result<Shape, Failed> {
    let size = number(kind, &MF_MT_FRAME_SIZE).ok_or(Failed)?;
    let (coded, rows) = ((size >> 32) as usize, size as u32 as usize);
    // A negative one is for pictures from the bottom up, which NV12 is not.
    let stride = number(kind, &MF_MT_DEFAULT_STRIDE).map_or(coded, |stride| stride as usize);
    let said = shown_area(kind);
    let area = said.unwrap_or_default();
    let half = |at: usize| usize::from(u16::from_le_bytes([area[at], area[at + 1]]));
    let whole = |at: usize| {
        u32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]]) as usize
    };
    let (left, top, width, height) = if said.is_some() {
        // The chroma is of two pixels each way.
        (half(2) & !1, half(6) & !1, whole(8), whole(12))
    } else {
        (0, 0, coded, rows)
    };
    let matrix = match number(kind, &MF_MT_YUV_MATRIX).map(|matrix| matrix as i32) {
        Some(matrix) if matrix == MFVideoTransferMatrix_BT709.0 => Matrix::Bt709,
        Some(matrix) if matrix == MFVideoTransferMatrix_BT601.0 => Matrix::Bt601,
        Some(4 | 5) => Matrix::Bt2020,
        // Unsaid: as browsers take it, by the size.
        _ if height >= 720 => Matrix::Bt709,
        _ => Matrix::Bt601,
    };
    let range = number(kind, &MF_MT_VIDEO_NOMINAL_RANGE);
    let shape = Shape {
        stride,
        rows,
        left,
        top,
        width,
        height,
        matrix,
        full_range: range == Some(MFNominalRange_0_255.0 as u64),
    };
    shape.within(coded)
}

impl Shape {
    /// This shape, if a picture `coded` wide may have it: what is shown
    /// inside of it, and no larger than a picture may be.
    fn within(self, coded: usize) -> Result<Shape, Failed> {
        // Every size a `u32` at most, so that no sum of these overflows.
        let inside = self.left + self.width <= coded
            && self.top + self.height <= self.rows
            && coded <= self.stride;
        let shown = (1..=MAX_WIDTH as usize).contains(&self.width)
            && (1..=MAX_HEIGHT as usize).contains(&self.height);
        if inside && shown && self.stride <= 1 << 16 && self.rows <= 1 << 16 {
            Ok(self)
        } else {
            Err(Failed)
        }
    }

    /// The shown part of a picture, with no padding.
    fn shown(&self, data: &[u8]) -> Result<Vec<u8>, Failed> {
        let chroma = self.width.div_ceil(2) * 2;
        // The last row's end, before any room is taken for them all.
        let last = self.rows + self.top / 2 + self.height.div_ceil(2) - 1;
        if data.len() < last * self.stride + self.left + chroma {
            return Err(Failed);
        }
        let mut out =
            Vec::with_capacity(self.width * self.height + chroma * self.height.div_ceil(2));
        let mut rows = |from: usize, left: usize, width: usize, count: usize| {
            for row in from..from + count {
                let at = row * self.stride + left;
                out.extend_from_slice(data.get(at..at + width).ok_or(Failed)?);
            }
            Ok(())
        };
        rows(self.top, self.left, self.width, self.height)?;
        rows(
            self.rows + self.top / 2,
            self.left,
            chroma,
            self.height.div_ceil(2),
        )?;
        Ok(out)
    }
}

/// What the process may still do behind its doors, for
/// `--check-processes codec`: each by its name, `refused` or not.
pub(crate) fn probe_doors() -> Vec<(&'static str, String)> {
    let shut = DOORS
        .into_iter()
        .all(|(_, door, flags)| closed((door, flags)));
    // The DLL the graphics calls are made through does not start.
    let draws = !closed(NO_GRAPHICS_CALLS) || function("user32.dll", c"GetDC").is_ok();
    // SAFETY: a page of the system's choosing, never used and freed once.
    let runs_new_code = unsafe {
        let page = VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        );
        if !page.is_null() {
            VirtualFree(page, 0, MEM_RELEASE);
        }
        !page.is_null()
    };
    let said = |refused: bool| if refused { "refused" } else { "allowed" }.to_owned();
    vec![
        ("a door open again", said(shut)),
        ("the kernel's graphics calls", said(!draws)),
        ("code made at run time", said(!runs_new_code)),
        (
            "the user's registry, written",
            said(!writes_registry(false)),
        ),
        (
            "its container's registry, written",
            said(!writes_registry(true)),
        ),
    ]
}

/// Whether a key can be made in the user's registry, or its container's
/// own: one that can is gone when it is closed.
fn writes_registry(container: bool) -> bool {
    let mut root = HKEY_CURRENT_USER;
    if container {
        // SAFETY: `root` is ours to write; the key it gives is closed at
        // the process's end, soon.
        let found = unsafe { GetAppContainerRegistryLocation(KEY_WRITE | KEY_READ, &mut root) };
        if found < 0 {
            return false;
        }
    }
    let name: Vec<u16> = "silver-sandbox-probe\0".encode_utf16().collect();
    let mut key = std::ptr::null_mut();
    // SAFETY: a key of the user's or the one just opened, a
    // NUL-terminated name we own, `key` ours to write; what was made under
    // the name is deleted at once.
    unsafe {
        let made = RegCreateKeyExW(
            root,
            name.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        if made == 0 {
            RegDeleteKeyW(root, name.as_ptr());
        }
        made == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All of a picture shown, its rows with no padding.
    fn whole(width: usize, height: usize) -> Shape {
        Shape {
            stride: width,
            rows: height,
            left: 0,
            top: 0,
            width,
            height,
            matrix: Matrix::Bt601,
            full_range: false,
        }
    }

    #[test]
    fn a_picture_is_what_is_shown_of_it() {
        // 4 by 2 of an 8 by 4 one, two in and two down, 10 bytes a row.
        let shape = Shape {
            stride: 10,
            rows: 4,
            left: 2,
            top: 2,
            ..whole(4, 2)
        };
        let shape = shape.within(8).expect("a shape that may be");
        let data: Vec<u8> = (0..60).collect();
        let shown = [22, 23, 24, 25, 32, 33, 34, 35, 52, 53, 54, 55];
        assert_eq!(shape.shown(&data).as_deref(), Ok(&shown[..]));
        // To its last byte, and not one less.
        assert_eq!(shape.shown(&data[..56]).as_deref(), Ok(&shown[..]));
        assert_eq!(shape.shown(&data[..55]), Err(Failed));
    }

    /// Room for one of these would end the process.
    #[test]
    fn a_picture_the_decoder_did_not_give_takes_no_room() {
        assert_eq!(whole(1 << 31, 1 << 31).shown(&[0; 64]), Err(Failed));
    }

    #[test]
    fn a_shape_larger_than_a_picture_may_be_is_refused() {
        let (width, height) = (MAX_WIDTH as usize, MAX_HEIGHT as usize);
        let is = |shape: Shape, coded| shape.within(coded).is_ok();
        assert!(is(whole(width, height), width));
        assert!(!is(whole(width + 1, height), width + 1));
        assert!(!is(whole(width, height + 1), width));
        assert!(!is(whole(0, height), 0));
        assert!(!is(whole(width, 0), width));
        // Shown past what is coded, or coded past a row.
        assert!(!is(whole(64, 64), 63));
        assert!(!is(whole(64, 64), 65));
        let below = Shape {
            top: 2,
            ..whole(64, 64)
        };
        assert!(!is(below, 64));
    }
}
