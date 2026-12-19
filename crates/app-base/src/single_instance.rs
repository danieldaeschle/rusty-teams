use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::notify::wake::Waker;

static ACTIVATION: AtomicBool = AtomicBool::new(false);
static ACTIVATION_TOKEN: Mutex<Option<String>> = Mutex::new(None);
static COMMANDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The socket and its command queue belong to the process, so the wakers of the centers
/// that read the queue are kept beside them. Keeping more than one avoids dropping an
/// older center's waker (and waking its loop) when another window or test starts.
static WAKERS: Mutex<Vec<Waker>> = Mutex::new(Vec::new());

/// Starts the first line of a forwarded message that carries the launch's activation token.
/// The command, if any, follows on the next line. A message without it is only the command.
const ACTIVATION_TOKEN_LINE: &str = "activation-token ";

const RETRY_INTERVAL: Duration = Duration::from_millis(200);
const RETRY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    Primary,
    Forwarded,
}

pub fn take_activation() -> bool {
    ACTIVATION.swap(false, Ordering::AcqRel)
}

/// The xdg-activation token the desktop gave the second instance whose launch woke this one,
/// for the window that launch shows.
pub fn take_activation_token() -> Option<String> {
    ACTIVATION_TOKEN
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .take()
}

pub fn queue_command(command: &str) {
    if !command.is_empty() {
        COMMANDS.lock().unwrap().push(command.to_owned());
    }
}

pub fn take_commands() -> Vec<String> {
    std::mem::take(&mut *COMMANDS.lock().unwrap())
}

/// A command from a second instance wakes the loop of `waker`, the one that reads
/// `take_activation` and `take_commands`. A command that came before stays queued for
/// that loop's first tick.
pub fn wake_on_command(waker: Waker) {
    let mut wakers = WAKERS.lock().unwrap_or_else(|poison| poison.into_inner());
    wakers.retain(|existing| !existing.is_closed());
    wakers.push(waker);
}

fn encode(command: &str, activation_token: Option<&str>) -> String {
    match activation_token {
        Some(token) => format!("{ACTIVATION_TOKEN_LINE}{token}\n{command}"),
        None => command.to_owned(),
    }
}

fn decode(message: &str) -> (Option<&str>, &str) {
    let Some(rest) = message.strip_prefix(ACTIVATION_TOKEN_LINE) else {
        return (None, message);
    };
    let (token, command) = rest.split_once('\n').unwrap_or((rest, ""));
    let token = token.trim();
    ((!token.is_empty()).then_some(token), command)
}

/// The token the desktop gave this process for its launch. A process that forwards its launch
/// hands it on, so the running instance can end the launch when it shows its window.
///
/// Only a launch without a command, such as a dock click, has one to hand on. A command run
/// from a terminal may carry that terminal's own old token, and a running instance from
/// before this message format would drop a command that comes with a token.
fn launch_activation_token(command: &str) -> Option<String> {
    if !cfg!(target_os = "linux") || !command.is_empty() {
        return None;
    }
    std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty() && !token.contains('\n'))
}

fn received(message: &[u8]) {
    let message = String::from_utf8_lossy(message);
    let (token, command) = decode(&message);
    if let Some(token) = token {
        *ACTIVATION_TOKEN
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(token.to_owned());
    }
    queue_command(command.trim());
    ACTIVATION.store(true, Ordering::Release);
    let wakers = WAKERS.lock().unwrap_or_else(|poison| poison.into_inner());
    for waker in wakers.iter() {
        waker.wake();
    }
}

/// `command` travels to the running instance, which queues it for `take_commands`.
pub fn claim(name: &str, wait_for_previous: bool, command: &str) -> Claim {
    let started = Instant::now();
    loop {
        if platform::try_become_primary(name) {
            queue_command(command);
            return Claim::Primary;
        }
        if !wait_for_previous {
            let token = launch_activation_token(command);
            platform::notify_primary(name, &encode(command, token.as_deref()));
            return Claim::Forwarded;
        }
        if started.elapsed() >= RETRY_TIMEOUT {
            return Claim::Primary;
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
}

pub fn is_running(name: &str) -> bool {
    platform::is_running(name)
}

fn user_name() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

#[cfg(windows)]
mod platform {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::time::Duration;

    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
        ERROR_SEM_TIMEOUT, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_INBOUND,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::PCWSTR;

    use super::{received, user_name};

    const CONNECT_ATTEMPTS: u32 = 20;
    const CONNECT_INTERVAL: Duration = Duration::from_millis(100);

    /// Waits for a free pipe instance without connecting, so the running instance is not activated.
    pub fn is_running(name: &str) -> bool {
        let wide_path: Vec<u16> = pipe_path(name)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe { WaitNamedPipeW(PCWSTR(wide_path.as_ptr()), 1) }.as_bool()
            || unsafe { GetLastError() } == ERROR_SEM_TIMEOUT
    }

    fn pipe_path(name: &str) -> String {
        format!(r"\\.\pipe\{name}-{}", user_name())
    }

    pub fn try_become_primary(name: &str) -> bool {
        let wide_path: Vec<u16> = pipe_path(name)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_path.as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = unsafe { GetLastError() };
            return error != ERROR_ACCESS_DENIED && error != ERROR_PIPE_BUSY;
        }
        let raw_handle = handle.0 as usize;
        std::thread::spawn(move || {
            let handle = HANDLE(raw_handle as *mut _);
            loop {
                let connected = unsafe { ConnectNamedPipe(handle, None) }.is_ok()
                    || matches!(
                        unsafe { GetLastError() },
                        ERROR_PIPE_CONNECTED | ERROR_NO_DATA
                    );
                if connected {
                    let mut pipe = ManuallyDrop::new(unsafe { File::from_raw_handle(handle.0) });
                    let mut message = Vec::new();
                    let _ = pipe.read_to_end(&mut message);
                    received(&message);
                } else {
                    std::thread::sleep(CONNECT_INTERVAL);
                }
                let _ = unsafe { DisconnectNamedPipe(handle) };
            }
        });
        true
    }

    pub fn notify_primary(name: &str, command: &str) {
        let path = pipe_path(name);
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        for _ in 0..CONNECT_ATTEMPTS {
            if let Ok(mut pipe) = OpenOptions::new().write(true).open(&path) {
                let _ = pipe.write_all(command.as_bytes());
                let _ = unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle())) };
                return;
            }
            std::thread::sleep(CONNECT_INTERVAL);
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{received, user_name};

    const READ_TIMEOUT: Duration = Duration::from_secs(1);

    pub(super) fn socket_path(name: &str) -> PathBuf {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        directory.join(format!("{name}-{}.sock", user_name()))
    }

    enum Bound {
        Listening(UnixListener),
        Taken,
        Unavailable,
    }

    fn bind(path: &PathBuf) -> Bound {
        match UnixListener::bind(path) {
            Ok(listener) => Bound::Listening(listener),
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                if UnixStream::connect(path).is_ok() {
                    return Bound::Taken;
                }
                let _ = std::fs::remove_file(path);
                UnixListener::bind(path).map_or(Bound::Unavailable, Bound::Listening)
            }
            Err(_) => Bound::Unavailable,
        }
    }

    pub fn try_become_primary(name: &str) -> bool {
        let listener = match bind(&socket_path(name)) {
            Bound::Listening(listener) => listener,
            Bound::Taken => return false,
            Bound::Unavailable => return true,
        };
        std::thread::spawn(move || {
            for mut connection in listener.incoming().flatten() {
                let _ = connection.set_read_timeout(Some(READ_TIMEOUT));
                let mut message = Vec::new();
                let _ = connection.read_to_end(&mut message);
                received(&message);
            }
        });
        true
    }

    pub fn is_running(name: &str) -> bool {
        UnixStream::connect(socket_path(name)).is_ok()
    }

    pub fn notify_primary(name: &str, command: &str) {
        if let Ok(mut stream) = UnixStream::connect(socket_path(name)) {
            let _ = stream.write_all(command.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::sync::Mutex as TestMutex;

    use futures_util::FutureExt as _;

    use super::*;
    use crate::notify::wake;

    static TEST_LOCK: TestMutex<()> = TestMutex::new(());

    #[test]
    fn another_center_does_not_drop_and_wake_the_previous_waker() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (first, mut first_wakes) = wake::channel();
        wake_on_command(first.clone());
        drop(first);
        let (second, mut second_wakes) = wake::channel();
        wake_on_command(second.clone());
        drop(second);
        // Replacing the command waker must not close the previous channel.
        assert!(
            first_wakes
                .sleep_or_wake(pending::<()>())
                .now_or_never()
                .is_none()
        );
        received(b"ping");
        assert!(
            first_wakes
                .sleep_or_wake(pending::<()>())
                .now_or_never()
                .is_some()
        );
        assert!(
            second_wakes
                .sleep_or_wake(pending::<()>())
                .now_or_never()
                .is_some()
        );
        let _ = take_activation();
        let _ = take_commands();
        WAKERS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
    }

    #[test]
    fn second_claim_forwards_and_stale_socket_is_reclaimed() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let name = format!("rusty-teams-test-{}", std::process::id());
        assert_eq!(
            claim(&name, false, "join https://example/meet"),
            Claim::Primary
        );
        assert_eq!(take_commands(), ["join https://example/meet"]);
        assert_eq!(claim(&name, false, "hang-up"), Claim::Forwarded);
        let started = Instant::now();
        let mut commands = Vec::new();
        while commands.is_empty() {
            assert!(started.elapsed() < Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(10));
            commands = take_commands();
        }
        assert_eq!(commands, ["hang-up"]);
        assert!(take_activation());

        let stale_name = format!("{name}-stale");
        #[cfg(unix)]
        {
            use socket2::{Domain, SockAddr, Socket, Type};

            // Bind without listening. A child spawned by a parallel test can
            // briefly inherit a listener and keep it reachable after drop.
            let path = platform::socket_path(&stale_name);
            let socket = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
            socket.bind(&SockAddr::unix(&path).unwrap()).unwrap();
            drop(socket);
            assert!(path.exists());
        }
        assert_eq!(claim(&stale_name, false, ""), Claim::Primary);
        // An unavailable socket also returns Primary. Verify we rebound it.
        #[cfg(unix)]
        assert!(is_running(&stale_name));
        assert_eq!(
            claim("missing-directory/rusty-teams", false, ""),
            Claim::Primary
        );
        assert!(take_commands().is_empty());

        #[cfg(unix)]
        for leftover in [&name, &stale_name] {
            let _ = std::fs::remove_file(platform::socket_path(leftover));
        }
    }

    #[test]
    fn a_forwarded_launch_carries_its_activation_token() {
        assert_eq!(encode("hang-up", None), "hang-up");
        assert_eq!(decode("hang-up"), (None, "hang-up"));
        assert_eq!(
            decode(&encode("hang-up", Some("t0k"))),
            (Some("t0k"), "hang-up")
        );
        assert_eq!(decode(&encode("", Some("t0k"))), (Some("t0k"), ""));
        assert_eq!(decode("activation-token "), (None, ""));
    }
}
