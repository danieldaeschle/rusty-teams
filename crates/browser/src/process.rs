#[cfg(any(target_os = "macos", test))]
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::config::{Engine, Platform};
use crate::error::BrowserError;
use crate::launch::Owner;

pub(crate) fn parse_ss_pid(output: &str) -> Option<u32> {
    let after = output.split("pid=").nth(1)?;
    after
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

pub(crate) fn parse_netstat_pid(output: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    output.lines().find_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let listening = columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case("LISTENING"));
        let local = columns.get(1)?;
        if !listening || !local.ends_with(&suffix) {
            return None;
        }
        columns.last()?.parse().ok()
    })
}

/// `insi_vflag` bits in Darwin `in_sockinfo` (`sys/proc_info.h`).
#[cfg(target_os = "macos")]
const INI_IPV4: u8 = 0x1;
#[cfg(target_os = "macos")]
const INI_IPV6: u8 = 0x2;

/// How specifically a listening socket bound to `ip` matches `127.0.0.1`.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopbackMatch {
    Exact,
    Wildcard,
}

/// Whether a listening socket bound to `ip` accepts connections to `127.0.0.1`.
#[cfg(any(target_os = "macos", test))]
fn loopback_match(ip: IpAddr) -> Option<LoopbackMatch> {
    match ip {
        IpAddr::V4(v4) if v4.is_loopback() => Some(LoopbackMatch::Exact),
        IpAddr::V4(v4) if v4.is_unspecified() => Some(LoopbackMatch::Wildcard),
        IpAddr::V6(v6) if v6.is_unspecified() => Some(LoopbackMatch::Wildcard),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().and_then(|v4| {
            if v4.is_loopback() {
                Some(LoopbackMatch::Exact)
            } else if v4.is_unspecified() {
                Some(LoopbackMatch::Wildcard)
            } else {
                None
            }
        }),
        _ => None,
    }
}

/// PID of this user's process listening on TCP `port` on macOS, via `libproc`.
#[cfg(target_os = "macos")]
fn macos_listener_pid(port: u16, localhost_only: bool) -> Result<Option<u32>, BrowserError> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use libproc::bsd_info::BSDInfo;
    use libproc::file_info::{ListFDs, ProcFDType, pidfdinfo};
    use libproc::net_info::{SocketFDInfo, SocketInfoKind, TcpSIState};
    use libproc::proc_pid::{listpidinfo, pidinfo};
    use libproc::processes::{ProcFilter, pids_by_type};

    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let mut pids = pids_by_type(ProcFilter::ByUID { uid: user })
        .map_err(|err| BrowserError::Cdp(format!("libproc pids_by_type failed: {err}")))?;
    pids.sort_unstable();
    let socket_match = |socket: &SocketFDInfo| -> Option<LoopbackMatch> {
        if !matches!(
            SocketInfoKind::from(socket.psi.soi_kind),
            SocketInfoKind::Tcp
        ) {
            return None;
        }
        // SAFETY: `soi_kind` is TCP (checked above), so `soi_proto` holds a `pri_tcp`, and
        // `pidfdinfo` has fully initialized the struct.
        let tcp = unsafe { socket.psi.soi_proto.pri_tcp };
        if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Listen) {
            return None;
        }
        let ini = tcp.tcpsi_ini;
        if u16::from_be(ini.insi_lport as u16) != port {
            return None;
        }
        if !localhost_only {
            return Some(LoopbackMatch::Exact);
        }
        // An IPv6-only `[::]` listener has only `INI_IPV6` set and does not accept `127.0.0.1`;
        // dual-stack `[::]` sets both `INI_IPV4` and `INI_IPV6`.
        if ini.insi_vflag & INI_IPV4 == 0 {
            return None;
        }
        let ip = if ini.insi_vflag & INI_IPV6 != 0 {
            // SAFETY: `INI_IPV6` is set, so `ina_6` holds the 16-byte IPv6 address.
            IpAddr::V6(Ipv6Addr::from(unsafe { ini.insi_laddr.ina_6.s6_addr }))
        } else {
            // SAFETY: `INI_IPV4` is set (checked above), so `ina_46.i46a_addr4` holds the IPv4 address.
            IpAddr::V4(Ipv4Addr::from(
                unsafe { ini.insi_laddr.ina_46.i46a_addr4.s_addr }.to_ne_bytes(),
            ))
        };
        loopback_match(ip)
    };
    let mut wildcard_pid = None;
    for pid in pids {
        let Ok(pid_i32) = i32::try_from(pid) else {
            continue;
        };
        let Ok(info) = pidinfo::<BSDInfo>(pid_i32, 0) else {
            continue;
        };
        if info.pbi_uid != user {
            continue;
        }
        let Ok(fds) = listpidinfo::<ListFDs>(pid_i32, info.pbi_nfiles as usize) else {
            continue;
        };
        for fd in &fds {
            if !matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket) {
                continue;
            }
            let Ok(socket) = pidfdinfo::<SocketFDInfo>(pid_i32, fd.proc_fd) else {
                continue;
            };
            match socket_match(&socket) {
                Some(LoopbackMatch::Exact) => return Ok(Some(pid)),
                Some(LoopbackMatch::Wildcard) => {
                    wildcard_pid.get_or_insert(pid);
                }
                None => {}
            }
        }
    }
    Ok(wildcard_pid)
}

#[cfg(not(target_os = "macos"))]
fn macos_listener_pid(_port: u16, _localhost_only: bool) -> Result<Option<u32>, BrowserError> {
    Err(BrowserError::Cdp(
        "libproc is only available on macOS".into(),
    ))
}

fn run(program: &str, arguments: &[&str]) -> Result<String, BrowserError> {
    let output = crate::host::command(program).args(arguments).output()?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn listener_pid(platform: Platform, port: u16) -> Result<u32, BrowserError> {
    let pid = match platform {
        Platform::Linux => parse_ss_pid(&run("ss", &["-ltnpH", &format!("sport = :{port}")])?),
        Platform::Macos => macos_listener_pid(port, false)?,
        Platform::Windows => parse_netstat_pid(&run("netstat", &["-ano", "-p", "TCP"])?, port),
        Platform::Wsl => parse_netstat_pid(&run("netstat.exe", &["-ano", "-p", "TCP"])?, port),
    };
    pid.ok_or_else(|| BrowserError::Cdp(format!("no process listens on port {port}")))
}

#[derive(Debug, PartialEq)]
enum Listener {
    Nobody,
    /// `ss` and `libproc` show no PID for a socket of another user.
    Hidden,
    Pid(u32),
}

/// The `ss -ltnpH` row that takes the app's connections to `127.0.0.1:<port>`.
fn parse_ss_listener(output: &str, port: u16) -> Listener {
    let suffix = format!(":{port}");
    let accepts_loopback = |local: &str| {
        local
            .strip_suffix(suffix.as_str())
            .is_some_and(|host| matches!(host, "127.0.0.1" | "0.0.0.0" | "*" | "[::]"))
    };
    output
        .lines()
        .find(|line| line.split_whitespace().nth(3).is_some_and(accepts_loopback))
        .map_or(Listener::Nobody, |line| {
            parse_ss_pid(line).map_or(Listener::Hidden, Listener::Pid)
        })
}

/// `libproc` only inspects our own processes: an answering port with no listed PID is not ours.
fn macos_listener_from_pid(pid: Option<u32>, port: u16) -> Listener {
    pid.map_or_else(
        || {
            if crate::launch::listening(port) {
                Listener::Hidden
            } else {
                Listener::Nobody
            }
        },
        Listener::Pid,
    )
}

/// Like [`run`], but a failed command is an error: inside the Flatpak `flatpak-spawn` starts
/// even when the host has no such program. `nothing_found` is the exit code that only means
/// no match.
fn run_listing(
    program: &str,
    arguments: &[&str],
    nothing_found: Option<i32>,
) -> Result<String, BrowserError> {
    let output = crate::host::command(program).args(arguments).output()?;
    match output.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        code if code.is_some() && code == nothing_found => Ok(String::new()),
        _ => Err(BrowserError::Cdp(format!("{program} failed"))),
    }
}

fn localhost_listener(platform: Platform, port: u16) -> Result<Listener, BrowserError> {
    match platform {
        Platform::Linux => {
            let output = run_listing("ss", &["-ltnpH", &format!("sport = :{port}")], None)?;
            Ok(parse_ss_listener(&output, port))
        }
        Platform::Macos => Ok(macos_listener_from_pid(
            macos_listener_pid(port, true)?,
            port,
        )),
        Platform::Windows | Platform::Wsl => Err(BrowserError::Cdp(
            "the owner of a port is not read here".into(),
        )),
    }
}

/// PID of the Chromium that holds `profile`: its `SingletonLock` links to `<host>-<pid>`.
fn profile_lock_pid(profile: &str) -> Option<u32> {
    let target = std::fs::read_link(Path::new(profile).join("SingletonLock")).ok()?;
    target.to_str()?.rsplit('-').next()?.parse().ok()
}

/// The PID of a running Chromium that holds `profile`: its profile lock names it, it runs as
/// this user, and its command line runs that profile, so a PID reused by another program never
/// counts. `None` when no browser holds the profile. Inside a Flatpak the lock names a host
/// PID, which is checked on the host.
pub(crate) fn profile_holder(platform: Platform, profile: &str) -> Option<String> {
    let pid = profile_lock_pid(profile)?;
    let running = if crate::host::in_flatpak() {
        host_alive(&pid.to_string())
    } else {
        alive(pid)
    };
    if running && chromium_runs_profile(platform, pid, profile) {
        return Some(pid.to_string());
    }
    profile_browser_by_command_line(platform, profile)
}

/// PID of the Firefox that holds `profile`: its `lock` symlink is `<ip>:+<pid>` (or `<ip>:<pid>`).
fn firefox_lock_pid(profile: &str) -> Option<u32> {
    let target = std::fs::read_link(Path::new(profile).join("lock")).ok()?;
    let text = target.to_str()?;
    text.rsplit(['+', ':']).next()?.parse().ok()
}

/// The PID of a running Firefox-family browser that holds `profile` for this app: the lock
/// names it, it runs as this user, and its command line has `--profile <profile>` and a
/// `--remote-debugging-port`. The port may differ from the one this start chose: after the
/// leftover closes its port, the next start can pick another candidate or fallback (#820).
/// A reused PID or the user's own Firefox never counts. `None` when no such browser holds
/// the profile. Inside a Flatpak the lock names a host PID.
pub(crate) fn firefox_profile_holder(platform: Platform, profile: &str) -> Option<String> {
    if !matches!(platform, Platform::Linux | Platform::Macos) {
        return None;
    }
    if let Some(pid) = firefox_lock_pid(profile) {
        let running = if crate::host::in_flatpak() {
            host_alive(&pid.to_string())
        } else {
            alive(pid)
        };
        if running && firefox_holds_managed_profile(platform, pid, profile) {
            return Some(pid.to_string());
        }
    }
    firefox_browser_by_command_line(platform, profile)
}

/// The debugging port on `pid`'s command line, when that line is readable.
pub(crate) fn firefox_debug_port(platform: Platform, pid: &str) -> Option<u16> {
    process_command_line(platform, pid).and_then(|command| command_debug_port(&command))
}

/// Whether `pid` is the process listening on `port`. `Some(false)` when another process
/// holds the port. `None` when that cannot be told: Windows, WSL, `ss`/`lsof` failed, or
/// the socket belongs to another user.
pub(crate) fn pid_listens_on(platform: Platform, pid: &str, port: u16) -> Option<bool> {
    match localhost_listener(platform, port).ok()? {
        Listener::Nobody => Some(false),
        Listener::Hidden => None,
        Listener::Pid(found) => Some(found.to_string() == pid),
    }
}

fn firefox_holds_managed_profile(platform: Platform, pid: u32, profile: &str) -> bool {
    process_command_line(platform, &pid.to_string())
        .is_some_and(|command| command_runs_managed_firefox(&command, profile))
}

/// The main process of a managed Firefox of this user, found in the host's process list when
/// the lock is missing or names a reused PID.
fn firefox_browser_by_command_line(platform: Platform, profile: &str) -> Option<String> {
    if !matches!(platform, Platform::Linux | Platform::Macos) {
        return None;
    }
    let listing = run("ps", &["-x", "-ww", "-o", "pid=,command="]).ok()?;
    main_firefox_of_profile(&listing, profile)
}

fn main_firefox_of_profile(listing: &str, profile: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
        let main = command_runs_managed_firefox(command, profile);
        (main && pid.parse::<u32>().is_ok()).then(|| pid.to_owned())
    })
}

/// The app starts Firefox with `--profile <profile>` and `--remote-debugging-port=<port>`.
/// Wrappers such as Zen may reorder those arguments. Content processes (`-contentproc`) never
/// carry them. The port number is not required to match this start: a leftover keeps the port
/// it was launched with.
fn command_runs_managed_firefox(command: &str, profile: &str) -> bool {
    command_runs_firefox_profile(command, profile)
        && command_debug_port(command).is_some()
        && !command
            .split_whitespace()
            .any(|argument| argument == "-contentproc")
}

/// `ps` joins the arguments with spaces, so the port argument must end at a space or the end.
fn command_debug_port(command: &str) -> Option<u16> {
    const PREFIX: &str = "--remote-debugging-port=";
    command.match_indices(PREFIX).find_map(|(start, _)| {
        let before = command[..start].chars().next_back();
        if !before.is_none_or(|separator| separator == ' ') {
            None
        } else {
            let rest = &command[start + PREFIX.len()..];
            let digits = rest
                .chars()
                .take_while(|character| character.is_ascii_digit())
                .count();
            let after = rest[digits..].chars().next();
            (digits > 0 && after.is_none_or(|separator| separator == ' '))
                .then(|| rest[..digits].parse().ok())
                .flatten()
        }
    })
}

/// The main process of a Chromium of this user started with `--user-data-dir=<profile>`, found
/// in the host's process list. A Flatpak browser writes its sandbox PID into the profile lock,
/// which the host cannot use, so this is how such a browser is found.
fn profile_browser_by_command_line(platform: Platform, profile: &str) -> Option<String> {
    if !matches!(platform, Platform::Linux | Platform::Macos) {
        return None;
    }
    let listing = run("ps", &["-x", "-ww", "-o", "pid=,command="]).ok()?;
    main_browser_of_profile(&listing, profile)
}

/// PIDs whose command line runs `profile`, Chromium or Firefox.
fn pids_holding_profile(listing: &str, profile: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
            let holds = command_is_known_browser(command)
                && ((command_runs_chromium_profile(command, profile)
                    && !command
                        .split(' ')
                        .any(|argument| argument.starts_with("--type=")))
                    || command_runs_firefox_profile(command, profile));
            (holds && pid.parse::<u32>().is_ok()).then(|| pid.to_owned())
        })
        .collect()
}

/// Stops every browser of this user that still holds `profile`. Sign-out deletes profiles the
/// current browser selection no longer names, so a leftover holder has to be stopped first.
pub fn stop_browsers_holding(platform: Platform, profile: &str) -> Result<(), BrowserError> {
    if !matches!(platform, Platform::Linux | Platform::Macos) {
        return Ok(());
    }
    let listing = run_listing("ps", &["-x", "-ww", "-o", "pid=,command="], None)?;
    let mut errors = Vec::new();
    for pid in pids_holding_profile(&listing, profile) {
        let now = Instant::now();
        if let Err(error) = stop_pid(platform, &pid, now, now + EXIT_WAIT) {
            errors.push(error.to_string());
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(BrowserError::Cdp(errors.join("; ")))
    }
}

fn main_browser_of_profile(listing: &str, profile: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
        let main = command_runs_chromium_profile(command, profile)
            && !command
                .split(' ')
                .any(|argument| argument.starts_with("--type="));
        (main && pid.parse::<u32>().is_ok()).then(|| pid.to_owned())
    })
}

/// `kill -0` on the host: whether `pid` there runs as this user.
fn host_alive(pid: &str) -> bool {
    crate::host::command("kill")
        .args(["-0", pid])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Whether the browser listening on `port` runs `profile`. `None` when nothing listens or that
/// cannot be told: Windows, WSL, `ss`/`lsof` failed or saw no socket (another network
/// namespace), or a Firefox whose command line cannot be read. Chromium is told by the pid in
/// its profile lock or its `--user-data-dir` argument, Firefox by its `--profile` argument.
pub(crate) fn listener_runs_profile(
    platform: Platform,
    port: u16,
    engine: Engine,
    profile: &str,
) -> Option<Owner> {
    let pid = match localhost_listener(platform, port).ok()? {
        Listener::Nobody => return None,
        Listener::Hidden => return Some(Owner::Other),
        Listener::Pid(pid) => pid,
    };
    let own = match engine {
        Engine::Chromium => {
            profile_lock_pid(profile) == Some(pid) || chromium_runs_profile(platform, pid, profile)
        }
        Engine::Firefox => firefox_runs_profile(platform, pid, profile)?,
    };
    Some(if own {
        Owner::This { pid }
    } else {
        Owner::Other
    })
}

/// Whether `pid` runs as this user. `kill(pid, 0)` fails for another user's process, so a PID
/// taken over by another user never passes. Inside the Flatpak the PID is the host's and
/// cannot be signalled from the sandbox, and Windows is not told here.
pub(crate) fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        !crate::host::in_flatpak()
            // SAFETY: signal 0 sends nothing; it only checks that the process may be signalled.
            && i32::try_from(pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// A Firefox runs `profile` when its command line has `--profile <profile>`, the way the app
/// starts it. Without a readable command line a Chromium (the user's Chrome with remote
/// debugging on) is still known not to; anything else cannot be told.
fn firefox_runs_profile(platform: Platform, pid: u32, profile: &str) -> Option<bool> {
    let pid = pid.to_string();
    if let Some(command) = process_command_line(platform, &pid) {
        return Some(command_runs_firefox_profile(&command, profile));
    }
    is_chrome_image(&process_image_name(platform, &pid).ok()?).then_some(false)
}

fn process_command_line(platform: Platform, pid: &str) -> Option<String> {
    if !matches!(platform, Platform::Linux | Platform::Macos) {
        return None;
    }
    let command = run("ps", &["-ww", "-p", pid, "-o", "command="]).ok()?;
    let command = command.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

/// The process image, not an unrelated command that happens to name `--profile`.
fn command_is_known_browser(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or("");
    if is_firefox_image(first) || is_chrome_image(first) {
        return true;
    }
    let up_to_flag = command.split(" --").next().unwrap_or(command);
    is_firefox_image(up_to_flag) || is_chrome_image(up_to_flag)
}

fn command_runs_firefox_profile(command: &str, profile: &str) -> bool {
    // `ps` joins arguments with spaces and drops quotes. Match the full profile path, including
    // spaces, and reject both a longer glued token (`P` in `P-work`) and a following path word
    // (`P` in `P backup`).
    for prefix in ["--profile ", "--profile="] {
        let needle = format!("{prefix}{profile}");
        let Some(index) = command.find(&needle) else {
            continue;
        };
        let before_ok = command[..index]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace());
        if before_ok && firefox_profile_argument_ends(&command[index + needle.len()..]) {
            return true;
        }
    }
    false
}

fn firefox_profile_argument_ends(rest: &str) -> bool {
    match rest.chars().next() {
        None => true,
        Some(c) if c.is_whitespace() => {
            let rest = rest.trim_start();
            rest.is_empty() || rest.starts_with('-')
        }
        _ => false,
    }
}

/// Whether `pid` was started with `--user-data-dir=<profile>`. A Flatpak browser writes the PID
/// of its own namespace into `SingletonLock`, the same small number in every sandbox, so only
/// its command line tells it apart from another sandboxed browser.
fn chromium_runs_profile(platform: Platform, pid: u32, profile: &str) -> bool {
    process_command_line(platform, &pid.to_string())
        .is_some_and(|command| command_runs_chromium_profile(&command, profile))
}

/// `ps` joins the arguments with spaces, so the argument must end at a space or the end.
fn command_runs_chromium_profile(command: &str, profile: &str) -> bool {
    let wanted = format!("--user-data-dir={profile}");
    command.match_indices(&wanted).any(|(start, _)| {
        let before = command[..start].chars().next_back();
        let after = command[start + wanted.len()..].chars().next();
        before.is_none_or(|separator| separator == ' ')
            && after.is_none_or(|separator| separator == ' ')
    })
}

/// Lowercased basename: macOS `ps -o comm=` may return a full path.
fn image_base(image_name: &str) -> String {
    let trimmed = image_name.trim().trim_matches('"');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    base.to_ascii_lowercase()
}

pub(crate) fn is_chrome_image(image_name: &str) -> bool {
    let lowered = image_base(image_name);
    lowered.starts_with("chrome")
        || lowered.starts_with("google chrome")
        || lowered.starts_with("chromium")
        || lowered.starts_with("microsoft edge")
        || lowered.starts_with("microsoft-edge")
        || lowered.starts_with("msedge")
        || lowered.starts_with("brave")
        || lowered.starts_with("helium")
        || lowered.starts_with("vivaldi")
}

pub(crate) fn is_firefox_image(image_name: &str) -> bool {
    let lowered = image_base(image_name);
    ["firefox", "zen", "librewolf", "floorp"]
        .iter()
        .any(|name| lowered.starts_with(name))
}

fn process_image_name(platform: Platform, pid: &str) -> Result<String, BrowserError> {
    let filter = format!("PID eq {pid}");
    let csv_arguments = ["/FI", filter.as_str(), "/FO", "CSV", "/NH"];
    let output = match platform {
        Platform::Linux if crate::host::in_flatpak() => {
            run("cat", &[&format!("/proc/{pid}/comm")])?
        }
        Platform::Linux => std::fs::read_to_string(format!("/proc/{pid}/comm"))?,
        Platform::Macos => run("ps", &["-p", pid, "-o", "comm="])?,
        Platform::Windows => run("tasklist", &csv_arguments)?,
        Platform::Wsl => run("tasklist.exe", &csv_arguments)?,
    };
    Ok(output.split(',').next().unwrap_or_default().to_owned())
}

pub(crate) const EXIT_WAIT: Duration = Duration::from_secs(10);
const EXIT_POLL: Duration = Duration::from_millis(100);

/// Asks the browser holding `port` to quit with SIGTERM and waits until the process is gone, so
/// its profile is free again.
pub(crate) fn terminate_listener(platform: Platform, port: u16) -> Result<(), BrowserError> {
    let pid = browser_listener_pid(platform, port)?;
    let now = Instant::now();
    stop_pid(platform, &pid, now, now + EXIT_WAIT)
}

/// The PID of the browser listening on `port`; `None` when nothing listens or it is no browser.
pub(crate) fn browser_pid(platform: Platform, port: u16) -> Option<String> {
    browser_listener_pid(platform, port).ok()
}

/// Gives `pid` until `term_at` to exit by itself, then sends SIGTERM and waits until `give_up`.
/// Firefox on macOS keeps running after WebDriver BiDi `browser.close`, so the signal still follows.
pub(crate) fn stop_pid(
    platform: Platform,
    pid: &str,
    term_at: Instant,
    give_up: Instant,
) -> Result<(), BrowserError> {
    if !platform.uses_unix_paths() {
        return kill_pid(platform, pid);
    }
    if exited_by(pid, term_at)? {
        return Ok(());
    }
    crate::host::command("kill").args(["-TERM", pid]).output()?;
    if exited_by(pid, give_up)? {
        return Ok(());
    }
    Err(BrowserError::Cdp(format!(
        "pid {pid} did not exit after SIGTERM"
    )))
}

fn exited_by(pid: &str, deadline: Instant) -> Result<bool, BrowserError> {
    loop {
        let alive = crate::host::command("kill")
            .args(["-0", pid])
            .output()?
            .status
            .success();
        if !alive {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(EXIT_POLL);
    }
}

pub(crate) fn kill_listener(platform: Platform, port: u16) -> Result<(), BrowserError> {
    let pid = browser_listener_pid(platform, port)?;
    kill_pid(platform, &pid)
}

/// The PID listening on `port`, only when it is a browser: never signal anything else.
fn browser_listener_pid(platform: Platform, port: u16) -> Result<String, BrowserError> {
    let pid = listener_pid(platform, port)?.to_string();
    let image_name = process_image_name(platform, &pid)?;
    if !is_browser_image(&image_name) {
        return Err(BrowserError::Cdp(format!(
            "port {port} is held by a process that is no known browser, not killing it"
        )));
    }
    Ok(pid)
}

/// A known browser process image, including a renamed binary inside a browser app bundle.
fn is_browser_image(image_name: &str) -> bool {
    is_chrome_image(image_name) || is_firefox_image(image_name) || {
        let trimmed = image_name.trim().trim_matches('"');
        crate::config::Engine::classify(Path::new(trimmed)).is_some()
    }
}

pub(crate) fn kill_pid(platform: Platform, pid: &str) -> Result<(), BrowserError> {
    let (program, arguments): (&str, Vec<&str>) = match platform {
        Platform::Linux | Platform::Macos => ("kill", vec!["-KILL", pid]),
        Platform::Windows => ("taskkill", vec!["/PID", pid, "/T", "/F"]),
        Platform::Wsl => ("taskkill.exe", vec!["/PID", pid, "/T", "/F"]),
    };
    let status = crate::host::command(program)
        .args(arguments)
        .output()?
        .status;
    if status.success() {
        Ok(())
    } else {
        Err(BrowserError::Cdp(format!("{program} failed for pid {pid}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_main_browser_of_a_profile_in_the_process_list() {
        let listing = "\
  101 /app/chromium/chrome --type=renderer --user-data-dir=/p/teams
  102 /app/chromium/chrome --user-data-dir=/p/teams-other --headless
  103 /app/chromium/chrome --remote-debugging-port=9222 --user-data-dir=/p/teams --headless
";
        assert_eq!(
            main_browser_of_profile(listing, "/p/teams"),
            Some("103".into())
        );
        assert_eq!(main_browser_of_profile(listing, "/p/none"), None);
    }

    #[test]
    fn reads_pid_from_ss() {
        let line = r#"LISTEN 0 511 127.0.0.1:9222 0.0.0.0:* users:(("chrome",pid=4242,fd=45))"#;
        assert_eq!(parse_ss_pid(line), Some(4242));
        assert_eq!(parse_ss_pid(""), None);
    }

    #[test]
    fn only_chrome_images_are_killable() {
        assert!(is_chrome_image("\"chrome.exe\""));
        assert!(is_chrome_image("chrome\n"));
        assert!(is_chrome_image("Google Chrome"));
        assert!(is_chrome_image("Chromium"));
        assert!(is_chrome_image(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        ));
        assert!(is_chrome_image("/usr/bin/chromium"));
        assert!(is_chrome_image(
            "/Applications/Helium.app/Contents/MacOS/Helium"
        ));
        assert!(is_chrome_image(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
        ));
        assert!(is_chrome_image("microsoft-edge"));
        assert!(is_chrome_image("microsoft-edge-stable"));
        assert!(is_chrome_image(
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"
        ));
        assert!(is_chrome_image(
            "/Applications/Brave Origin.app/Contents/MacOS/Brave Origin"
        ));
        assert!(is_chrome_image("Vivaldi"));
        assert!(!is_chrome_image("\"wslrelay.exe\""));
        assert!(!is_chrome_image(
            "/Applications/Firefox.app/Contents/MacOS/firefox"
        ));
        assert!(!is_chrome_image(""));
    }

    #[test]
    fn firefox_family_images_are_recognised() {
        assert!(is_firefox_image(
            "/Applications/Firefox.app/Contents/MacOS/firefox"
        ));
        assert!(is_firefox_image("/Applications/Zen.app/Contents/MacOS/zen"));
        assert!(is_firefox_image("zen-browser\n"));
        assert!(is_firefox_image("librewolf"));
        assert!(!is_firefox_image("/usr/bin/chromium"));
        assert!(!is_firefox_image(""));
    }

    #[test]
    fn known_browser_images_are_accepted_and_others_are_not() {
        assert!(is_browser_image("Google Chrome"));
        assert!(is_browser_image("zen-browser\n"));
        assert!(is_browser_image("google-chrome-stable"));
        assert!(!is_browser_image("Safari"));
        assert!(!is_browser_image("python3"));
        assert!(!is_browser_image(""));
    }

    #[test]
    fn a_firefox_runs_the_profile_its_command_line_names() {
        let profile = "/Users/joe/Library/Application Support/rusty-teams-firefox";
        let own = format!(
            "/Applications/Zen.app/Contents/MacOS/zen --remote-debugging-port=9221 --profile {profile} --no-remote https://teams.cloud.microsoft/"
        );
        assert!(command_runs_firefox_profile(&own, profile));
        assert!(command_runs_firefox_profile(
            &format!("firefox --profile {profile}"),
            profile
        ));
        assert!(!command_runs_firefox_profile(
            &format!("firefox --profile {profile}-work --no-remote"),
            profile
        ));
        assert!(!command_runs_firefox_profile(
            &format!("firefox --profile {profile} backup --no-remote"),
            profile
        ));
        assert!(command_runs_firefox_profile(
            &format!("firefox --profile={profile}"),
            profile
        ));
        assert!(!command_runs_firefox_profile(
            "/Applications/Zen.app/Contents/MacOS/zen --remote-debugging-port=9222",
            profile
        ));
        assert!(!command_runs_firefox_profile(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome --remote-debugging-port=9222",
            profile
        ));
    }

    /// A process that init adopts at once, so it is reaped when it exits.
    #[cfg(unix)]
    fn orphan(script: &str) -> String {
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("({script}) >/dev/null 2>&1 & echo $!")])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_quits_by_itself_gets_no_signal() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("signalled");
        let pid = orphan(&format!(
            "trap 'touch {}; exit 3' TERM; sleep 0.3 & wait",
            marker.display()
        ));
        let start = Instant::now();
        stop_pid(
            Platform::Linux,
            &pid,
            start + Duration::from_secs(5),
            start + Duration::from_secs(6),
        )
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(!marker.exists(), "the process got SIGTERM");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_still_running_at_the_grace_end_gets_sigterm() {
        let pid = orphan("exec sleep 30");
        let start = Instant::now();
        stop_pid(
            Platform::Linux,
            &pid,
            start + Duration::from_millis(300),
            start + Duration::from_secs(5),
        )
        .unwrap();
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_ignores_sigterm_is_an_error_at_the_deadline() {
        let pid = orphan("trap '' TERM; exec sleep 30");
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        let outcome = stop_pid(
            Platform::Linux,
            &pid,
            start,
            start + Duration::from_millis(500),
        );
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status();
        assert!(outcome.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn reads_the_pid_from_a_profile_lock() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().to_str().unwrap();
        assert_eq!(profile_lock_pid(profile), None);
        std::os::unix::fs::symlink(
            "my-host-name-363277",
            directory.path().join("SingletonLock"),
        )
        .unwrap();
        assert_eq!(profile_lock_pid(profile), Some(363277));
    }

    #[cfg(unix)]
    #[test]
    fn reads_the_pid_from_a_firefox_profile_lock() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().to_str().unwrap();
        assert_eq!(firefox_lock_pid(profile), None);
        std::os::unix::fs::symlink("127.0.1.1:+2592354", directory.path().join("lock")).unwrap();
        assert_eq!(firefox_lock_pid(profile), Some(2592354));
        std::fs::remove_file(directory.path().join("lock")).unwrap();
        std::os::unix::fs::symlink("127.0.0.1:4242", directory.path().join("lock")).unwrap();
        assert_eq!(firefox_lock_pid(profile), Some(4242));
    }

    #[test]
    fn finds_the_main_firefox_of_a_profile_in_the_process_list() {
        let listing = "\
  201 /usr/lib/firefox/firefox -contentproc -parentPid 200 2 tab
  202 /usr/lib/firefox/firefox --profile /p/other --remote-debugging-port=9222
  203 /opt/zen-browser-bin/zen-bin --headless --no-remote --profile /p/teams --remote-debugging-port=9222 about:blank
";
        assert_eq!(
            main_firefox_of_profile(listing, "/p/teams"),
            Some("203".into())
        );
        assert_eq!(main_firefox_of_profile(listing, "/p/none"), None);
    }

    #[test]
    fn a_managed_firefox_command_line_names_the_profile_and_a_debug_port() {
        let profile = "/tmp/rusty-teams-firefox";
        let zen = format!(
            "/opt/zen-browser-bin/zen-bin --headless --no-remote --profile {profile} --remote-debugging-port=9221 https://teams.cloud.microsoft/"
        );
        assert!(command_runs_managed_firefox(&zen, profile));
        assert_eq!(command_debug_port(&zen), Some(9221));
        assert!(command_runs_managed_firefox(
            &format!("firefox --remote-debugging-port=9222 --profile {profile} --no-remote"),
            profile
        ));
        assert!(!command_runs_managed_firefox(
            &format!("firefox --profile {profile}"),
            profile
        ));
        assert!(!command_runs_managed_firefox(
            "/usr/lib/firefox/firefox --remote-debugging-port=9222",
            profile
        ));
        assert!(!command_runs_managed_firefox(
            &format!(
                "/usr/lib/firefox/firefox -contentproc --profile {profile} --remote-debugging-port=9222"
            ),
            profile
        ));
        assert!(!command_runs_managed_firefox(
            &format!("firefox --profile {profile}-work --remote-debugging-port=9222 --no-remote"),
            profile
        ));
        assert_eq!(
            command_debug_port("firefox --remote-debugging-port=9222x"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_process_on_the_old_debug_port_is_not_the_firefox_holder() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id().to_string();
        assert_eq!(pid_listens_on(Platform::Linux, &pid, port), Some(true));
        assert_eq!(pid_listens_on(Platform::Linux, "1", port), Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn a_reused_firefox_lock_pid_is_not_the_profile_holder() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().to_str().unwrap();
        let pid = orphan("exec sleep 30");
        std::os::unix::fs::symlink(format!("127.0.1.1:+{pid}"), directory.path().join("lock"))
            .unwrap();
        assert_eq!(firefox_profile_holder(Platform::Linux, profile), None);
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid])
            .status();
    }

    #[test]
    fn a_listing_names_the_browser_that_holds_a_profile() {
        let profile = "/home/joe/snap/firefox/common/rusty-teams-firefox";
        let listing = format!(
            "  11 /usr/bin/firefox --profile {profile} --no-remote\n  12 /usr/bin/firefox --profile {profile}-personal\n  13 sleep 30\n  14 sleep --profile {profile}\n"
        );
        assert_eq!(
            pids_holding_profile(&listing, profile),
            vec!["11".to_owned()]
        );
    }

    #[test]
    fn a_chromium_runs_the_profile_its_command_line_names() {
        let profile = "/home/joe/.var/app/org.chromium.Chromium/data/rusty-teams-chrome";
        let own = format!(
            "/app/chromium/chrome --remote-debugging-port=9222 --user-data-dir={profile} --headless=new"
        );
        assert!(command_runs_chromium_profile(&own, profile));
        assert!(command_runs_chromium_profile(
            &format!("chrome --user-data-dir={profile}"),
            profile
        ));
        assert!(!command_runs_chromium_profile(
            &own.replace("rusty-teams-chrome", "rusty-teams-chrome-personal"),
            profile
        ));
        assert!(!command_runs_chromium_profile(
            &format!("chrome --user-data-dir={profile}-2 --headless=new"),
            profile
        ));
        assert!(!command_runs_chromium_profile(
            "/app/chromium/chrome --remote-debugging-port=9222",
            profile
        ));
    }

    #[test]
    fn reads_the_loopback_listener_from_ss() {
        let own = r#"LISTEN 0 10 127.0.0.1:9555 0.0.0.0:* users:(("helium",pid=363277,fd=84))"#;
        assert_eq!(parse_ss_listener(own, 9555), Listener::Pid(363277));
        let other_user = "LISTEN 0 128 0.0.0.0:9555 0.0.0.0:*";
        assert_eq!(parse_ss_listener(other_user, 9555), Listener::Hidden);
        assert_eq!(parse_ss_listener("", 9555), Listener::Nobody);
        assert_eq!(parse_ss_listener(own, 95), Listener::Nobody);
        let ipv6_only = r#"LISTEN 0 10 [::1]:9555 [::]:* users:(("chrome",pid=7,fd=3))"#;
        assert_eq!(parse_ss_listener(ipv6_only, 9555), Listener::Nobody);
        let both = format!("{ipv6_only}\n{own}");
        assert_eq!(parse_ss_listener(&both, 9555), Listener::Pid(363277));
    }

    #[test]
    fn maps_macos_listener_pid_to_listener_state() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(
            macos_listener_from_pid(Some(4242), port),
            Listener::Pid(4242)
        );
        assert_eq!(macos_listener_from_pid(None, port), Listener::Hidden);
        assert_eq!(macos_listener_from_pid(None, 0), Listener::Nobody);
    }

    #[test]
    fn loopback_match_distinguishes_exact_wildcard_and_other() {
        use std::net::{Ipv4Addr, Ipv6Addr};

        assert_eq!(
            loopback_match(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Some(LoopbackMatch::Exact)
        );
        assert_eq!(
            loopback_match(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            Some(LoopbackMatch::Wildcard)
        );
        assert_eq!(
            loopback_match(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            Some(LoopbackMatch::Wildcard)
        );
        assert_eq!(
            loopback_match(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped())),
            Some(LoopbackMatch::Exact)
        );
        assert_eq!(loopback_match(IpAddr::V6(Ipv6Addr::LOCALHOST)), None);
        assert_eq!(
            loopback_match(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_listener_pid_finds_own_loopback_listener() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(
            macos_listener_pid(port, true).unwrap(),
            Some(std::process::id())
        );
        assert_eq!(
            macos_listener_pid(port, false).unwrap(),
            Some(std::process::id())
        );
    }

    #[test]
    fn reads_pid_from_netstat() {
        let table = "  TCP    127.0.0.1:19222        0.0.0.0:0              LISTENING       111\r\n  TCP    127.0.0.1:9222         0.0.0.0:0              LISTENING       5150\r\n  TCP    127.0.0.1:9222         127.0.0.1:50000        ESTABLISHED     5150\r\n";
        assert_eq!(parse_netstat_pid(table, 9222), Some(5150));
        assert_eq!(parse_netstat_pid(table, 9333), None);
    }
}
