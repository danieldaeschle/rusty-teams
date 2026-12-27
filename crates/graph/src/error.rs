pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Session(#[from] session::Error),
    #[error("unexpected Graph answer: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("refusing to follow a next link outside Graph")]
    ForeignNextLink,
    #[error("cannot decode a binary answer: {0}")]
    Decode(String),
    #[error("you are not a member of this chat")]
    NotAMember,
    #[error("cannot upload an empty file")]
    EmptyUpload,
    #[error("upload failed: {0}")]
    Upload(String),
    /// The file is in the drive, but the organization refused the share (`sharingFailed`)
    /// or nobody in the chat could be invited.
    #[error("sharing denied: {0}")]
    SharingDenied(String),
    #[error("the library item changed or cannot be modified safely; refresh the folder")]
    LibraryItemChanged,
    #[error("the folder has an item of this name already")]
    LibraryNameTaken,
    #[error("the library change could not be confirmed; refresh the folder before retrying")]
    LibraryMutationUnconfirmed,
    #[error("download failed: {0}")]
    Download(String),
}
