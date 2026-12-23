//! The guest's sound on the Mac, through Audio Queue Services: an output queue on the
//! system's default output device (which it follows when the user picks another) and an
//! input queue on the default input device.
//!
//! Each output plays the guest's speakers for it, up to 7.1, and says which they are to the
//! queue (`kAudioQueueProperty_ChannelLayout`), so Core Audio places them on the device's. The
//! guest's outputs use the speakers of the default output device: its preferred channel
//! layout (`kAudioDevicePropertyPreferredChannelLayout`). Core Audio's listeners on the
//! default output device and on that device's layout report each change; nothing is read on a
//! timer.

use std::ffi::c_void;
use std::sync::Mutex;

use crate::audio::{
    AudioDevice, CaptureSink, DeviceFormat, OutputWatch, Playback, Recording, Renderer, SampleType,
    SharedBuffer, SpeakerLayout, SpeakerSink,
};

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(
        format: *const StreamDescription,
        callback: extern "C" fn(*mut c_void, *mut c_void, *mut QueueBuffer),
        user_data: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        queue: *mut *mut c_void,
    ) -> i32;
    fn AudioQueueNewInput(
        format: *const StreamDescription,
        callback: extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut QueueBuffer,
            *const c_void,
            u32,
            *const c_void,
        ),
        user_data: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        queue: *mut *mut c_void,
    ) -> i32;
    fn AudioQueueAllocateBuffer(
        queue: *mut c_void,
        bytes: u32,
        buffer: *mut *mut QueueBuffer,
    ) -> i32;
    fn AudioQueueEnqueueBuffer(
        queue: *mut c_void,
        buffer: *mut QueueBuffer,
        packet_descriptions: u32,
        descriptions: *const c_void,
    ) -> i32;
    fn AudioQueueStart(queue: *mut c_void, start_time: *const c_void) -> i32;
    fn AudioQueueStop(queue: *mut c_void, immediate: u8) -> i32;
    fn AudioQueueDispose(queue: *mut c_void, immediate: u8) -> i32;
    fn AudioQueueSetProperty(queue: *mut c_void, id: u32, data: *const c_void, size: u32) -> i32;
}

#[repr(C)]
struct StreamDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct QueueBuffer {
    capacity: u32,
    data: *mut c_void,
    byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

/// `kAudioFormatLinearPCM`.
const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const FLAG_FLOAT: u32 = 1;
const FLAG_SIGNED_INTEGER: u32 = 4;
const FLAG_PACKED: u32 = 8;
/// Buffers of 10 ms at 48 kHz, three of them: about 20 ms of the device's own delay.
const BUFFER_FRAMES: u32 = 480;
const BUFFERS: usize = 3;

/// The output format of a stream playing `speakers`: the guest's rate, one channel for each
/// speaker, in 32-bit float, the Mac's own sample type, which the renderer converts to.
fn output_format(speakers: SpeakerLayout) -> DeviceFormat {
    DeviceFormat {
        sample_rate: 48_000,
        channels: speakers.channels() as u16,
        sample: SampleType::F32,
    }
}

fn description(format: DeviceFormat) -> StreamDescription {
    let bytes_per_frame = format.bytes_per_frame() as u32;
    let (flags, bits) = match format.sample {
        SampleType::F32 => (FLAG_FLOAT | FLAG_PACKED, 32),
        SampleType::I16 => (FLAG_SIGNED_INTEGER | FLAG_PACKED, 16),
    };
    StreamDescription {
        sample_rate: f64::from(format.sample_rate),
        format_id: LINEAR_PCM,
        format_flags: flags,
        bytes_per_packet: bytes_per_frame,
        frames_per_packet: 1,
        bytes_per_frame,
        channels_per_frame: u32::from(format.channels),
        bits_per_channel: bits,
        reserved: 0,
    }
}

extern "C" fn fill(user: *mut c_void, queue: *mut c_void, buffer: *mut QueueBuffer) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let renderer = &mut *(user as *mut Renderer);
        let buffer = &mut *buffer;
        let out = std::slice::from_raw_parts_mut(buffer.data as *mut u8, buffer.capacity as usize);
        renderer.render(out);
        buffer.byte_size = buffer.capacity;
        AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null());
    }));
}

extern "C" fn captured(
    user: *mut c_void,
    queue: *mut c_void,
    buffer: *mut QueueBuffer,
    _start: *const c_void,
    _packets: u32,
    _descriptions: *const c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let sink = &mut *(user as *mut CaptureSink);
        let buffer = &mut *buffer;
        let data = std::slice::from_raw_parts(buffer.data as *const u8, buffer.byte_size as usize);
        // Whole frames only: four bytes each.
        let whole = data.len() - data.len() % 4;
        if whole > 0 {
            sink(&data[..whole]);
        }
        AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null());
    }));
}

fn check(status: i32, what: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{what} failed (Core Audio status {status})"))
    }
}

struct Queue<T> {
    queue: *mut c_void,
    /// What the callback reads, freed after the queue is disposed of.
    user: *mut T,
}

// The queue and its callback state are used by Core Audio's thread and dropped here once.
unsafe impl<T> Send for Queue<T> {}

impl<T> Drop for Queue<T> {
    fn drop(&mut self) {
        unsafe {
            AudioQueueStop(self.queue, 1);
            AudioQueueDispose(self.queue, 1);
            drop(Box::from_raw(self.user));
        }
    }
}

impl Playback for Queue<Renderer> {
    fn device_frames(&self) -> u32 {
        BUFFER_FRAMES * BUFFERS as u32
    }
}

impl Recording for Queue<CaptureSink> {
    fn device_frames(&self) -> u32 {
        BUFFER_FRAMES * BUFFERS as u32
    }
}

unsafe fn prime(
    queue: *mut c_void,
    bytes: u32,
    each: impl Fn(*mut QueueBuffer),
) -> Result<(), String> {
    for _ in 0..BUFFERS {
        let mut buffer: *mut QueueBuffer = std::ptr::null_mut();
        check(
            AudioQueueAllocateBuffer(queue, bytes, &mut buffer),
            "making a sound buffer",
        )?;
        each(buffer);
    }
    Ok(())
}

/// `kAudioQueueProperty_ChannelLayout`.
const QUEUE_CHANNEL_LAYOUT: u32 = u32::from_be_bytes(*b"aqcl");
/// `kAudioChannelLayoutTag_UseChannelDescriptions`, `kAudioChannelLayoutTag_UseChannelBitmap`.
const TAG_DESCRIPTIONS: u32 = 0;
const TAG_BITMAP: u32 = 1 << 16;

/// `AudioChannelLayout` with no channel descriptions: a layout named by its bitmap. Core
/// Audio's channel bits are the same speakers, in the same order, as the guest's.
/// Only Core Audio reads its fields.
#[repr(C)]
#[allow(dead_code)]
struct ChannelLayout {
    tag: u32,
    bitmap: u32,
    descriptions: u32,
}

impl ChannelLayout {
    fn of(speakers: SpeakerLayout) -> ChannelLayout {
        ChannelLayout {
            tag: TAG_BITMAP,
            bitmap: speakers.mask(),
            descriptions: 0,
        }
    }
}

/// Bytes before the first channel description of an `AudioChannelLayout`, and the size of
/// one (`AudioChannelDescription`: the label, the flags and three coordinates).
const LAYOUT_HEADER: usize = 12;
const DESCRIPTION_BYTES: usize = 20;

/// `kAudioChannelLabel_RearSurroundLeft`, `_RearSurroundRight`, `_Mono`.
const LABEL_REAR_LEFT: u32 = 33;
const LABEL_REAR_RIGHT: u32 = 34;
const LABEL_MONO: u32 = 42;

/// The speakers of a device's channel layout, as Core Audio returns it (`AudioChannelLayout`,
/// its descriptions following it). A layout named by a tag alone gives its channel count's
/// usual speakers; a label with no such speaker (the height and ambisonic channels) is left
/// out.
fn speakers_of_layout(bytes: &[u8]) -> SpeakerLayout {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map_or(0, |b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
    };
    let tag = word(0);
    if tag == TAG_BITMAP {
        return SpeakerLayout::from_mask(word(4));
    }
    if tag != TAG_DESCRIPTIONS {
        // The low half of a layout tag is its channel count.
        return SpeakerLayout::positional((tag & 0xffff) as u16);
    }
    let count = word(8) as usize;
    let labels: Vec<u32> = (0..count)
        .map(|i| LAYOUT_HEADER + i * DESCRIPTION_BYTES)
        .filter(|&at| at + DESCRIPTION_BYTES <= bytes.len())
        .map(word)
        .collect();
    // With rear speakers named apart, the surround pair is the side pair (Core Audio's 7.1).
    let rear = labels
        .iter()
        .any(|&l| l == LABEL_REAR_LEFT || l == LABEL_REAR_RIGHT);
    let mask = labels.iter().fold(0, |mask, &label| {
        mask | match label {
            5 if rear => SpeakerLayout::SIDE_LEFT,
            6 if rear => SpeakerLayout::SIDE_RIGHT,
            // Left, right, centre, LFE, left and right surround, left and right of centre,
            // centre surround, left and right surround direct: the channel bits' own order.
            1..=11 => 1 << (label - 1),
            LABEL_REAR_LEFT => SpeakerLayout::BACK_LEFT,
            LABEL_REAR_RIGHT => SpeakerLayout::BACK_RIGHT,
            LABEL_MONO => SpeakerLayout::FRONT_CENTER,
            _ => 0,
        }
    });
    SpeakerLayout::from_mask(mask)
}

/// `AudioObjectPropertyAddress`. The one declaration of Core Audio's property calls in the host:
/// the Mac's volume ([`crate::app_audio`]) uses these too, since two declarations of one C
/// function must agree.
#[repr(C)]
pub(crate) struct PropertyAddress {
    pub(crate) selector: u32,
    pub(crate) scope: u32,
    pub(crate) element: u32,
}

/// `AudioObjectPropertyListenerProc`.
pub(crate) type ListenerProc = extern "C" fn(u32, u32, *const PropertyAddress, *mut c_void) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    pub(crate) fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const PropertyAddress,
        listener: ListenerProc,
        client: *mut c_void,
    ) -> i32;
    pub(crate) fn AudioObjectRemovePropertyListener(
        object: u32,
        address: *const PropertyAddress,
        listener: ListenerProc,
        client: *mut c_void,
    ) -> i32;
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

/// `kAudioObjectSystemObject`.
const SYSTEM: u32 = 1;
/// `kAudioHardwarePropertyDefaultOutputDevice`.
const DEFAULT_OUTPUT: u32 = u32::from_be_bytes(*b"dOut");
/// `kAudioDevicePropertyPreferredChannelLayout`.
const PREFERRED_LAYOUT: u32 = u32::from_be_bytes(*b"srnd");
/// `kAudioObjectPropertyScopeGlobal`, `kAudioDevicePropertyScopeOutput`.
const SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
/// `kAudioObjectPropertyElementMain`.
const ELEMENT_MAIN: u32 = 0;

const DEFAULT_OUTPUT_ADDRESS: PropertyAddress = PropertyAddress {
    selector: DEFAULT_OUTPUT,
    scope: SCOPE_GLOBAL,
    element: ELEMENT_MAIN,
};
const LAYOUT_ADDRESS: PropertyAddress = PropertyAddress {
    selector: PREFERRED_LAYOUT,
    scope: SCOPE_OUTPUT,
    element: ELEMENT_MAIN,
};

fn default_output() -> Result<u32, String> {
    let mut device = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: a value of the property's size for Core Audio to fill.
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            &DEFAULT_OUTPUT_ADDRESS,
            0,
            std::ptr::null(),
            &mut size,
            (&mut device as *mut u32).cast(),
        )
    };
    check(status, "reading the default output device")?;
    if device == 0 {
        return Err("the Mac has no output device".into());
    }
    Ok(device)
}

/// The speakers of `device`'s preferred channel layout.
fn device_speakers(device: u32) -> Result<SpeakerLayout, String> {
    let mut size = 0u32;
    // SAFETY: a place for the size.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(device, &LAYOUT_ADDRESS, 0, std::ptr::null(), &mut size)
    };
    check(
        status,
        "reading the size of the output device's channel layout",
    )?;
    // Words, so the layout's fields are aligned as Core Audio writes them.
    let mut words = vec![0u32; (size as usize).div_ceil(4).max(3)];
    let mut size = (words.len() * 4) as u32;
    // SAFETY: a buffer of `size` bytes for Core Audio to fill.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &LAYOUT_ADDRESS,
            0,
            std::ptr::null(),
            &mut size,
            words.as_mut_ptr().cast(),
        )
    };
    check(status, "reading the output device's channel layout")?;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    Ok(speakers_of_layout(
        &bytes[..(size as usize).min(bytes.len())],
    ))
}

/// What the listeners share: where the speakers go, and the device whose layout is listened
/// to.
struct Listening {
    changed: SpeakerSink,
    device: Mutex<Option<u32>>,
}

impl Listening {
    fn client(&self) -> *mut c_void {
        self as *const Listening as *mut c_void
    }

    /// Listens to the default output device's layout, and no longer to the one before, then
    /// reports the default device's speakers.
    fn follow(&self) {
        let now = default_output().ok();
        {
            let mut device = self.device.lock().unwrap_or_else(|e| e.into_inner());
            if *device != now {
                if let Some(old) = *device {
                    // SAFETY: the listener this watch added with the same client.
                    unsafe {
                        AudioObjectRemovePropertyListener(
                            old,
                            &LAYOUT_ADDRESS,
                            heard,
                            self.client(),
                        )
                    };
                }
                *device = now.filter(|&new| {
                    // SAFETY: an address that outlives the call, and a client that outlives
                    // the listener (removed before it is dropped).
                    unsafe {
                        AudioObjectAddPropertyListener(new, &LAYOUT_ADDRESS, heard, self.client())
                            == 0
                    }
                });
            }
        }
        if let Some(device) = now {
            match device_speakers(device) {
                Ok(speakers) => (self.changed)(speakers),
                Err(why) => eprintln!("sound: the output device's speakers cannot be read: {why}"),
            }
        }
    }
}

extern "C" fn heard(_: u32, _: u32, _: *const PropertyAddress, client: *mut c_void) -> i32 {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the state a `SpeakerWatch` boxed, which lives until its listeners are
        // removed.
        let listening = unsafe { &*(client as *const Listening) };
        listening.follow();
    });
    0
}

/// Core Audio's listeners for the default output device and for its channel layout. Dropping
/// it removes them.
struct SpeakerWatch {
    listening: Box<Listening>,
}

impl OutputWatch for SpeakerWatch {}

impl SpeakerWatch {
    fn start(changed: SpeakerSink) -> Result<SpeakerWatch, String> {
        let watch = SpeakerWatch {
            listening: Box::new(Listening {
                changed,
                device: Mutex::new(None),
            }),
        };
        // SAFETY: an address that outlives the call, and a client that outlives the listener.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                SYSTEM,
                &DEFAULT_OUTPUT_ADDRESS,
                heard,
                watch.listening.client(),
            )
        };
        check(status, "listening for the default output device")?;
        watch.listening.follow();
        Ok(watch)
    }
}

impl Drop for SpeakerWatch {
    fn drop(&mut self) {
        let client = self.listening.client();
        // SAFETY: the listeners this watch added with the same client.
        unsafe {
            AudioObjectRemovePropertyListener(SYSTEM, &DEFAULT_OUTPUT_ADDRESS, heard, client);
            let device = self
                .listening
                .device
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(device) = *device {
                AudioObjectRemovePropertyListener(device, &LAYOUT_ADDRESS, heard, client);
            }
        }
    }
}

/// The Mac's default sound devices, lent by the subsystem `subsystem` (its short name, which
/// macOS lists the program by and the user is told to allow).
#[derive(Debug)]
pub struct CoreAudio {
    subsystem: &'static str,
}

impl CoreAudio {
    pub fn new(subsystem: &'static str) -> CoreAudio {
        CoreAudio { subsystem }
    }
}

impl AudioDevice for CoreAudio {
    fn play(&self, _name: &str, source: SharedBuffer) -> Result<Box<dyn Playback>, String> {
        // The queue plays the output's own speakers, so each channel goes to its speaker as it
        // is, and Core Audio places them on the device's.
        let speakers = source.lock().layout();
        let format = output_format(speakers);
        let renderer = Box::into_raw(Box::new(Renderer::with_speakers(format, speakers, source)?));
        unsafe {
            let mut queue: *mut c_void = std::ptr::null_mut();
            let status = AudioQueueNewOutput(
                &description(format),
                fill,
                renderer as *mut c_void,
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut queue,
            );
            if status != 0 {
                drop(Box::from_raw(renderer));
                return Err(format!(
                    "the Mac's sound output could not be opened (Core Audio status {status})"
                ));
            }
            let playing = Queue {
                queue,
                user: renderer,
            };
            let layout = ChannelLayout::of(speakers);
            check(
                AudioQueueSetProperty(
                    queue,
                    QUEUE_CHANNEL_LAYOUT,
                    (&layout as *const ChannelLayout).cast(),
                    std::mem::size_of::<ChannelLayout>() as u32,
                ),
                "naming the sound output's speakers",
            )?;
            let bytes = BUFFER_FRAMES * format.bytes_per_frame() as u32;
            prime(queue, bytes, |buffer| {
                fill(renderer as *mut c_void, queue, buffer)
            })?;
            check(
                AudioQueueStart(queue, std::ptr::null()),
                "starting the sound output",
            )?;
            Ok(Box::new(playing))
        }
    }

    fn output_speakers(&self) -> SpeakerLayout {
        default_output()
            .and_then(device_speakers)
            .unwrap_or_else(|why| {
                eprintln!(
                    "sound: the output device's speakers cannot be read, so the guest plays \
                     stereo: {why}"
                );
                SpeakerLayout::STEREO
            })
    }

    fn watch_output(&self, changed: SpeakerSink) -> Result<Box<dyn OutputWatch>, String> {
        Ok(Box::new(SpeakerWatch::start(changed)?))
    }

    fn record(&self, _name: &str, sink: CaptureSink) -> Result<Box<dyn Recording>, String> {
        // The first recording asks the user, and waits for the answer.
        dsx_base::permissions::ask(dsx_base::permissions::Device::Microphone, self.subsystem)?;
        let format = DeviceFormat {
            sample_rate: 48_000,
            channels: 2,
            sample: SampleType::I16,
        };
        let user = Box::into_raw(Box::new(sink));
        unsafe {
            let mut queue: *mut c_void = std::ptr::null_mut();
            let status = AudioQueueNewInput(
                &description(format),
                captured,
                user as *mut c_void,
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut queue,
            );
            if status != 0 {
                drop(Box::from_raw(user));
                return Err(format!(
                    "the Mac's microphone could not be opened: the user may not have allowed {} \
                     to use it, in System Settings, Privacy & Security, Microphone (Core Audio \
                     status {status})",
                    self.subsystem
                ));
            }
            let recording = Queue { queue, user };
            let bytes = BUFFER_FRAMES * format.bytes_per_frame() as u32;
            prime(queue, bytes, |buffer| {
                AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null());
            })?;
            check(
                AudioQueueStart(queue, std::ptr::null()),
                "starting the microphone",
            )?;
            Ok(Box::new(recording))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `AudioChannelLayout` with channel descriptions of `labels`.
    fn described(labels: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for word in [TAG_DESCRIPTIONS, 0, labels.len() as u32] {
            bytes.extend_from_slice(&word.to_ne_bytes());
        }
        for &label in labels {
            bytes.extend_from_slice(&label.to_ne_bytes());
            bytes.extend_from_slice(&[0; DESCRIPTION_BYTES - 4]);
        }
        bytes
    }

    #[test]
    fn fr54_the_hosts_layout_is_understood() {
        // L R C LFE Ls Rs: 5.1.
        assert_eq!(
            speakers_of_layout(&described(&[1, 2, 3, 4, 5, 6])),
            SpeakerLayout::SURROUND_5_1
        );
        // L R C LFE Ls Rs Rls Rrs: Core Audio's 7.1, whose surround pair is at the sides.
        assert_eq!(
            speakers_of_layout(&described(&[1, 2, 3, 4, 5, 6, 33, 34])),
            SpeakerLayout::SURROUND_7_1
        );
        assert_eq!(speakers_of_layout(&described(&[42])), SpeakerLayout::MONO);
        // A height channel is no speaker the guest has.
        assert_eq!(
            speakers_of_layout(&described(&[1, 2, 49])),
            SpeakerLayout::STEREO
        );
        let bitmap = ChannelLayout::of(SpeakerLayout::SURROUND_7_1);
        let mut bytes = Vec::new();
        for word in [bitmap.tag, bitmap.bitmap, bitmap.descriptions] {
            bytes.extend_from_slice(&word.to_ne_bytes());
        }
        assert_eq!(speakers_of_layout(&bytes), SpeakerLayout::SURROUND_7_1);
        // kAudioChannelLayoutTag_Stereo: (101 << 16) | 2.
        let tagged = ((101u32 << 16) | 2).to_ne_bytes();
        let mut bytes = tagged.to_vec();
        bytes.extend_from_slice(&[0; 8]);
        assert_eq!(speakers_of_layout(&bytes), SpeakerLayout::STEREO);
    }

    #[test]
    fn fr54_the_output_opens_with_its_layout() {
        let format = output_format(SpeakerLayout::SURROUND_7_1);
        assert_eq!(format.channels, 8);
        assert_eq!(description(format).channels_per_frame, 8);
        assert_eq!(description(format).bytes_per_frame, 32);
        let layout = ChannelLayout::of(SpeakerLayout::SURROUND_7_1);
        assert_eq!((layout.tag, layout.bitmap), (TAG_BITMAP, 0x63f));
        assert_eq!(std::mem::size_of::<ChannelLayout>(), LAYOUT_HEADER);
    }
}
