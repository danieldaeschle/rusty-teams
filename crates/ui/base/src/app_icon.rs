/// The picture the desktop shows for the app.
const RUSTY_TEAMS_ICON_PNG: &[u8] = include_bytes!("../../../app/assets/icon/teams-fast-256.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AppIcon {
    #[default]
    RustyTeams,
}

impl AppIcon {
    pub const ALL: [AppIcon; 1] = [AppIcon::RustyTeams];

    pub fn key(self) -> &'static str {
        match self {
            AppIcon::RustyTeams => "rusty-teams",
        }
    }

    pub fn from_key(key: &str) -> Option<AppIcon> {
        AppIcon::ALL.into_iter().find(|icon| icon.key() == key)
    }

    pub fn png(self) -> &'static [u8] {
        match self {
            AppIcon::RustyTeams => RUSTY_TEAMS_ICON_PNG,
        }
    }
}
