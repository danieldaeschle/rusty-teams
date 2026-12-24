/// The picture the desktop shows for the app.
const RUSTY_TEAMS_ICON_PNG: &[u8] = include_bytes!("../../../app/assets/icon/teams-fast-256.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppIcon {
    #[default]
    RustyTeams,
    Blue,
}

impl AppIcon {
    pub const ALL: [Self; 2] = [Self::RustyTeams, Self::Blue];

    pub fn key(self) -> &'static str {
        match self {
            AppIcon::RustyTeams => "rusty-teams",
            Self::Blue => "rusty-blue",
        }
    }

    pub fn from_key(key: &str) -> Option<AppIcon> {
        AppIcon::ALL.into_iter().find(|icon| icon.key() == key)
    }

    pub fn png(self) -> &'static [u8] {
        match self {
            AppIcon::RustyTeams => RUSTY_TEAMS_ICON_PNG,
            Self::Blue => include_bytes!("../../../app/assets/icon/teams-blue-256.png"),
        }
    }
}
