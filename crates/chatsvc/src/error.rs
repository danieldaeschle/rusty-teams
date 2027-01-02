pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Session(#[from] session::Error),
    #[error("unexpected service answer: {0}")]
    UnexpectedAnswer(String),
    /// An older-page link that is no longer followed or no longer answered with a message list.
    #[error("older page link no longer usable: {0}")]
    StaleLink(String),
    /// Which meeting of a CalDAV series a date is cannot be told for sure, so nothing was sent.
    #[error("the dates of this CalDAV series cannot be read reliably")]
    UnreadableSeries,
    #[error("no Favorites folder in the conversation folders")]
    NoFavoritesFolder,
    #[error("unknown folder {0}")]
    UnknownFolder(String),
    #[error("folder {0} is a system folder")]
    SystemFolder(String),
    #[error("pin list changed twice while writing, giving up")]
    VersionConflict,
    #[error("GIFs are disabled by the organization")]
    GifsDisabled,
    /// HTTP 403, error code 209, sub-code `AclCheckFailed`: this account is not on the thread roster.
    #[error("no access to this chat")]
    AccessDenied,
    #[error("invalid event payload: {0}")]
    Decode(String),
    /// The agent has no app entitlement in this chat, such as a newer agent with an
    /// account of its own; removing it is not the app-removal request.
    #[error("this agent has no app in the chat to remove")]
    NoAgentEntitlement,
}
