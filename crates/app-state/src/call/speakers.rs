use mcp::ActiveSpeaker;

use super::model::{ActiveCall, CallKind, CallModel};

/// The chat a meeting's speakers are kept under for local agents. Other calls keep none.
pub(super) fn speaker_log_chat(call: &ActiveCall) -> Option<&str> {
    (call.model.kind == CallKind::Meeting)
        .then(|| call.chat_thread())
        .flatten()
}

/// The meeting mixer never lists the user, but a roster with two endpoints of the same
/// account can, so the user is dropped here.
pub(super) fn meeting_speakers(model: &CallModel, mris: &[String]) -> Vec<ActiveSpeaker> {
    mris.iter()
        .filter(|mri| model.own_mri.as_ref() != Some(*mri))
        .map(|mri| ActiveSpeaker {
            mri: mri.clone(),
            display_name: model
                .tiles
                .iter()
                .find(|tile| tile.mri == *mri)
                .map(|tile| tile.name.clone())
                .filter(|name| !name.is_empty()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::Tile;

    fn meeting() -> CallModel {
        let mut model = CallModel::meeting("Standup", false);
        model.own_mri = Some("8:orgid:me".to_owned());
        model.tiles = vec![
            Tile::invited("8:orgid:me", "Me"),
            Tile::invited("8:orgid:ana", "Ana"),
            Tile::invited("8:orgid:nameless", ""),
        ];
        model
    }

    fn mris(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| format!("8:orgid:{name}")).collect()
    }

    #[test]
    fn speakers_carry_their_tile_names_without_the_user() {
        let speakers = meeting_speakers(&meeting(), &mris(&["me", "ana", "nameless", "guest"]));
        let named: Vec<(&str, Option<&str>)> = speakers
            .iter()
            .map(|speaker| (speaker.mri.as_str(), speaker.display_name.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                ("8:orgid:ana", Some("Ana")),
                ("8:orgid:nameless", None),
                ("8:orgid:guest", None),
            ]
        );
    }

    #[test]
    fn only_meetings_keep_speakers() {
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let mut call = ActiveCall::new(
            1,
            meeting(),
            commands,
            Some("19:meeting".to_owned()),
            calling::VideoHub::new(updates),
        );
        assert_eq!(speaker_log_chat(&call), Some("19:meeting"));
        call.model.kind = CallKind::Group;
        assert_eq!(speaker_log_chat(&call), None);
    }
}
