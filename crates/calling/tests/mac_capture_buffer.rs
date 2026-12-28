//! WebRTC announces twice the room it has when it records stereo (#1862).
#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr::null_mut;

// Links WebRTC, and with it the replaced AudioToolbox function.
extern crate calling;

#[repr(C)]
struct Format {
    sample_rate: f64,
    format_id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}

#[repr(C)]
struct BufferList {
    count: u32,
    buffer: Buffer,
}

type InputProc =
    extern "C" fn(*mut c_void, *mut u32, *mut BufferList, *mut *mut c_void, *mut c_void) -> i32;

unsafe extern "C" {
    fn AudioConverterNew(
        from: *const Format,
        to: *const Format,
        converter: *mut *mut c_void,
    ) -> i32;
    fn AudioConverterDispose(converter: *mut c_void) -> i32;
    fn AudioConverterFillComplexBuffer(
        converter: *mut c_void,
        input: InputProc,
        user_data: *mut c_void,
        packets: *mut u32,
        output: *mut BufferList,
        descriptions: *mut c_void,
    ) -> i32;
}

const FRAMES: usize = 480;
const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const PACKED_FLOAT: u32 = 1 | 8;
const PACKED_INTEGER: u32 = 4 | 8;

fn stereo(flags: u32, sample_bytes: u32) -> Format {
    Format {
        sample_rate: 48_000.,
        format_id: LINEAR_PCM,
        flags,
        bytes_per_packet: 2 * sample_bytes,
        frames_per_packet: 1,
        bytes_per_frame: 2 * sample_bytes,
        channels: 2,
        bits_per_channel: 8 * sample_bytes,
        reserved: 0,
    }
}

extern "C" fn half_loud(
    _: *mut c_void,
    packets: *mut u32,
    input: *mut BufferList,
    _: *mut *mut c_void,
    samples: *mut c_void,
) -> i32 {
    unsafe {
        *packets = (*packets).min(FRAMES as u32);
        (*input).buffer.channels = 2;
        (*input).buffer.bytes = *packets * 8;
        (*input).buffer.data = samples;
    }
    0
}

#[test]
fn stereo_recording_stays_inside_its_buffer() {
    let room = FRAMES * 2 * size_of::<i16>();
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let mut samples = vec![0.5f32; FRAMES * 2];
    unsafe {
        let pages = libc::mmap(
            null_mut(),
            2 * page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        assert_ne!(pages, libc::MAP_FAILED);
        // Nothing can be touched behind the buffer.
        assert_eq!(
            libc::mprotect(pages.byte_add(page), page, libc::PROT_NONE),
            0
        );
        let recorded = pages.byte_add(page - room);

        let mut converter = null_mut();
        assert_eq!(
            AudioConverterNew(
                &stereo(PACKED_FLOAT, 4),
                &stereo(PACKED_INTEGER, 2),
                &mut converter
            ),
            0
        );
        let mut packets = FRAMES as u32;
        let mut output = BufferList {
            count: 1,
            buffer: Buffer {
                channels: 2,
                bytes: 2 * room as u32,
                data: recorded,
            },
        };
        let status = AudioConverterFillComplexBuffer(
            converter,
            half_loud,
            samples.as_mut_ptr().cast(),
            &mut packets,
            &mut output,
            null_mut(),
        );
        assert_eq!(status, 0);
        assert_eq!(packets as usize, FRAMES);
        let recorded = std::slice::from_raw_parts(recorded.cast::<i16>(), FRAMES * 2);
        assert!(
            recorded
                .iter()
                .all(|sample| (16_000..=16_500).contains(sample)),
            "{:?}",
            &recorded[..8]
        );
        AudioConverterDispose(converter);
        libc::munmap(pages, 2 * page);
    }
}
