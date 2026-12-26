use std::sync::RwLock;

pub type DrmProbeHook = fn(path: &str) -> bool;

static DRM_PROBE_HOOK: RwLock<Option<DrmProbeHook>> = RwLock::new(None);

pub fn set_drm_probe_hook(hook: Option<DrmProbeHook>) {
    *DRM_PROBE_HOOK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
}

/// Runs the in-process VA-API DRM probe (`vaGetDisplayDRM` + `vaInitialize` +
/// `vaTerminate`) on `path`. Intended to be invoked inside a short-lived helper
/// child process so a buggy VA-API driver cannot crash the main application.
pub fn probe_drm_node_in_process(path: &str) -> bool {
    ffi::probe_vaapi_drm_node_in_process(path)
}

// Result codes returned to C++:
//  0 = probe ran and failed / crashed (unsafe, cache false)
//  1 = probe ran and succeeded (safe, cache true)
//  2 = no external probe hook registered (allow direct probe, do not cache)
fn vaapi_probe_drm_node(path: &str) -> u8 {
    let hook = *DRM_PROBE_HOOK
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match hook {
        Some(hook) => u8::from(hook(path)),
        None => 2,
    }
}

#[cxx::bridge(namespace = "livekit_ffi")]
pub mod ffi {
    extern "Rust" {
        fn vaapi_probe_drm_node(path: &str) -> u8;
    }

    unsafe extern "C++" {
        include!("livekit/vaapi_probe.h");

        fn probe_vaapi_drm_node_in_process(drm_device_path: &str) -> bool;
    }
}
