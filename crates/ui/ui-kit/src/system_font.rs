//! The desktop's UI and monospace fonts, for the "System font" appearance choice.
//!
//! GNOME keeps them in `org.gnome.desktop.interface` (`font-name`,
//! `monospace-font-name`). Other desktops go through fontconfig's default
//! `sans-serif` and `monospace` families.

/// Family names read from the desktop. `None` means the desktop did not say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemFonts {
    pub ui: Option<String>,
    pub mono: Option<String>,
}

const STYLE_WORDS: &[&str] = &[
    "regular",
    "bold",
    "italic",
    "oblique",
    "light",
    "medium",
    "semibold",
    "semi-bold",
    "thin",
    "heavy",
    "black",
    "condensed",
    "book",
];

/// Turn a GSettings font description such as `Cantarell 11` or `Ubuntu Sans Bold 11`
/// into the bare family name.
pub fn family_from_description(description: &str) -> Option<String> {
    let text = description.trim().trim_matches('\'').trim();
    let family = text.split(',').next().unwrap_or(text);
    let mut words: Vec<&str> = family.split_whitespace().collect();
    while let Some(last) = words.last() {
        let is_size = last.parse::<f32>().is_ok();
        let is_style = STYLE_WORDS.contains(&last.to_ascii_lowercase().as_str());
        if words.len() > 1 && (is_size || is_style) {
            words.pop();
        } else {
            break;
        }
    }
    let family = words.join(" ");
    (!family.is_empty()).then_some(family)
}

#[cfg(target_os = "linux")]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(program);
    app_base::linux_fonts::keep_from(&mut command);
    let output = command
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

#[cfg(target_os = "linux")]
fn gsettings_font(key: &str) -> Option<String> {
    let value = command_output("gsettings", &["get", "org.gnome.desktop.interface", key])?;
    family_from_description(&value)
}

#[cfg(target_os = "linux")]
fn fontconfig_family(pattern: &str) -> Option<String> {
    let value = command_output("fc-match", &[pattern, "-f", "%{family[0]}"])?;
    family_from_description(&value)
}

/// Read the desktop fonts. Blocks on two or four short child processes, so call it
/// once at startup and when the user picks the system font.
#[cfg(target_os = "linux")]
pub fn detect() -> SystemFonts {
    SystemFonts {
        ui: gsettings_font("font-name").or_else(|| fontconfig_family("sans-serif")),
        mono: gsettings_font("monospace-font-name").or_else(|| fontconfig_family("monospace")),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn detect() -> SystemFonts {
    SystemFonts::default()
}

#[cfg(test)]
mod tests {
    use super::family_from_description;

    #[test]
    fn strips_the_size() {
        assert_eq!(
            family_from_description("'Cantarell 11'").as_deref(),
            Some("Cantarell")
        );
    }

    #[test]
    fn keeps_multi_word_families() {
        assert_eq!(
            family_from_description("'Ubuntu Sans 11'").as_deref(),
            Some("Ubuntu Sans")
        );
        assert_eq!(
            family_from_description("'Ubuntu Sans Mono 13'").as_deref(),
            Some("Ubuntu Sans Mono")
        );
    }

    #[test]
    fn strips_style_words_and_size() {
        assert_eq!(
            family_from_description("'Noto Sans Bold Italic 10.5'").as_deref(),
            Some("Noto Sans")
        );
    }

    #[test]
    fn takes_the_first_of_a_family_list() {
        assert_eq!(
            family_from_description("DejaVu Sans,Sans 10").as_deref(),
            Some("DejaVu Sans")
        );
    }

    #[test]
    fn rejects_empty_text() {
        assert_eq!(family_from_description("''"), None);
        assert_eq!(family_from_description("   "), None);
    }

    #[test]
    fn a_lone_word_is_never_stripped() {
        assert_eq!(family_from_description("Black").as_deref(), Some("Black"));
    }
}
