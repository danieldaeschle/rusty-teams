use std::ffi::{CStr, CString, c_char, c_double, c_int, c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;

use libloading::Library;

#[cfg(target_os = "macos")]
fn library_candidates() -> Vec<PathBuf> {
    macos_library_paths(std::env::current_exe().ok().as_deref())
}

#[cfg(windows)]
fn library_candidates() -> Vec<PathBuf> {
    vec![PathBuf::from("libmpv-2.dll"), PathBuf::from("mpv-2.dll")]
}

#[cfg(not(any(target_os = "macos", windows)))]
fn library_candidates() -> Vec<PathBuf> {
    vec![PathBuf::from("libmpv.so.2"), PathBuf::from("libmpv.so")]
}

/// Absolute-only `libmpv` paths on macOS so `dlopen` never searches the
/// current working directory in unsigned or ad-hoc signed builds.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn macos_library_paths(exe: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(4);
    if let Some(contents) = exe
        .filter(|path| path.is_absolute())
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        paths.push(contents.join("Frameworks/libmpv.2.dylib"));
    }
    paths.push(PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib"));
    paths.push(PathBuf::from("/usr/local/lib/libmpv.2.dylib"));
    paths.push(PathBuf::from("/opt/local/lib/libmpv.2.dylib"));
    paths
}

/// mpv 0.36 (API 2.1): has the software render API and `current-tracks/video/demux-rotation`.
const MIN_API_VERSION: c_ulong = (2 << 16) | 1;

// Values from mpv's client.h and render.h, which are a stable ABI.
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_PROPERTY_CHANGE: c_int = 22;
const EVENT_HOOK: c_int = 25;

const END_FILE_REASON_ERROR: c_int = 4;
const END_FILE_REASON_REDIRECT: c_int = 5;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_SW_SIZE: c_int = 17;
const RENDER_PARAM_SW_FORMAT: c_int = 18;
const RENDER_PARAM_SW_STRIDE: c_int = 19;
const RENDER_PARAM_SW_POINTER: c_int = 20;
const RENDER_API_TYPE_SW: &CStr = c"sw";
const RENDER_UPDATE_FRAME: u64 = 1;
/// Bytes B, G, R, A per pixel: the layout GPUI's `RenderImage` expects.
const SW_FORMAT: &CStr = c"bgra";

#[repr(C)]
struct RawHandle {
    _opaque: [u8; 0],
}

#[repr(C)]
struct RawRenderContext {
    _opaque: [u8; 0],
}

#[repr(C)]
struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct RawEventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

/// The leading fields of `mpv_event_end_file`; the later ones are never read.
#[repr(C)]
struct RawEventEndFile {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct RawEventHook {
    name: *const c_char,
    id: u64,
}

#[repr(C)]
struct RawRenderParam {
    kind: c_int,
    data: *mut c_void,
}

type Callback = unsafe extern "C" fn(*mut c_void);

struct Api {
    create: unsafe extern "C" fn() -> *mut RawHandle,
    initialize: unsafe extern "C" fn(*mut RawHandle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut RawHandle),
    free: unsafe extern "C" fn(*mut c_void),
    set_option_string: unsafe extern "C" fn(*mut RawHandle, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut RawHandle, *mut *const c_char) -> c_int,
    set_property: unsafe extern "C" fn(*mut RawHandle, *const c_char, c_int, *mut c_void) -> c_int,
    set_property_string:
        unsafe extern "C" fn(*mut RawHandle, *const c_char, *const c_char) -> c_int,
    get_property: unsafe extern "C" fn(*mut RawHandle, *const c_char, c_int, *mut c_void) -> c_int,
    get_property_string: unsafe extern "C" fn(*mut RawHandle, *const c_char) -> *mut c_char,
    observe_property: unsafe extern "C" fn(*mut RawHandle, u64, *const c_char, c_int) -> c_int,
    hook_add: unsafe extern "C" fn(*mut RawHandle, u64, *const c_char, c_int) -> c_int,
    hook_continue: unsafe extern "C" fn(*mut RawHandle, u64) -> c_int,
    wait_event: unsafe extern "C" fn(*mut RawHandle, c_double) -> *mut RawEvent,
    set_wakeup_callback: unsafe extern "C" fn(*mut RawHandle, Option<Callback>, *mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    render_context_create: unsafe extern "C" fn(
        *mut *mut RawRenderContext,
        *mut RawHandle,
        *mut RawRenderParam,
    ) -> c_int,
    render_context_set_update_callback:
        unsafe extern "C" fn(*mut RawRenderContext, Option<Callback>, *mut c_void),
    render_context_update: unsafe extern "C" fn(*mut RawRenderContext) -> u64,
    render_context_render:
        unsafe extern "C" fn(*mut RawRenderContext, *mut RawRenderParam) -> c_int,
    render_context_report_swap: unsafe extern "C" fn(*mut RawRenderContext),
    render_context_free: unsafe extern "C" fn(*mut RawRenderContext),
    /// Keeps the code behind the function pointers above mapped.
    _library: Library,
}

impl Api {
    fn open(path: &Path) -> Result<Self, String> {
        // SAFETY: loading libmpv runs its library initializers, which have no
        // preconditions. The library lives in `_library` as long as the
        // function pointers copied out of it below.
        let library = unsafe { open_library(path) }.map_err(|error| error.to_string())?;
        macro_rules! symbol {
            ($name:literal) => {
                // SAFETY: the field each symbol is stored in spells out the C
                // prototype from mpv's client.h or render.h.
                *unsafe { library.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|error| error.to_string())?
            };
        }
        let client_api_version: unsafe extern "C" fn() -> c_ulong =
            symbol!("mpv_client_api_version");
        // SAFETY: mpv_client_api_version has no preconditions.
        let version = unsafe { client_api_version() };
        if version < MIN_API_VERSION {
            return Err(format!(
                "API version {}.{} is older than 2.1",
                version >> 16,
                version & 0xffff
            ));
        }
        Ok(Self {
            create: symbol!("mpv_create"),
            initialize: symbol!("mpv_initialize"),
            terminate_destroy: symbol!("mpv_terminate_destroy"),
            free: symbol!("mpv_free"),
            set_option_string: symbol!("mpv_set_option_string"),
            command: symbol!("mpv_command"),
            set_property: symbol!("mpv_set_property"),
            set_property_string: symbol!("mpv_set_property_string"),
            get_property: symbol!("mpv_get_property"),
            get_property_string: symbol!("mpv_get_property_string"),
            observe_property: symbol!("mpv_observe_property"),
            hook_add: symbol!("mpv_hook_add"),
            hook_continue: symbol!("mpv_hook_continue"),
            wait_event: symbol!("mpv_wait_event"),
            set_wakeup_callback: symbol!("mpv_set_wakeup_callback"),
            error_string: symbol!("mpv_error_string"),
            render_context_create: symbol!("mpv_render_context_create"),
            render_context_set_update_callback: symbol!("mpv_render_context_set_update_callback"),
            render_context_update: symbol!("mpv_render_context_update"),
            render_context_render: symbol!("mpv_render_context_render"),
            render_context_report_swap: symbol!("mpv_render_context_report_swap"),
            render_context_free: symbol!("mpv_render_context_free"),
            _library: library,
        })
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: mpv_error_string takes any value and returns a static,
        // NUL-terminated string.
        let text = unsafe { CStr::from_ptr((self.error_string)(code)) };
        text.to_string_lossy().into_owned()
    }

    fn check(&self, code: c_int) -> Result<(), String> {
        if code >= 0 {
            Ok(())
        } else {
            Err(self.error(code))
        }
    }
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        library_candidates()
            .iter()
            .find_map(|path| match Api::open(path) {
                Ok(api) => Some(api),
                Err(error) => {
                    log::debug!("video player: {} not loaded: {error}", path.display());
                    None
                }
            })
    })
    .as_ref()
}

pub(super) fn available() -> bool {
    api().is_some()
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Format {
    Flag,
    Int,
    Double,
}

impl Format {
    fn raw(self) -> c_int {
        match self {
            Self::Flag => FORMAT_FLAG,
            Self::Int => FORMAT_INT64,
            Self::Double => FORMAT_DOUBLE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Value {
    Flag(bool),
    Int(i64),
    Double(f64),
    Unavailable,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Event {
    Shutdown,
    Failed(String),
    Redirected,
    Hook { tag: u64, id: u64 },
    Property { id: u64, value: Value },
    Other,
}

/// Runs on a libmpv thread. It must return quickly, must not panic and must
/// not call into libmpv.
pub(super) type Waker = Box<dyn Fn() + Send + Sync>;

pub(super) struct Client {
    api: &'static Api,
    handle: NonNull<RawHandle>,
    render: Option<NonNull<RawRenderContext>>,
    /// Raw pointers so libmpv's callbacks keep valid provenance until `Drop`
    /// reclaims them after `mpv_terminate_destroy`.
    wakers: Vec<*mut Waker>,
}

// SAFETY: a libmpv handle may be used from any thread. `Client` is moved to
// the worker thread once and used only there.
unsafe impl Send for Client {}

impl Client {
    pub(super) fn create() -> Result<Self, String> {
        let api = api().ok_or("libmpv is not installed")?;
        use_c_numeric_locale();
        // SAFETY: mpv_create has no preconditions and returns null on failure.
        let handle = NonNull::new(unsafe { (api.create)() }).ok_or("libmpv could not start")?;
        Ok(Self {
            api,
            handle,
            render: None,
            wakers: Vec::new(),
        })
    }

    fn raw(&self) -> *mut RawHandle {
        self.handle.as_ptr()
    }

    pub(super) fn set_option(&self, name: &CStr, value: &CStr) -> Result<(), String> {
        // SAFETY: the handle is live and both strings are NUL-terminated.
        let code =
            unsafe { (self.api.set_option_string)(self.raw(), name.as_ptr(), value.as_ptr()) };
        self.api.check(code)
    }

    pub(super) fn initialize(&self) -> Result<(), String> {
        // SAFETY: the handle is live and not yet initialized.
        self.api.check(unsafe { (self.api.initialize)(self.raw()) })
    }

    pub(super) fn set_wakeup(&mut self, waker: Waker) {
        let data = self.keep(waker);
        // SAFETY: the handle is live and `data` points into `self.wakers`,
        // which outlives the handle (see `Drop`).
        unsafe { (self.api.set_wakeup_callback)(self.raw(), Some(wake), data) };
    }

    pub(super) fn create_renderer(&mut self, waker: Waker) -> Result<(), String> {
        let mut params = [
            RawRenderParam {
                kind: RENDER_PARAM_API_TYPE,
                data: RENDER_API_TYPE_SW.as_ptr().cast_mut().cast(),
            },
            RawRenderParam {
                kind: RENDER_PARAM_INVALID,
                data: null_mut(),
            },
        ];
        let mut render = null_mut();
        // SAFETY: the handle is live, `render` is a valid out pointer and the
        // parameter list ends with RENDER_PARAM_INVALID. libmpv reads the
        // parameters only during the call.
        let code = unsafe {
            (self.api.render_context_create)(&mut render, self.raw(), params.as_mut_ptr())
        };
        self.api.check(code)?;
        let render = NonNull::new(render).ok_or("libmpv returned no render context")?;
        self.render = Some(render);
        let data = self.keep(waker);
        // SAFETY: the render context is live and `data` outlives it (see `Drop`).
        unsafe { (self.api.render_context_set_update_callback)(render.as_ptr(), Some(wake), data) };
        Ok(())
    }

    fn keep(&mut self, waker: Waker) -> *mut c_void {
        let raw = Box::into_raw(Box::new(waker));
        self.wakers.push(raw);
        raw.cast()
    }

    pub(super) fn observe(&self, id: u64, name: &CStr, format: Format) -> Result<(), String> {
        // SAFETY: the handle is live and `name` is NUL-terminated; libmpv copies it.
        let code =
            unsafe { (self.api.observe_property)(self.raw(), id, name.as_ptr(), format.raw()) };
        self.api.check(code)
    }

    pub(super) fn add_hook(&self, tag: u64, name: &CStr, priority: c_int) -> Result<(), String> {
        // SAFETY: the handle is live and `name` is NUL-terminated; libmpv copies it.
        let code = unsafe { (self.api.hook_add)(self.raw(), tag, name.as_ptr(), priority) };
        self.api.check(code)
    }

    pub(super) fn hook_continue(&self, id: u64) -> Result<(), String> {
        // SAFETY: the handle is live and `id` came from `Event::Hook`.
        let code = unsafe { (self.api.hook_continue)(self.raw(), id) };
        self.api.check(code)
    }

    pub(super) fn command(&self, args: &[&[u8]]) -> Result<(), String> {
        let owned = args
            .iter()
            .map(|arg| CString::new(*arg).map_err(|_| "argument contains NUL".to_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        let mut pointers: Vec<*const c_char> = owned.iter().map(|arg| arg.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: the handle is live and `pointers` is a NULL-terminated array
        // of NUL-terminated strings that outlive the call.
        let code = unsafe { (self.api.command)(self.raw(), pointers.as_mut_ptr()) };
        self.api.check(code)
    }

    pub(super) fn set_flag(&self, name: &CStr, value: bool) -> Result<(), String> {
        let mut flag = c_int::from(value);
        // SAFETY: the handle is live and `flag` is the c_int FORMAT_FLAG expects.
        let code = unsafe {
            (self.api.set_property)(
                self.raw(),
                name.as_ptr(),
                FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        self.api.check(code)
    }

    pub(super) fn set_string(&self, name: &CStr, value: &CStr) -> Result<(), String> {
        // SAFETY: the handle is live and both strings are NUL-terminated.
        let code =
            unsafe { (self.api.set_property_string)(self.raw(), name.as_ptr(), value.as_ptr()) };
        self.api.check(code)
    }

    pub(super) fn get_flag(&self, name: &CStr) -> Option<bool> {
        let mut value = 0 as c_int;
        // SAFETY: the handle is live and `value` is the c_int FORMAT_FLAG expects.
        let code = unsafe {
            (self.api.get_property)(
                self.raw(),
                name.as_ptr(),
                FORMAT_FLAG,
                (&mut value as *mut c_int).cast(),
            )
        };
        (code >= 0).then_some(value != 0)
    }

    pub(super) fn get_int(&self, name: &CStr) -> Option<i64> {
        let mut value = 0i64;
        // SAFETY: the handle is live and `value` is the i64 FORMAT_INT64 expects.
        let code = unsafe {
            (self.api.get_property)(
                self.raw(),
                name.as_ptr(),
                FORMAT_INT64,
                (&mut value as *mut i64).cast(),
            )
        };
        (code >= 0).then_some(value)
    }

    pub(super) fn get_string_bytes(&self, name: &CStr) -> Option<Vec<u8>> {
        // SAFETY: the handle is live and `name` is NUL-terminated. libmpv
        // returns either NULL or a heap string to free with `mpv_free`.
        let raw = unsafe { (self.api.get_property_string)(self.raw(), name.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is non-null and NUL-terminated until `mpv_free`.
        let bytes = unsafe { CStr::from_ptr(raw) }.to_bytes().to_vec();
        // SAFETY: `raw` was returned by `mpv_get_property_string`.
        unsafe { (self.api.free)(raw.cast()) };
        Some(bytes)
    }

    pub(super) fn poll_event(&self) -> Option<Event> {
        // SAFETY: the handle is live and only this thread waits on it. The
        // event stays valid until the next mpv_wait_event call and is copied
        // into an owned value before returning.
        let event = unsafe { &*(self.api.wait_event)(self.raw(), 0.) };
        match event.event_id {
            EVENT_NONE => None,
            EVENT_SHUTDOWN => Some(Event::Shutdown),
            EVENT_END_FILE => {
                // SAFETY: END_FILE events carry an mpv_event_end_file.
                let end = unsafe { &*event.data.cast::<RawEventEndFile>() };
                Some(match end.reason {
                    END_FILE_REASON_ERROR => Event::Failed(self.api.error(end.error)),
                    END_FILE_REASON_REDIRECT => Event::Redirected,
                    _ => Event::Other,
                })
            }
            EVENT_HOOK => {
                // SAFETY: HOOK events carry an mpv_event_hook.
                let hook = unsafe { &*event.data.cast::<RawEventHook>() };
                Some(Event::Hook {
                    tag: event.reply_userdata,
                    id: hook.id,
                })
            }
            EVENT_PROPERTY_CHANGE => {
                // SAFETY: PROPERTY_CHANGE events carry an mpv_event_property
                // whose data has the type its format names.
                let value = unsafe {
                    let property = &*event.data.cast::<RawEventProperty>();
                    match property.format {
                        FORMAT_FLAG => Value::Flag(*property.data.cast::<c_int>() != 0),
                        FORMAT_INT64 => Value::Int(*property.data.cast::<i64>()),
                        FORMAT_DOUBLE => Value::Double(*property.data.cast::<f64>()),
                        _ => Value::Unavailable,
                    }
                };
                Some(Event::Property {
                    id: event.reply_userdata,
                    value,
                })
            }
            _ => Some(Event::Other),
        }
    }

    /// Whether libmpv has a new frame to render. Clears the request.
    pub(super) fn frame_due(&self) -> bool {
        let Some(render) = self.render else {
            return false;
        };
        // SAFETY: the render context is live.
        unsafe { (self.api.render_context_update)(render.as_ptr()) & RENDER_UPDATE_FRAME != 0 }
    }

    /// Renders the current frame at `width` x `height` directly into its BGRA
    /// byte buffer, rows top to bottom without padding.
    pub(super) fn render(&self, width: u32, height: u32) -> Result<Vec<u8>, String> {
        let render = self.render.ok_or("no render context")?;
        let pixels = width as usize * height as usize;
        let bytes = pixels * 4;
        let mut bgra = vec![0u8; bytes];
        if (bgra.as_ptr() as usize).is_multiple_of(4) {
            self.render_into(render, width, height, bgra.as_mut_ptr().cast())?;
            return Ok(bgra);
        }
        // Fallback if an allocator ever returns a non-4-byte-aligned buffer.
        let mut aligned = vec![0u32; pixels];
        self.render_into(render, width, height, aligned.as_mut_ptr().cast())?;
        // SAFETY: `aligned` is initialized and `bytes == aligned.len() * 4`.
        let raw = unsafe { std::slice::from_raw_parts(aligned.as_ptr().cast::<u8>(), bytes) };
        bgra.copy_from_slice(raw);
        Ok(bgra)
    }

    fn render_into(
        &self,
        render: NonNull<RawRenderContext>,
        width: u32,
        height: u32,
        pointer: *mut c_void,
    ) -> Result<(), String> {
        let mut size = [width as c_int, height as c_int];
        let mut stride = width as usize * 4;
        let mut params = [
            RawRenderParam {
                kind: RENDER_PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            RawRenderParam {
                kind: RENDER_PARAM_SW_FORMAT,
                data: SW_FORMAT.as_ptr().cast_mut().cast(),
            },
            RawRenderParam {
                kind: RENDER_PARAM_SW_STRIDE,
                data: (&mut stride as *mut usize).cast(),
            },
            RawRenderParam {
                kind: RENDER_PARAM_SW_POINTER,
                data: pointer,
            },
            RawRenderParam {
                kind: RENDER_PARAM_INVALID,
                data: null_mut(),
            },
        ];
        // SAFETY: the render context is live. Caller supplies a 4-byte-aligned
        // buffer of `height` rows of `stride` bytes, and every parameter
        // outlives the call.
        let code =
            unsafe { (self.api.render_context_render)(render.as_ptr(), params.as_mut_ptr()) };
        self.api.check(code)?;
        // SAFETY: the render context is live; this reports the frame as shown.
        unsafe { (self.api.render_context_report_swap)(render.as_ptr()) };
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // libmpv requires the render context to go before the player.
        if let Some(render) = self.render.take() {
            // SAFETY: the render context is live and freed exactly once.
            unsafe { (self.api.render_context_free)(render.as_ptr()) };
        }
        // SAFETY: the handle is live and destroyed exactly once. No callback
        // runs after this returns, so `self.wakers` may be reclaimed below.
        unsafe { (self.api.terminate_destroy)(self.raw()) };
        for waker in self.wakers.drain(..) {
            // SAFETY: every entry came from `Box::into_raw` in `keep`, and no
            // libmpv callback can touch it after `terminate_destroy`.
            unsafe { drop(Box::from_raw(waker)) };
        }
    }
}

#[cfg(windows)]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    const LOAD_LIBRARY_SEARCH_APPLICATION_DIR: u32 = 0x0000_0200;
    const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;
    let flags = LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
    // SAFETY: caller upholds Library::load_with_flags preconditions; flags
    // exclude the current working directory from the Windows search order.
    unsafe { libloading::os::windows::Library::load_with_flags(path, flags) }.map(Library::from)
}

#[cfg(not(windows))]
unsafe fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: caller upholds Library::new preconditions.
    unsafe { Library::new(path) }
}

unsafe extern "C" fn wake(data: *mut c_void) {
    // SAFETY: `data` is the `Waker` stored by `Client::keep`, which lives
    // until after the player is destroyed.
    let waker = unsafe { &*data.cast::<Waker>() };
    waker();
}

/// libmpv refuses to start unless numbers are formatted the C way, e.g. in
/// a German locale that writes 1,5. Called once on the main thread at startup
/// before worker threads spawn; `Once` also serializes tests.
#[cfg(unix)]
pub(super) fn use_c_numeric_locale() {
    static LOCALE: std::sync::Once = std::sync::Once::new();
    LOCALE.call_once(|| {
        // SAFETY: a null locale only queries the current one; the result is
        // copied before any other setlocale call.
        let current = unsafe {
            let current = libc::setlocale(libc::LC_NUMERIC, std::ptr::null());
            (!current.is_null()).then(|| CStr::from_ptr(current).to_owned())
        };
        if current.as_deref() != Some(c"C") {
            // SAFETY: "C" is a valid, NUL-terminated locale name.
            unsafe { libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr()) };
        }
    });
}

#[cfg(not(unix))]
pub(super) fn use_c_numeric_locale() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn macos_library_paths_are_absolute_and_prefer_the_app_bundle() {
        let exe = Path::new("/Applications/Rusty Teams.app/Contents/MacOS/teams");
        let paths = macos_library_paths(Some(exe));
        assert_eq!(
            paths[0],
            PathBuf::from("/Applications/Rusty Teams.app/Contents/Frameworks/libmpv.2.dylib")
        );
        assert!(paths.iter().all(|path| path.is_absolute()));
        assert!(paths.contains(&PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib")));
        assert!(paths.contains(&PathBuf::from("/usr/local/lib/libmpv.2.dylib")));
    }

    #[test]
    fn macos_library_paths_skip_relative_executables() {
        let paths = macos_library_paths(Some(Path::new("target/debug/teams")));
        assert!(paths.iter().all(|path| path.is_absolute()));
        assert_eq!(paths[0], PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib"));
    }
}
