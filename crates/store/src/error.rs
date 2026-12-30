pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot create the data directory {path}: {source}")]
    DataDirectory {
        path: String,
        source: std::io::Error,
    },
    #[error("no platform data directory available")]
    NoDataDirectory,
    #[error("database schema version {found} is newer than this build supports ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },
    #[error("image file cache: {0}")]
    ImageFiles(#[from] std::io::Error),
    #[error("cannot access Google Calendar credentials in the OS keyring")]
    GoogleCredentials,
    #[error("database lock poisoned")]
    Poisoned,
    #[error("cannot lock the file upload queue")]
    UploadLock,
}

impl Error {
    /// For logs that people share: without the path, which names the computer's user.
    pub fn without_path(&self) -> String {
        match self {
            Error::DataDirectory { source, .. } => {
                format!("cannot use the data directory: {source}")
            }
            Error::Sqlite(error) => match error.sqlite_error() {
                Some(code) => format!("database error: {code}"),
                None => "database error".to_owned(),
            },
            other => other.to_string(),
        }
    }

    /// Opening the same file again gives the same error.
    pub fn is_permanent(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match self {
            Error::Sqlite(error) => matches!(
                error.sqlite_error_code(),
                Some(DatabaseCorrupt | NotADatabase)
            ),
            Error::SchemaTooNew { .. } => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Error, Store};

    #[test]
    fn a_broken_or_newer_file_stays_unopened_but_a_missing_folder_may_come() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.sqlite3");
        std::fs::write(&path, [b'x'; 8192]).unwrap();
        assert!(Store::open(&path).err().unwrap().is_permanent());

        let newer = Error::SchemaTooNew {
            found: 2,
            supported: 1,
        };
        assert!(newer.is_permanent());
        // A file where the folder should be.
        let error = Store::open(&path.join("cache.sqlite3")).err().unwrap();
        assert!(!error.is_permanent());
        let folder = folder.path().file_name().unwrap().to_str().unwrap();
        assert!(error.to_string().contains(folder));
        assert!(!error.without_path().contains(folder));
    }
}
