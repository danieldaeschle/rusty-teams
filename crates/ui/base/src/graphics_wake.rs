//! Some graphics drivers put the card to sleep between two pictures and need up to half a second
//! to wake it, and the window stands still that long (ADR 0115). Once the app has seen that on
//! this computer, it gives the card a little work while somebody uses the app.

#[cfg(not(windows))]
use std::time::Duration;

#[cfg(windows)]
pub use windows_card::{note_input, note_show};

#[cfg(not(windows))]
pub fn note_input() {}

#[cfg(not(windows))]
pub fn note_show(_show: Duration) {}

#[cfg(any(windows, test))]
mod sleepy_card {
    use std::time::{Duration, Instant};

    /// Drawing is done by then: a show this long waited for the card. On the computer of ADR 0115
    /// nearly every slow show took 300 to 700 ms.
    const SLOW_SHOW: Duration = Duration::from_millis(300);
    /// The card was at work until shortly before a picture that follows the last one faster.
    const PAUSE: Duration = Duration::from_millis(200);

    /// Tells a card that sleeps from one that is slow or busy: only pictures after a pause count.
    pub(super) struct SleepyCard {
        last_shown: Option<Instant>,
    }

    impl SleepyCard {
        pub(super) const fn new() -> Self {
            SleepyCard { last_shown: None }
        }

        /// `now` is right after the show. True for a picture that waited for a sleeping card.
        pub(super) fn note(&mut self, show: Duration, now: Instant) -> bool {
            let paused = self
                .last_shown
                .replace(now)
                .is_some_and(|last| now.duration_since(last).saturating_sub(show) >= PAUSE);
            show >= SLOW_SHOW && paused
        }
    }
}

#[cfg(windows)]
mod windows_card {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::thread::Thread;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
        ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    use super::sleepy_card::SleepyCard;

    /// Measured on a Radeon 860M, see ADR 0115.
    const EVERY: Duration = Duration::from_millis(100);
    const AFTER_INPUT: Duration = Duration::from_secs(10);

    static CARD: Mutex<SleepyCard> = Mutex::new(SleepyCard::new());
    static KEEPER: OnceLock<Keeper> = OnceLock::new();

    struct Keeper {
        started: Instant,
        last_input_millis: AtomicU64,
        thread: Thread,
    }

    impl Keeper {
        fn wanted(&self) -> bool {
            let last = Duration::from_millis(self.last_input_millis.load(Ordering::Relaxed));
            self.started.elapsed().saturating_sub(last) < AFTER_INPUT
        }
    }

    pub fn note_input() {
        let Some(keeper) = KEEPER.get() else {
            return;
        };
        let slept = !keeper.wanted();
        let now = keeper.started.elapsed().as_millis() as u64;
        keeper.last_input_millis.store(now, Ordering::Relaxed);
        if slept {
            keeper.thread.unpark();
        }
    }

    pub fn note_show(show: Duration) {
        if KEEPER.get().is_some() {
            return;
        }
        let sleepy = CARD
            .lock()
            .is_ok_and(|mut card| card.note(show, Instant::now()));
        if !sleepy {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("graphics-wake".to_owned())
            .spawn(keep_awake);
        if let Ok(handle) = spawned {
            crate::diagnostics::record(
                "graphics: the card sleeps between two pictures, kept awake while the app is used",
            );
            let _ = KEEPER.set(Keeper {
                started: Instant::now(),
                last_input_millis: AtomicU64::new(0),
                thread: handle.thread().clone(),
            });
            handle.thread().unpark();
        }
    }

    fn keep_awake() {
        let mut target: Option<Target> = None;
        loop {
            if !KEEPER.get().is_some_and(Keeper::wanted) {
                std::thread::park();
                continue;
            }
            if target.is_none() {
                target = Target::new().ok();
            }
            // A card that was reset or taken out needs a new device.
            if target.as_ref().is_some_and(|target| !target.touch()) {
                target = None;
            }
            std::thread::sleep(EVERY);
        }
    }

    struct Target {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        view: ID3D11RenderTargetView,
    }

    impl Target {
        fn new() -> windows::core::Result<Self> {
            let (mut device, mut context) = (None, None);
            let (mut texture, mut view) = (None::<ID3D11Texture2D>, None);
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let missing = || windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
                let device: ID3D11Device = device.ok_or_else(missing)?;
                let context = context.ok_or_else(missing)?;
                device.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: 1,
                        Height: 1,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut texture),
                )?;
                let texture = texture.ok_or_else(missing)?;
                device.CreateRenderTargetView(&texture, None, Some(&mut view))?;
                Ok(Target {
                    view: view.ok_or_else(missing)?,
                    device,
                    context,
                })
            }
        }

        fn touch(&self) -> bool {
            unsafe {
                self.context.ClearRenderTargetView(&self.view, &[0.; 4]);
                self.context.Flush();
                self.device.GetDeviceRemovedReason().is_ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::sleepy_card::SleepyCard;

    #[test]
    fn only_a_slow_picture_after_a_pause_means_a_sleeping_card() {
        let mut card = SleepyCard::new();
        let mut now = Instant::now();
        let mut note = |pause, show| {
            let show = Duration::from_millis(show);
            now += Duration::from_millis(pause) + show;
            card.note(show, now)
        };
        assert!(!note(1000, 500), "the first picture ever");
        assert!(!note(16, 500), "a card that is slow all the time");
        assert!(!note(1000, 2));
        assert!(!note(1000, 150));
        assert!(note(1000, 500));
    }
}
