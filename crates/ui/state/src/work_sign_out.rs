//! The sign-out of the work account that another work email at the cold-start prompt asks for
//! (ADR 0031). It has a file of its own beside `sign-out-pending`: a build that does not know the
//! file ignores it, where it would read any other text in that marker as a sign-out of both
//! contexts (ADR 0058).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use store::account::Account;

use crate::account_context::TeamsContext;

pub const WORK_SIGN_OUT_FILE: &str = "sign-out-pending-work";

/// What the next start does: remove the work account, then sign in with `email`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSignOut {
    /// Empty once the user chose the personal context instead.
    pub email: String,
    /// The starts that could not finish it.
    #[serde(default)]
    pub attempts: u32,
}

impl WorkSignOut {
    pub fn new(email: &str) -> WorkSignOut {
        WorkSignOut {
            email: email.to_owned(),
            attempts: 0,
        }
    }

    pub fn path(account: &Account) -> Option<PathBuf> {
        account
            .data_local_dir()
            .map(|folder| folder.join(WORK_SIGN_OUT_FILE))
    }

    /// `None` when nothing is pending.
    pub fn load(path: &Path) -> io::Result<Option<WorkSignOut>> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let staged = path.with_extension("new");
        std::fs::write(&staged, serde_json::to_vec(self).map_err(io::Error::other)?)?;
        std::fs::rename(&staged, path)
    }

    /// Before the prompt asks again. A request older than the signed-in work account would remove
    /// that one, so it goes. In the personal context the old work account may still have to go,
    /// but the email typed for it no longer signs in.
    pub fn leave_for_prompt(path: &Path, signed_in: TeamsContext) -> io::Result<()> {
        if signed_in == TeamsContext::Work {
            return match std::fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        match WorkSignOut::load(path) {
            Ok(Some(request)) if !request.email.is_empty() => WorkSignOut {
                email: String::new(),
                ..request
            }
            .save(path),
            // The next start drops a request it cannot read.
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_back_and_leaves_no_staged_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(WORK_SIGN_OUT_FILE);
        let request = WorkSignOut {
            email: "bob@contoso.example".to_owned(),
            attempts: 1,
        };
        request.save(&path).unwrap();
        assert_eq!(WorkSignOut::load(&path).unwrap(), Some(request));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn switching_the_account_forgets_the_email_typed_before() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(WORK_SIGN_OUT_FILE);
        for signed_in in [TeamsContext::Work, TeamsContext::Personal] {
            WorkSignOut::leave_for_prompt(&path, signed_in).unwrap();
            assert!(!path.exists());
        }
        let request = WorkSignOut {
            email: "bob@contoso.example".to_owned(),
            attempts: 1,
        };
        request.save(&path).unwrap();
        WorkSignOut::leave_for_prompt(&path, TeamsContext::Personal).unwrap();
        let left = WorkSignOut::load(&path).unwrap().unwrap();
        assert_eq!((left.email.as_str(), left.attempts), ("", 1));
        request.save(&path).unwrap();
        WorkSignOut::leave_for_prompt(&path, TeamsContext::Work).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_file_that_is_no_request_is_an_error_and_not_a_request() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(WORK_SIGN_OUT_FILE);
        assert_eq!(WorkSignOut::load(&path).unwrap(), None);
        std::fs::write(&path, "{\"email\":").unwrap();
        assert!(WorkSignOut::load(&path).is_err());
    }
}
