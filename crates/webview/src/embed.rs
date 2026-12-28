#[derive(Debug, Clone)]
pub struct EmbedSpec {
    pub parent: isize,
    pub url: String,
    pub background: u32,
    /// An app dialog: `url` is served from this html, its messages come back as `Message`.
    pub page_html: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedEvent {
    Navigated(String),
    NewWindow(String),
    Loaded,
    /// A message the served page posted.
    Message(String),
    /// Escape pressed while the page had the keyboard.
    Escape,
    Closed,
}
