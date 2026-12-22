//! Mermaid diagrams for the Markdown preview.
//!
//! mermaid-rs-renderer 0.3.1 can overflow the stack on some input (1jehuang/mermaid-rs-renderer#166),
//! which no `catch_unwind` stops, so the app renders in a child process of itself and treats any
//! crash or hang as a failed diagram.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};
use mermaid_rs_renderer::{ParseError, RenderOptions, Theme, render_strict};
use resvg::{tiny_skia, usvg};

pub const RENDER_FLAG: &str = "--render-mermaid";
pub const DARK_ARGUMENT: &str = "dark";
/// The child's exit code for a diagram the renderer refused; its message is on stderr.
const REFUSED_CODE: i32 = 3;
/// The child's exit code when it hits its memory limit.
const MEMORY_CODE: i32 = 4;
const TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);
const FONT_FAMILY: &str = "Google Sans Flex";
const FONTS: [&[u8]; 2] = [
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-Regular.ttf"),
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-SemiBold.ttf"),
];
/// Drawn at twice the size for sharp text on a dense screen.
const PIXEL_SCALE: f32 = 2.;
/// The child may hold this much memory; the largest diagram measured (~300 nodes) needed 16 MB.
const CHILD_MEMORY: isize = 256 * 1024 * 1024;
/// The SVG the child may write; the largest measured was 0.5 MB.
const MAX_SVG: u64 = 4 * 1024 * 1024;
const MAX_STDERR: u64 = 64 * 1024;
/// The preview shows at most ~1100 points wide; twice that.
const MAX_WIDTH: f32 = 2200.;
/// About 16 MB of pixels per diagram or picture.
const MAX_PIXELS: f32 = 4_000_000.;

/// Why a diagram is not shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagramError {
    /// The renderer refused the source; its message says where.
    Refused(String),
    /// The renderer crashed, hung or could not start.
    Failed,
}

/// A drawn diagram or picture, shown as large as the dialog allows but never larger than it is.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// The size to draw at, in logical pixels.
    pub width: f32,
    pub height: f32,
}

/// The system allocator, plus a cap on the bytes in use once `limit_memory` turns it on. The parent
/// never does, so it pays one atomic load per call. Past the cap the child exits with `MEMORY_CODE` right
/// in the allocator (an abort could open the OS crash reporter), and `interpret` reads that as a failed diagram.
pub struct LimitedAlloc {
    limited: AtomicBool,
    /// Signed: memory allocated before the limit turned on is freed after it.
    used: AtomicIsize,
    limit: isize,
}

impl LimitedAlloc {
    pub const fn new(limit: isize) -> Self {
        LimitedAlloc {
            limited: AtomicBool::new(false),
            used: AtomicIsize::new(0),
            limit,
        }
    }

    pub fn limit_memory(&self) {
        self.limited.store(true, Ordering::Relaxed);
    }

    /// Counts `change` bytes more (or fewer, when negative); false when that passes the limit.
    fn count(&self, change: isize) -> bool {
        if !self.limited.load(Ordering::Relaxed) {
            return true;
        }
        let used = self.used.fetch_add(change, Ordering::Relaxed) + change;
        if change > 0 && used > self.limit {
            self.used.fetch_sub(change, Ordering::Relaxed);
            return false;
        }
        true
    }
}

/// Ends the process at once: `std::process::exit` would run cleanup that allocates, from inside the allocator.
fn exit_over_memory() -> ! {
    #[cfg(unix)]
    unsafe {
        libc::_exit(MEMORY_CODE)
    }
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" {
            fn TerminateProcess(process: isize, code: u32) -> i32;
        }
        // -1 is the pseudo handle of the current process.
        TerminateProcess(-1, MEMORY_CODE as u32);
        // The call does not return on success.
        loop {}
    }
}

// SAFETY: every call delegates to `System` with the arguments it was given.
unsafe impl GlobalAlloc for LimitedAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.count(layout.size() as isize) {
            exit_over_memory();
        }
        let pointer = unsafe { System.alloc(layout) };
        if pointer.is_null() {
            self.count(-(layout.size() as isize));
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !self.count(layout.size() as isize) {
            exit_over_memory();
        }
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if pointer.is_null() {
            self.count(-(layout.size() as isize));
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        self.count(-(layout.size() as isize));
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let change = new_size as isize - layout.size() as isize;
        if !self.count(change) {
            exit_over_memory();
        }
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if moved.is_null() {
            self.count(-change);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: LimitedAlloc = LimitedAlloc::new(CHILD_MEMORY);

/// Where the renderer keeps the font it measures text with, under `cache_home`. Without a file there
/// it searches the system's fonts for `FONT_FAMILY`, and a machine without it measures with another font.
/// shortcut: copies the renderer's private font-cache layout; switch to a font API if the crate adds one.
fn seed_font_cache(cache_home: &Path) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("v2-font-family-case:{FONT_FAMILY}").hash(&mut hasher);
    let hash = hasher.finish();
    let folder = cache_home.join("mmdr").join("font-cache");
    let _ = std::fs::create_dir_all(&folder);
    for (name, content) in [
        (format!("{hash:x}.font"), FONTS[0]),
        (format!("{hash:x}.meta"), b"0"),
    ] {
        let path = folder.join(&name);
        if !path.exists() {
            // Written aside and renamed, so a child killed mid-write leaves no half font behind.
            let part = folder.join(format!("{name}.{}.part", std::process::id()));
            if std::fs::write(&part, content).is_err() || std::fs::rename(&part, &path).is_err() {
                let _ = std::fs::remove_file(part);
            }
        }
    }
}

/// Entry of the child process: Mermaid source on stdin, SVG on stdout.
pub fn run_child(dark: bool) -> ! {
    ALLOCATOR.limit_memory();
    if let Some(cache_home) = std::env::var_os("XDG_CACHE_HOME") {
        seed_font_cache(Path::new(&cache_home));
    }
    let mut source = String::new();
    if std::io::stdin().read_to_string(&mut source).is_err() {
        std::process::exit(1);
    }
    match render_strict(&source, options(dark)) {
        Ok(svg) => {
            let written = std::io::stdout().write_all(svg.as_bytes());
            std::process::exit(i32::from(written.is_err()));
        }
        Err(error) => {
            eprint!("{}", message(&error, &source));
            std::process::exit(REFUSED_CODE);
        }
    }
}

/// The renderer reports main-parser errors as "unexpected token '<first line>' at 1:1; expected
/// <reason>", which points at the wrong place; keep only the reason. Positions from its validator stay.
fn message(error: &ParseError, source: &str) -> String {
    let first_line = source.lines().map(str::trim).find(|line| !line.is_empty());
    match error {
        ParseError::UnexpectedToken {
            line: 1,
            col: 1,
            found,
            expected,
        } if Some(found.as_str()) == first_line => expected.clone(),
        _ => error.to_string(),
    }
}

fn options(dark: bool) -> RenderOptions {
    let mut theme = if dark { Theme::dark() } else { Theme::modern() };
    theme.font_family = FONT_FAMILY.to_owned();
    RenderOptions {
        theme,
        ..RenderOptions::default()
    }
}

/// Blocking: starts the child, so call it off the UI thread.
pub fn render(source: &str, dark: bool) -> Result<Picture, DiagramError> {
    let svg = render_svg_in_child(source, dark)?;
    rasterize(&svg).ok_or(DiagramError::Failed)
}

fn render_svg_in_child(source: &str, dark: bool) -> Result<String, DiagramError> {
    let executable = std::env::current_exe().map_err(|_| DiagramError::Failed)?;
    let mut command = Command::new(executable);
    command
        .arg(RENDER_FLAG)
        .args(dark.then_some(DARK_ARGUMENT))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dirs) = store::account::process().dirs() {
        command.env("XDG_CACHE_HOME", dirs.cache_dir().join("mermaid"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|_| DiagramError::Failed)?;
    let mut stdin = child.stdin.take().ok_or(DiagramError::Failed)?;
    let (mut stdout, mut stderr) = (
        child.stdout.take().ok_or(DiagramError::Failed)?,
        child.stderr.take().ok_or(DiagramError::Failed)?,
    );
    let source = source.to_owned();
    // On their own threads so a child stuck before reading or after writing cannot block the wait below.
    std::thread::spawn(move || stdin.write_all(source.as_bytes()));
    // One byte past the cap, so `interpret` can tell an SVG that is too big from one that just fits.
    let out = std::thread::spawn(move || read_all(&mut stdout, MAX_SVG + 1));
    let err = std::thread::spawn(move || read_all(&mut stderr, MAX_STDERR));
    let deadline = Instant::now() + TIMEOUT;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    interpret(
        code,
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    )
}

fn read_all(reader: &mut impl Read, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = reader.take(limit).read_to_end(&mut bytes);
    bytes
}

/// A normal exit gives the SVG, the refusal code gives the renderer's message, and anything else
/// (a signal, a crash code, a timeout kill) is a failure.
fn interpret(code: Option<i32>, stdout: Vec<u8>, stderr: Vec<u8>) -> Result<String, DiagramError> {
    match code {
        Some(0) => String::from_utf8(stdout)
            .ok()
            .filter(|svg| !svg.is_empty() && svg.len() as u64 <= MAX_SVG)
            .ok_or(DiagramError::Failed),
        Some(REFUSED_CODE) => Err(DiagramError::Refused(
            // The message can echo a whole source line; keep the row short.
            String::from_utf8_lossy(&stderr)
                .trim()
                .chars()
                .take(200)
                .collect(),
        )),
        _ => Err(DiagramError::Failed),
    }
}

fn svg_options() -> &'static usvg::Options<'static> {
    static OPTIONS: OnceLock<usvg::Options<'static>> = OnceLock::new();
    OPTIONS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        for font in FONTS {
            fonts.load_font_data(font.to_vec());
        }
        usvg::Options {
            font_family: FONT_FAMILY.to_owned(),
            fontdb: Arc::new(fonts),
            // Diagrams come from shared files: an <image href> must never read a local or UNC path.
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                resolve_string: Box::new(|_, _| None),
            },
            ..usvg::Options::default()
        }
    })
}

/// The scale, at most `max`, that keeps an image within the shared width and pixel limits.
pub fn raster_scale(width: f32, height: f32, max: f32) -> f32 {
    max.min(MAX_WIDTH / width)
        .min((MAX_PIXELS / (width * height)).sqrt())
}

fn rasterize(svg: &str) -> Option<Picture> {
    let tree = usvg::Tree::from_str(svg, svg_options()).ok()?;
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if !(width >= 1. && height >= 1.) {
        return None;
    }
    let scale = raster_scale(width, height, PIXEL_SCALE);
    let mut pixmap = tiny_skia::Pixmap::new(
        (width * scale).ceil() as u32,
        (height * scale).ceil() as u32,
    )?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let (pixel_width, pixel_height) = (pixmap.width(), pixmap.height());
    let mut pixels = pixmap.take();
    // GPUI wants BGRA, premultiplied: tiny-skia's RGBA is premultiplied already.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let image = RgbaImage::from_raw(pixel_width, pixel_height, pixels)?;
    Some(Picture {
        image: Arc::new(RenderImage::new(vec![Frame::new(image)])),
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_href_never_reads_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let png = directory.path().join("dot.png");
        let pixmap = tiny_skia::Pixmap::new(1, 1).unwrap();
        std::fs::write(&png, pixmap.encode_png().unwrap()).unwrap();
        let path = png.to_str().unwrap();
        let defaults = usvg::Options::default();
        assert!((defaults.image_href_resolver.resolve_string)(path, &defaults).is_some());
        let options = svg_options();
        assert!((options.image_href_resolver.resolve_string)(path, options).is_none());
    }

    #[test]
    fn raster_scale_caps_width_and_pixel_count() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.01, "{a} vs {b}");
        near(raster_scale(600., 400., 2.), 2.);
        near(raster_scale(3000., 600., 2.), 2200. / 3000.);
        near(raster_scale(5000., 5000., 2.), 0.4);
        near(raster_scale(800., 6000., 2.), (4e6_f32 / 4.8e6).sqrt());
        near(raster_scale(1170., 2532., 1.), 1.);
    }

    #[test]
    fn exit_codes_map_to_the_outcome() {
        assert_eq!(
            interpret(Some(0), b"<svg/>".to_vec(), vec![]),
            Ok("<svg/>".to_owned())
        );
        assert_eq!(
            interpret(Some(0), vec![], vec![]),
            Err(DiagramError::Failed)
        );
        assert_eq!(
            interpret(Some(REFUSED_CODE), vec![], b" bad line 2\n".to_vec()),
            Err(DiagramError::Refused("bad line 2".to_owned()))
        );
        for code in [Some(1), Some(-1073741571), None] {
            assert_eq!(interpret(code, vec![], vec![]), Err(DiagramError::Failed));
        }
    }

    #[test]
    fn an_svg_over_the_cap_fails_and_one_at_the_cap_passes() {
        let svg = |size: u64| vec![b'a'; size as usize];
        assert!(interpret(Some(0), svg(MAX_SVG), vec![]).is_ok());
        assert_eq!(
            interpret(Some(0), svg(MAX_SVG + 1), vec![]),
            Err(DiagramError::Failed)
        );
        assert_eq!(read_all(&mut std::io::repeat(b'a'), 5).len(), 5);
    }

    #[test]
    fn allocations_past_the_limit_fail_only_once_it_is_on() {
        // `count` decides; the exit past the limit is covered by the child test in tests/mermaid_child.rs.
        let alloc = LimitedAlloc::new(1000);
        assert!(alloc.count(5000), "no limit yet");
        alloc.limit_memory();
        assert!(alloc.count(600));
        assert!(!alloc.count(600));
        assert!(alloc.count(300), "a refused count is not kept");
        assert!(alloc.count(-900));
        assert!(alloc.count(1000), "freeing gives the room back");
        assert!(alloc.count(-1000));
        // Freed after the limit turned on, so the count goes negative rather than wrapping.
        assert!(alloc.count(-5000));
    }

    /// Dark pixels exist only if the labels were drawn: the node fill is light and the
    /// borders and lines are mid grey.
    fn label_pixels(svg: &str, ink: [u8; 3]) -> usize {
        let diagram = rasterize(svg).expect("rasterizes");
        let bytes = diagram.image.as_bytes(0).expect("one frame");
        bytes
            .chunks_exact(4)
            .filter(|pixel| (0..3).all(|channel| pixel[2 - channel].abs_diff(ink[channel]) < 24))
            .count()
    }

    #[test]
    fn flowchart_labels_are_drawn_in_both_themes() {
        for (dark, ink) in [(false, [0x0f, 0x17, 0x2a]), (true, [0xe0, 0xdf, 0xdf])] {
            let svg = render_strict("flowchart LR\n  A[Start] --> B[Finish]\n", options(dark))
                .expect("valid diagram");
            assert!(label_pixels(&svg, ink) > 50, "dark: {dark}");
        }
    }

    #[test]
    fn the_fallback_position_is_dropped_from_errors() {
        let source = "flowchart TD\n  A --> B\n  B -->";
        let error = render_strict(source, options(false)).unwrap_err();
        let text = message(&error, source);
        assert!(!text.contains("1:1"), "{text}");
        assert!(text.contains("B -->"), "{text}");

        let source = "flowchart TD\n  subgraph s\n  A --> B";
        let error = render_strict(source, options(false)).unwrap_err();
        assert_eq!(message(&error, source), error.to_string());
    }
}
