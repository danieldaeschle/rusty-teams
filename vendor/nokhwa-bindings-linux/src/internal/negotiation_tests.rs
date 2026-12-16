use super::*;
use std::cell::Cell;
use v4l::{format::Description, FrameInterval, FrameSize};

struct Camera {
    format: Cell<Format>,
    fps: Cell<u32>,
}

impl Camera {
    fn new(fourcc: &[u8; 4], fps: u32) -> Self {
        Self {
            format: Cell::new(Format::new(1280, 720, FourCC::new(fourcc))),
            fps: Cell::new(fps),
        }
    }
}

impl Capture for Camera {
    fn format(&self) -> io::Result<Format> {
        Ok(self.format.get())
    }

    fn set_format(&self, format: &Format) -> io::Result<Format> {
        let current = self.format.get();
        assert_ne!(
            (current.width, current.height, current.fourcc),
            (format.width, format.height, format.fourcc),
            "already using the requested format"
        );
        self.format.set(*format);
        // Drivers can reset the frame interval when the format changes.
        self.fps.set(15);
        Ok(*format)
    }

    fn params(&self) -> io::Result<Parameters> {
        Ok(Parameters::with_fps(self.fps.get()))
    }

    fn set_params(&self, params: &Parameters) -> io::Result<Parameters> {
        assert_eq!(params.interval.numerator, 1);
        assert_ne!(self.fps.get(), params.interval.denominator);
        self.fps.set(params.interval.denominator);
        Ok(*params)
    }

    fn enum_formats(&self) -> io::Result<Vec<Description>> {
        unreachable!()
    }

    fn enum_framesizes(&self, _: FourCC) -> io::Result<Vec<FrameSize>> {
        unreachable!()
    }

    fn enum_frameintervals(&self, _: FourCC, _: u32, _: u32) -> io::Result<Vec<FrameInterval>> {
        unreachable!()
    }
}

#[test]
fn switches_from_unsupported_h264_to_mjpeg_at_the_same_resolution() {
    let camera = Camera::new(b"H264", 30);
    let requested = CameraFormat::new_from(1280, 720, FrameFormat::MJPEG, 30);
    assert!(get_device_format(&camera).is_err());
    configure_format(&camera, requested).unwrap();
    assert_eq!(get_device_format(&camera).unwrap(), requested);
}

#[test]
fn restores_the_requested_rate_after_a_resolution_change() {
    let camera = Camera::new(b"MJPG", 30);
    let requested = CameraFormat::new_from(640, 360, FrameFormat::MJPEG, 30);
    configure_format(&camera, requested).unwrap();
    assert_eq!(get_device_format(&camera).unwrap(), requested);
}

#[test]
fn leaves_matching_settings_alone() {
    let camera = Camera::new(b"YUYV", 30);
    let requested = CameraFormat::new_from(1280, 720, FrameFormat::YUYV, 30);
    configure_format(&camera, requested).unwrap();
    assert_eq!(get_device_format(&camera).unwrap(), requested);
}
