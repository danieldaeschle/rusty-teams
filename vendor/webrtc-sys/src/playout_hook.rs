use std::sync::RwLock;

/// `samples` are 10 ms of the mixed sound of everybody else, interleaved.
pub type PlayoutHook = fn(samples: &mut [i16], channels: usize);

static PLAYOUT_HOOK: RwLock<Option<PlayoutHook>> = RwLock::new(None);

pub fn set_playout_hook(hook: Option<PlayoutHook>) {
    *PLAYOUT_HOOK.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
}

fn playout_mixed(samples: &mut [i16], channels: usize) {
    let hook = *PLAYOUT_HOOK.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(hook) = hook {
        hook(samples, channels);
    }
}

#[cxx::bridge(namespace = "livekit_ffi")]
pub mod ffi {
    extern "Rust" {
        fn playout_mixed(samples: &mut [i16], channels: usize);
    }
}
