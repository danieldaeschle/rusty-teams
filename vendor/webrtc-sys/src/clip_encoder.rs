#[cxx::bridge(namespace = "livekit_ffi")]
pub mod ffi {
    pub struct ClipFrame {
        pub time_ms: u32,
        pub key: bool,
        /// Annex B: every part starts with `00 00 01` or `00 00 00 01`.
        pub data: Vec<u8>,
    }

    unsafe extern "C++" {
        include!("livekit/clip_encoder.h");

        type ClipEncoder;

        /// Null when nothing on this machine encodes H.264 in this size.
        fn new_clip_encoder(
            width: u32,
            height: u32,
            fps: u32,
            kilobits: u32,
        ) -> UniquePtr<ClipEncoder>;

        /// I420 planes, every line with its padding.
        #[allow(clippy::too_many_arguments)]
        fn encode(
            self: Pin<&mut ClipEncoder>,
            y: &[u8],
            u: &[u8],
            v: &[u8],
            stride_y: u32,
            stride_uv: u32,
            width: u32,
            height: u32,
            time_ms: u32,
            key: bool,
        ) -> bool;

        /// What is finished by now. A hardware encoder hands a frame over later.
        fn take(self: Pin<&mut ClipEncoder>) -> Vec<ClipFrame>;
    }
}

// SAFETY: an encoder belongs to no thread, and `&mut` keeps two calls apart.
unsafe impl Send for ffi::ClipEncoder {}
