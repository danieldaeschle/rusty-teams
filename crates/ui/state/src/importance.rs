use store::MessageImportance;

/// Teams strings "Important!" / "Urgent!", shown in capitals (`text-transform: uppercase`).
pub fn important_label() -> String {
    app_base::ui_locale::tr("state.importance.important")
}
pub fn urgent_label() -> String {
    app_base::ui_locale::tr("state.importance.urgent")
}

pub fn importance_label(importance: MessageImportance) -> Option<String> {
    match importance {
        MessageImportance::Unspecified | MessageImportance::Normal => None,
        MessageImportance::High => Some(important_label()),
        MessageImportance::Urgent => Some(urgent_label()),
    }
}

pub fn urgent_toast_title(sender: &str) -> String {
    app_base::ui_locale::tr_with("state.importance.urgent_toast", &[("sender", sender)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_match_the_teams_strings_in_capitals() {
        assert_eq!(importance_label(MessageImportance::Normal), None);
        assert_eq!(
            importance_label(MessageImportance::High),
            Some("IMPORTANT!".to_owned())
        );
        assert_eq!(
            importance_label(MessageImportance::Urgent),
            Some("URGENT!".to_owned())
        );
    }

    #[test]
    fn the_urgent_toast_title_names_the_sender() {
        assert_eq!(
            urgent_toast_title("Lea Schneider"),
            "Lea Schneider sent an urgent message"
        );
    }
}
