use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::notify::wake::Waker;

static ACTIVATION: AtomicBool = AtomicBool::new(false);
static ACTIVATION_TOKEN: Mutex<Option<String>> = Mutex::new(None);
static COMMANDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
// Dropping the last sender schedules the sleeping receiver. A new center
// (possibly on another GPUI test thread) must never own that last sender.
static WAKER: CommandWaker = CommandWaker(Mutex::new(Weak::new()));

struct CommandWaker(Mutex<Weak<Waker>>);

impl CommandWaker {
    fn register(&self, waker: &Arc<Waker>) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(waker);
    }

    fn wake(&self) {
        let current = self.0.lock().unwrap_or_else(|p| p.into_inner()).upgrade();
        if let Some(waker) = current {
            waker.wake();
        }
    }
}

/// Starts the first line of a forwarded message that carries the launch's activation token.
/// The command, if any, follows on the next line. A message without it is only the command.
const ACTIVATION_TOKEN_LINE: &str = "activation-token ";
const BACKGROUND_PREFIX: &str = "background ";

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

pub(crate) fn deliver_in_background(command: &str) {
    queue_command(command);
    WAKER.wake();
}

pub fn take_commands() -> Vec<String> {
    std::mem::take(&mut *COMMANDS.lock().unwrap())
}

/// A command from a second instance wakes the loop of `waker`, the one that reads
/// `take_activation` and `take_commands`. A command that came before stays queued for
/// that loop's first tick.
pub fn wake_on_command(waker: &Arc<Waker>) {
    WAKER.register(waker);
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
/// Only for a launch with [`Launch::hands_on_token`]. A command run from a terminal may carry
/// that terminal's own old token, and a running instance from before this message format would
/// drop a command that comes with a token.
fn launch_activation_token() -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty() && !token.contains('\n'))
}

fn received(message: &[u8]) {
    let message = String::from_utf8_lossy(message);
    if let Some(command) = message.strip_prefix(BACKGROUND_PREFIX) {
        let command = command.trim();
        if !command.is_empty() {
            deliver_in_background(command);
        }
        return;
    }
    let (token, command) = decode(&message);
    if let Some(token) = token {
        *ACTIVATION_TOKEN
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(token.to_owned());
    }
    deliver(command.trim());
}

/// Runs `command` in this instance and raises its main window, as if a second process had
/// forwarded it. macOS hands links opened with the app to the running process this way.
pub fn deliver(command: &str) {
    // First, so a tick that takes the command also shows the window it needs.
    ACTIVATION.store(true, Ordering::Release);
    queue_command(command);
    WAKER.wake();
}

/// Send directly without activating the main window. Unix liveness probes use
/// the same prefix, so their empty command cannot look like a foreground launch.
pub fn forward_in_background(name: &str, command: &str) {
    platform::notify_primary(name, &format!("{BACKGROUND_PREFIX}{command}"));
}

/// What a second process asks of the running instance.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub commands: Vec<String>,
    /// The launch only shows something in the main window, such as a dock click or a chat to open.
    pub hands_on_token: bool,
}

impl Launch {
    /// One message per command. A launch without a command still shows the window.
    fn messages(&self, token: Option<&str>) -> Vec<String> {
        let mut messages = self.commands.clone();
        if messages.is_empty() {
            messages.push(String::new());
        }
        let token = token.filter(|_| self.hands_on_token);
        messages[0] = encode(&messages[0], token);
        messages
    }
}

/// The commands of `launch` travel to a running instance, which queues them for `take_commands`.
/// A primary queues what it runs itself with [`queue_command`].
pub fn claim(name: &str, wait_for_previous: bool, launch: &Launch) -> Claim {
    let started = Instant::now();
    loop {
        if platform::try_become_primary(name) {
            return Claim::Primary;
        }
        let timed_out = started.elapsed() >= RETRY_TIMEOUT;
        #[cfg(windows)]
        if (!wait_for_previous || timed_out) && platform::held_by_another_user(name) {
            platform::listen_beside(name);
            return Claim::Primary;
        }
        if !wait_for_previous {
            for message in launch.messages(launch_activation_token().as_deref()) {
                platform::notify_primary(name, &message);
            }
            return Claim::Forwarded;
        }
        if timed_out {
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
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT, GENERIC_ALL, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid,
        GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR,
        PSID, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FlushFileBuffers, PIPE_ACCESS_INBOUND,
        SECURITY_IDENTIFICATION,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::PCWSTR;

    use super::{received, user_name};

    const CONNECT_ATTEMPTS: u32 = 20;
    const CONNECT_INTERVAL: Duration = Duration::from_millis(100);

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    /// Windows user names cannot contain it, so no other account's normal pipe starts like this.
    const BESIDE: char = '+';
    const PIPE_FOLDER: &str = r"\\.\pipe\";

    /// Waits for a free pipe instance without connecting, so the running instance is not activated.
    pub fn is_running(name: &str) -> bool {
        if !pipes_beside(name).is_empty() {
            return true;
        }
        let wide_path = wide(&pipe_path(name));
        unsafe { WaitNamedPipeW(PCWSTR(wide_path.as_ptr()), 1) }.as_bool()
            || unsafe { GetLastError() } == ERROR_SEM_TIMEOUT
    }

    fn pipe_path(name: &str) -> String {
        format!("{PIPE_FOLDER}{name}-{}", user_name())
    }

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn try_become_primary(name: &str) -> bool {
        own_pipe_beside(name).is_none() && listen(&pipe_path(name))
    }

    /// Another account can take the predictable pipe name to keep the app from starting. The app then
    /// listens on a name that account could not know in advance.
    pub fn listen_beside(name: &str) -> bool {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        listen(&format!(
            "{}{BESIDE}{}-{started}",
            pipe_path(name),
            std::process::id()
        ))
    }

    /// The pipes of [`listen_beside`] whose name carries a process of this user.
    fn pipes_beside(name: &str) -> Vec<String> {
        let prefix = format!("{}{BESIDE}", pipe_path(name));
        std::fs::read_dir(PIPE_FOLDER)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .map(|file| format!("{PIPE_FOLDER}{file}"))
            .filter(|path| {
                path.strip_prefix(&prefix)
                    .and_then(|rest| rest.split_once('-')?.0.parse().ok())
                    .is_some_and(is_own_process)
            })
            .collect()
    }

    fn own_pipe_beside(name: &str) -> Option<String> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        pipes_beside(name)
            .into_iter()
            .find(|path| matches!(server_of(path, deadline), Server::Ours))
    }

    enum Server {
        Ours,
        Foreign,
        Gone,
    }

    pub fn held_by_another_user(name: &str) -> bool {
        own_pipe_beside(name).is_none()
            && matches!(
                server_of(&pipe_path(name), Instant::now() + CONNECT_TIMEOUT),
                Server::Foreign
            )
    }

    fn server_of(path: &str, deadline: Instant) -> Server {
        loop {
            // Everyone may read the attributes of a pipe that an older version made, also when it
            // runs as administrator. A pipe that refuses even that is not this app's.
            match pipe_client().access_mode(FILE_READ_ATTRIBUTES.0).open(path) {
                Ok(pipe) if server_process(&pipe).is_some_and(is_own_process) => {
                    return Server::Ours;
                }
                Ok(_) => return Server::Foreign,
                Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
                    return Server::Gone;
                }
                Err(error)
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(CONNECT_INTERVAL);
                }
                Err(_) => return Server::Foreign,
            }
        }
    }

    /// The server must not act as this user, whoever it is.
    fn pipe_client() -> OpenOptions {
        let mut options = OpenOptions::new();
        options.security_qos_flags(SECURITY_IDENTIFICATION.0);
        options
    }

    /// An access list with only this user, so no other account can keep the pipe busy.
    fn only_this_user() -> Option<Vec<u64>> {
        let sid = this_user()?;
        let size = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + sid.len();
        let mut buffer = vec![0_u64; size.div_ceil(8)];
        let list = buffer.as_mut_ptr().cast::<ACL>();
        let sid = PSID(sid.as_ptr().cast_mut().cast());
        unsafe {
            InitializeAcl(list, (buffer.len() * 8) as u32, ACL_REVISION).ok()?;
            AddAccessAllowedAce(list, ACL_REVISION, GENERIC_ALL.0, sid).ok()?;
        }
        Some(buffer)
    }

    fn listen(path: &str) -> bool {
        let wide_path = wide(path);
        let list = only_this_user();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let pointer = PSECURITY_DESCRIPTOR((&raw mut descriptor).cast());
        let restricted = list.as_ref().is_some_and(|list| unsafe {
            InitializeSecurityDescriptor(pointer, SECURITY_DESCRIPTOR_REVISION).is_ok()
                && SetSecurityDescriptorDacl(pointer, true, Some(list.as_ptr().cast()), false)
                    .is_ok()
        });
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: pointer.0,
            bInheritHandle: false.into(),
        };
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_path.as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                restricted.then_some(&raw const attributes),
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
        let path = own_pipe_beside(name).unwrap_or_else(|| pipe_path(name));
        if !command.starts_with(super::BACKGROUND_PREFIX) {
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        }
        for _ in 0..CONNECT_ATTEMPTS {
            if let Ok(mut pipe) = pipe_client().write(true).open(&path) {
                // Another account can create this pipe name first: it gets no command.
                if !server_is_this_user(&pipe) {
                    return;
                }
                // A Jump List click should focus the meeting, without also
                // activating the main window. Pass foreground rights only to
                // the verified running instance.
                if command
                    .strip_prefix(super::BACKGROUND_PREFIX)
                    .is_some_and(|s| s.starts_with("meeting-shortcut "))
                    && let Some(pid) = server_process(&pipe)
                {
                    let _ = unsafe { AllowSetForegroundWindow(pid) };
                }
                let _ = pipe.write_all(command.as_bytes());
                let _ = unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle())) };
                return;
            }
            std::thread::sleep(CONNECT_INTERVAL);
        }
    }

    fn server_is_this_user(pipe: &File) -> bool {
        let theirs = server_process(pipe).and_then(process_user);
        theirs.is_some() && theirs == this_user()
    }

    /// The app started as administrator hides its account from this process, but shares its session.
    fn is_own_process(process_id: u32) -> bool {
        match process_user(process_id) {
            Some(user) => Some(user) == this_user(),
            None => {
                let theirs = session_of(process_id);
                theirs.is_some() && theirs == session_of(std::process::id())
            }
        }
    }

    fn session_of(process_id: u32) -> Option<u32> {
        let mut session = 0_u32;
        unsafe { ProcessIdToSessionId(process_id, &mut session) }
            .ok()
            .map(|()| session)
    }

    fn server_process(pipe: &File) -> Option<u32> {
        let mut process_id = 0_u32;
        unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut process_id) }
            .ok()
            .map(|()| process_id)
    }

    fn this_user() -> Option<Vec<u8>> {
        token_user(unsafe { GetCurrentProcess() })
    }

    fn process_user(process_id: u32) -> Option<Vec<u8>> {
        let process =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
        let user = token_user(process);
        let _ = unsafe { CloseHandle(process) };
        user
    }

    /// The SID of the account `process` runs as, as bytes.
    fn token_user(process: HANDLE) -> Option<Vec<u8>> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
        let mut size = 0_u32;
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut size) };
        let mut buffer = vec![0_u64; (size as usize).div_ceil(8)];
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut size,
            )
        };
        let _ = unsafe { CloseHandle(token) };
        read.ok()?;
        let sid = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() }.User.Sid;
        let length = unsafe { GetLengthSid(sid) } as usize;
        Some(unsafe { std::slice::from_raw_parts(sid.0.cast::<u8>(), length) }.to_vec())
    }
}

#[cfg(unix)]
mod platform {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::{received, user_name};

    const READ_TIMEOUT: Duration = Duration::from_secs(1);

    pub(super) fn socket_path(name: &str) -> PathBuf {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(private_temp_directory);
        directory.join(format!("{name}-{}.sock", user_name()))
    }

    /// In the shared temp folder another user could take the socket's name first.
    fn private_temp_directory() -> PathBuf {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let directory = std::env::temp_dir().join(format!("rusty-teams-{uid}"));
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&directory);
        directory
    }

    /// Only a folder of this user that nobody else may enter holds a socket the app trusts.
    pub(super) fn trusted_directory(socket: &Path) -> bool {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        socket
            .parent()
            .and_then(|directory| std::fs::symlink_metadata(directory).ok())
            .is_some_and(|metadata| {
                metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0
            })
    }

    enum Bound {
        Listening(UnixListener),
        Taken,
        Unavailable,
    }

    fn bind(path: &PathBuf) -> Bound {
        if !trusted_directory(path) {
            return Bound::Unavailable;
        }
        let bound = listen(path);
        if let Bound::Listening(_) = bound {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        bound
    }

    /// Current receivers ignore the empty background command. Older ones may
    /// wake, but still queue no command or activation. Connect success alone
    /// decides liveness: a reset during the best-effort write must not make a
    /// live socket look stale.
    fn probe(path: &Path) -> bool {
        let Ok(mut stream) = UnixStream::connect(path) else {
            return false;
        };
        let _ = stream.write_all(super::BACKGROUND_PREFIX.as_bytes());
        drop(stream);
        true
    }

    fn listen(path: &PathBuf) -> Bound {
        match UnixListener::bind(path) {
            Ok(listener) => Bound::Listening(listener),
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                if probe(path) {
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
        let path = socket_path(name);
        trusted_directory(&path) && probe(&path)
    }

    pub fn notify_primary(name: &str, command: &str) {
        let path = socket_path(name);
        if !trusted_directory(&path) {
            return;
        }
        if let Ok(mut stream) = UnixStream::connect(path) {
            let _ = stream.write_all(command.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by every test that forwards something: the commands and the activation belong to the
    /// whole process.
    static FORWARDING: Mutex<()> = Mutex::new(());

    /// A test that ran before may have left its activation behind.
    fn forwarding() -> std::sync::MutexGuard<'static, ()> {
        let held = FORWARDING
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        take_activation();
        take_activation_token();
        take_commands();
        held
    }

    fn wait_for_commands() -> Vec<String> {
        let started = Instant::now();
        loop {
            let commands = take_commands();
            if !commands.is_empty() {
                return commands;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn replacing_the_command_waker_does_not_wake_another_centers_scheduler() {
        use std::sync::{Arc, mpsc};
        use std::task::{Context, Wake};

        struct RecordThread(mpsc::Sender<std::thread::ThreadId>);
        impl Wake for RecordThread {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(std::thread::current().id());
            }
        }

        let (tx, rx) = mpsc::channel();
        let task = std::task::Waker::from(Arc::new(RecordThread(tx)));
        let (sender, mut wakes) = crate::notify::wake::channel();
        let mut sleep = std::pin::pin!(wakes.sleep_or_wake(std::future::pending()));
        assert!(
            sleep
                .as_mut()
                .poll(&mut Context::from_waker(&task))
                .is_pending()
        );
        let commands = CommandWaker(Mutex::new(Weak::new()));
        let sender = Arc::new(sender);
        commands.register(&sender);
        drop(sender);
        std::thread::spawn(move || {
            let (next, _wakes) = crate::notify::wake::channel();
            commands.register(&Arc::new(next));
        })
        .join()
        .unwrap();
        assert_eq!(rx.try_recv(), Ok(std::thread::current().id()));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn commands_wake_only_the_current_center() {
        use futures_util::FutureExt;
        let commands = CommandWaker(Mutex::new(Weak::new()));
        let (old, mut retired) = crate::notify::wake::channel();
        let (new, mut active) = crate::notify::wake::channel();
        let old = Arc::new(old);
        let new = Arc::new(new);
        commands.register(&old);
        commands.register(&new);
        commands.wake();
        assert!(
            retired
                .sleep_or_wake(std::future::pending())
                .now_or_never()
                .is_none()
        );
        assert!(
            active
                .sleep_or_wake(std::future::pending())
                .now_or_never()
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_in_a_folder_others_may_enter_is_not_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("app.sock");
        let mode = |bits| {
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(bits))
                .unwrap()
        };
        mode(0o700);
        assert!(platform::trusted_directory(&socket));
        mode(0o1777);
        assert!(!platform::trusted_directory(&socket));
        mode(0o755);
        assert!(!platform::trusted_directory(&socket));
    }

    #[cfg(unix)]
    // The names are short: a socket path has room for about 100 bytes, and the temp folder of a
    // Mac takes half.
    #[test]
    fn status_probes_do_not_activate_the_running_window() {
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let _forwarding = forwarding();
        let name = format!("rt-probe-{}", std::process::id());
        let _cleanup = Cleanup(platform::socket_path(&name));
        assert_eq!(claim(&name, false, &Launch::default()), Claim::Primary);

        assert!(is_running(&name));
        forward_in_background(&name, "status-barrier");
        assert_eq!(wait_for_commands(), ["status-barrier"]);
        assert!(!take_activation());

        assert!(!platform::try_become_primary(&name));
        forward_in_background(&name, "bind-barrier");
        assert_eq!(wait_for_commands(), ["bind-barrier"]);
        assert!(!take_activation());

        // A real empty foreground launch still raises the window.
        platform::notify_primary(&name, "");
        forward_in_background(&name, "foreground-barrier");
        assert_eq!(wait_for_commands(), ["foreground-barrier"]);
        assert!(take_activation());
    }

    #[test]
    fn second_claim_forwards_and_stale_socket_is_reclaimed() {
        let _forwarding = forwarding();
        let name = format!("rt-{}", std::process::id());
        let sent = ["join https://example/meet", "hang-up"].map(str::to_owned);
        let launch = Launch {
            commands: sent.to_vec(),
            hands_on_token: false,
        };
        assert_eq!(claim(&name, false, &launch), Claim::Primary);
        assert!(take_commands().is_empty());
        forward_in_background(&name, "meeting-shortcut 42");
        assert_eq!(wait_for_commands(), ["meeting-shortcut 42"]);
        assert!(!take_activation());
        assert_eq!(claim(&name, false, &launch), Claim::Forwarded);
        let started = Instant::now();
        let mut commands = Vec::new();
        while commands.len() < sent.len() {
            assert!(started.elapsed() < Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(10));
            commands.extend(take_commands());
        }
        assert_eq!(commands, sent);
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
        assert_eq!(
            claim(&stale_name, false, &Launch::default()),
            Claim::Primary
        );
        // An unavailable socket also returns Primary. Verify we rebound it.
        #[cfg(unix)]
        assert!(is_running(&stale_name));
        assert_eq!(
            claim("missing-directory/rusty-teams", false, &Launch::default()),
            Claim::Primary
        );
        assert!(take_commands().is_empty());

        #[cfg(unix)]
        for leftover in [&name, &stale_name] {
            let _ = std::fs::remove_file(platform::socket_path(leftover));
        }
    }

    /// A pipe that lets nobody in stands for one of another account.
    #[cfg(windows)]
    #[test]
    fn a_pipe_name_taken_by_another_account_does_not_stop_the_start() {
        let _forwarding = forwarding();
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            ACL, ACL_REVISION, InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR,
            SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
        };
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
        use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE};
        use windows::core::HSTRING;

        let name = format!("rusty-teams-squat-{}", std::process::id());
        let squat = || -> HANDLE {
            let mut nobody = ACL::default();
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let pointer = PSECURITY_DESCRIPTOR((&raw mut descriptor).cast());
            unsafe {
                InitializeAcl(&mut nobody, size_of::<ACL>() as u32, ACL_REVISION).unwrap();
                InitializeSecurityDescriptor(pointer, 1).unwrap();
                SetSecurityDescriptorDacl(pointer, true, Some(&nobody), false).unwrap();
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: pointer.0,
                bInheritHandle: false.into(),
            };
            let path = HSTRING::from(format!(r"\\.\pipe\{name}-{}", user_name()));
            let pipe = unsafe {
                CreateNamedPipeW(
                    &path,
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE,
                    1,
                    0,
                    0,
                    0,
                    Some(&attributes),
                )
            };
            assert!(!pipe.is_invalid());
            pipe
        };

        let squatter = squat();
        assert_eq!(claim(&name, false, &Launch::default()), Claim::Primary);
        assert!(is_running(&name));
        assert_eq!(claim(&name, false, &Launch::default()), Claim::Forwarded);
        unsafe { CloseHandle(squatter) }.unwrap();
        let last = Launch {
            commands: vec!["last".to_owned()],
            hands_on_token: false,
        };
        assert_eq!(claim(&name, false, &last), Claim::Forwarded);
        // Messages arrive in order, so none can reach the next test any more.
        assert_eq!(wait_for_commands(), ["last"]);
    }

    #[test]
    fn only_a_launch_that_hands_on_its_token_sends_it() {
        let messages = |commands: &[&str], hands_on_token| {
            let launch = Launch {
                commands: commands.iter().map(|command| command.to_string()).collect(),
                hands_on_token,
            };
            launch.messages(Some("t0k"))
        };
        assert_eq!(messages(&[], true), ["activation-token t0k\n"]);
        assert_eq!(
            messages(&["open-chat 2"], true),
            ["activation-token t0k\nopen-chat 2"]
        );
        assert_eq!(messages(&["hang-up"], false), ["hang-up"]);
        assert_eq!(
            messages(&["open-chat 2", "hang-up"], false),
            ["open-chat 2", "hang-up"]
        );
        assert_eq!(Launch::default().messages(None), [""]);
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
