//! The Teams options of a meeting under the names the command uses ([`mcp::MEETING_OPTIONS`]).

use std::collections::BTreeMap;

use app_base::ui_locale::tr;
use calling::MeetingOptions;
use calling::meeting_options::{BYPASS_CHOICES, CHAT_CHOICES, PRESENTER_CHOICES};

/// What Teams calls each value, in the order of [`mcp::MEETING_OPTIONS`]. None: on or off.
fn choices(name: &str) -> Option<&'static [(&'static str, &'static str)]> {
    match name {
        "lobby" => Some(&BYPASS_CHOICES),
        "present" => Some(&PRESENTER_CHOICES),
        "chat" => Some(&CHAT_CHOICES),
        _ => None,
    }
}

fn values(name: &str) -> &'static [&'static str] {
    let found = mcp::MEETING_OPTIONS
        .iter()
        .find(|(known, _)| *known == name);
    found.map_or(&[], |(_, values)| values)
}

/// The value of Teams for a value of the command.
fn wire(name: &str, value: &str) -> Option<&'static str> {
    let index = values(name).iter().position(|known| *known == value)?;
    Some(choices(name)?.get(index)?.0)
}

/// The value of the command, or what Teams says when it has no word for it.
fn word(name: &str, wire: &str) -> String {
    let index =
        choices(name).and_then(|choices| choices.iter().position(|(known, _)| *known == wire));
    let known = index.and_then(|index| values(name).get(index).copied());
    known.unwrap_or(wire).to_owned()
}

pub fn named(options: &MeetingOptions) -> BTreeMap<String, String> {
    let on_off = |on: bool| if on { "on" } else { "off" }.to_owned();
    [
        ("lobby", word("lobby", &options.bypass_lobby)),
        ("present", word("present", &options.presenters)),
        ("chat", word("chat", &options.meeting_chat)),
        ("mic", on_off(options.attendee_mic)),
        ("camera", on_off(options.attendee_camera)),
        ("reactions", on_off(options.reactions)),
        ("record", on_off(options.record_automatically)),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into()
}

pub fn edited(mut options: MeetingOptions, changes: &BTreeMap<String, String>) -> MeetingOptions {
    for (name, value) in changes {
        let on = value == "on";
        let list = wire(name, value).map(str::to_owned);
        match (name.as_str(), list) {
            ("lobby", Some(value)) => options.bypass_lobby = value,
            ("present", Some(value)) => options.presenters = value,
            ("chat", Some(value)) => options.meeting_chat = value,
            ("mic", _) => options.attendee_mic = on,
            ("camera", _) => options.attendee_camera = on,
            ("reactions", _) => options.reactions = on,
            ("record", _) => options.record_automatically = on,
            _ => {}
        }
    }
    options
}

/// One line for each change, in the words of the options dialog.
pub fn detail(changes: &BTreeMap<String, String>) -> Vec<String> {
    let choice = |key: &str| tr(&format!("calls.options.choice.{key}"));
    changes
        .iter()
        .flat_map(|(name, value)| {
            // Teams has no green room then, see `MeetingOptions::has_green_room`.
            let no_green_room = (name == "present" && value != "me")
                .then(|| format!("{}: {}", tr("calls.options.green_room"), choice("off")));
            let label = tr(match name.as_str() {
                "lobby" => "calls.options.bypass_lobby",
                "present" => "calls.options.presenters",
                "chat" => "calls.options.chat",
                "mic" => "calls.options.attendee_mic",
                "camera" => "calls.options.attendee_camera",
                "reactions" => "calls.options.reactions",
                _ => "calls.options.record",
            });
            let value = choice(match value.as_str() {
                "everyone" => "everyone",
                "trusted" => "people_in_my_org_and_trusted_orgs",
                "org" => "people_in_my_org",
                "org-no-guests" => "people_in_my_org_no_guests",
                "invited" => "people_i_invite",
                "me" => "only_me",
                "meeting" => "in_meeting_only",
                "on" => "on",
                _ => "off",
            });
            [format!("{label}: {value}")]
                .into_iter()
                .chain(no_green_room)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn options() -> MeetingOptions {
        let option = |name: &str, value: &str| json!({"name": name, "currentValue": value});
        MeetingOptions::from_response(&json!({"options": [
            option("AutoAdmittedUsers", "EveryoneInCompany"),
            option("PresenterOption", "SpecificPeople"),
            option("AttendeeRestrictions", "UnRestricted"),
            option("AllowMeetingChat", "Enabled"),
        ]}))
        .unwrap()
    }

    fn one(name: &str, value: &str) -> BTreeMap<String, String> {
        [(name.to_owned(), value.to_owned())].into()
    }

    #[test]
    fn every_value_can_be_set_and_is_read_back_the_same() {
        for (name, values) in mcp::MEETING_OPTIONS {
            if let Some(choices) = choices(name) {
                assert_eq!(choices.len(), values.len(), "{name}");
            }
            for value in values {
                let changed = edited(options(), &one(name, value));
                assert_eq!(named(&changed)[name], *value, "{name}");
            }
        }
    }

    #[test]
    fn only_the_named_option_is_written() {
        let before = options();
        assert_eq!(named(&before)["present"], "SpecificPeople");
        let writes = before.changes(&edited(before.clone(), &one("lobby", "me")));
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].value, json!("OrganizerOnly"));
    }

    #[test]
    fn the_card_says_that_open_presenters_end_the_green_room() {
        assert_eq!(detail(&one("present", "everyone")).len(), 2);
        assert_eq!(detail(&one("present", "me")).len(), 1);
        assert_eq!(detail(&one("chat", "on")).len(), 1);
    }

    #[test]
    fn the_card_says_every_change_in_the_words_of_the_dialog() {
        for (name, values) in mcp::MEETING_OPTIONS {
            for value in values {
                let lines = detail(&one(name, value));
                assert!(!lines[0].contains("calls.options"), "{lines:?}");
                if let Some(choices) = choices(name) {
                    let index = values.iter().position(|known| known == value).unwrap();
                    assert!(lines[0].ends_with(choices[index].1), "{lines:?}");
                }
            }
        }
    }
}
