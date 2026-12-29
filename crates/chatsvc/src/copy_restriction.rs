use serde_json::Value;

const ENFORCED: &str = "isCopyRestrictionEnforced";

/// Whether Teams forbids copying out of a chat or a team, as the chat service aggregator tells it:
/// the organizer of a meeting can forbid it, and so can a sensitivity label. The label of a team
/// can bring one for its content along.
pub fn copy_blocked(conversation: &Value) -> bool {
    told_copy_block(conversation) == Some(true)
}

/// None when the answer has none of the fields: then nothing is known.
pub(crate) fn told_copy_block(conversation: &Value) -> Option<bool> {
    let label = &conversation["sensitivityLabel"];
    [
        &conversation["meetingInformation"],
        &label["protectTeamsLabelAction"],
        &label["defaultContentLabel"]["protectTeamsLabelAction"],
    ]
    .iter()
    .filter_map(|source| source[ENFORCED].as_bool())
    .reduce(|one, other| one || other)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_meeting_or_a_label_can_forbid_copying() {
        let enforced = json!({"isCopyRestrictionEnforced": true});
        for blocked in [
            json!({"meetingInformation": enforced}),
            json!({"sensitivityLabel": {"id": "l", "protectTeamsLabelAction": enforced}}),
            json!({"sensitivityLabel": {"defaultContentLabel": {"protectTeamsLabelAction": enforced}}}),
        ] {
            assert!(copy_blocked(&blocked), "{blocked}");
        }
        for free in [
            json!({}),
            json!({"meetingInformation": null, "sensitivityLabel": null}),
            json!({"meetingInformation": {"isCopyRestrictionEnforced": false}}),
            json!({"sensitivityLabel": {"id": "l"}}),
        ] {
            assert!(!copy_blocked(&free), "{free}");
        }
    }
}
