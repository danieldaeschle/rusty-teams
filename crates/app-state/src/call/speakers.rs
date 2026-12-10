use mcp::ActiveSpeaker;

use super::model::{CallKind, CallModel};

/// The people speaking in a meeting for local agents, without the user: the
/// meeting mixer never lists the user, but a roster with two endpoints of the
/// same account can.
pub(super) fn meeting_speakers(model: &CallModel, mris: &[String]) -> Option<Vec<ActiveSpeaker>> {
    if model.kind != CallKind::Meeting {
        return None;
    }
    let speakers = mris
        .iter()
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
        .collect();
    Some(speakers)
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
        let speakers =
            meeting_speakers(&meeting(), &mris(&["me", "ana", "nameless", "guest"])).unwrap();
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
    fn only_meetings_report_speakers() {
        let mut group = meeting();
        group.kind = CallKind::Group;
        assert!(meeting_speakers(&group, &mris(&["ana"])).is_none());
        assert_eq!(meeting_speakers(&meeting(), &[]), Some(Vec::new()));
    }
}
