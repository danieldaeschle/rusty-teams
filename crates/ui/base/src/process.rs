/// Whether a process with this id runs, also one of another user. When that cannot be told, it
/// counts as running: a caller removes only what a process that is gone left behind.
pub fn is_running(process_id: u32) -> bool {
    platform::is_running(process_id)
}

#[cfg(unix)]
mod platform {
    pub fn is_running(process_id: u32) -> bool {
        // `kill` takes 0 and negative ids for process groups; no process has one of those.
        let Ok(process_id) = libc::pid_t::try_from(process_id) else {
            return false;
        };
        if process_id <= 0 {
            return false;
        }
        let signalled = unsafe { libc::kill(process_id, 0) } == 0;
        signalled || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(windows)]
mod platform {
    use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    pub fn is_running(process_id: u32) -> bool {
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) } {
            Ok(handle) => {
                // Signalled once the process has exited, also while a handle still keeps it known.
                let exited = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
                let _ = unsafe { CloseHandle(handle) };
                !exited
            }
            // No process has the id. Any other failure, such as one of another user, is a process.
            Err(error) => error.code() != E_INVALIDARG,
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub fn is_running(_process_id: u32) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::is_running;

    #[test]
    fn this_process_runs_and_one_that_exited_does_not() {
        assert!(is_running(std::process::id()));
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "exit"]);
            command
        } else {
            std::process::Command::new("true")
        };
        let mut child = command.spawn().unwrap();
        let process_id = child.id();
        child.wait().unwrap();
        assert!(!is_running(process_id));
    }
}
