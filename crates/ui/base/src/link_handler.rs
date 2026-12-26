//! Rusty Teams as an app for Teams links (`msteams:`) on Windows: it offers itself, and the user
//! picks it in the Windows settings. Nothing that another app registered is touched.

use std::io;
use std::path::Path;

/// Another app started this one with a link. The link is the last argument.
pub const HANDLED_LINK_FLAG: &str = "--handled-link";
const SCHEMES: [&str; 2] = ["msteams", "web+msteams"];
const REGISTERED_APPS: &str = "Software\\RegisteredApplications";

/// Whether the arguments start the app with a link and something is wrong with them. The link comes
/// from other apps and web pages: one with a quote in it could add flags of its own.
pub fn is_tampered(arguments: &[String]) -> bool {
    let Some(flag) = arguments.iter().position(|it| it == HANDLED_LINK_FLAG) else {
        return false;
    };
    match &arguments[flag + 1..] {
        [link] => !SCHEMES.iter().any(|scheme| {
            link.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
                && link[scheme.len()..].starts_with(':')
        }),
        _ => true,
    }
}

/// The names of one account's entries: each account can be offered.
struct Names {
    app: String,
    link_type: String,
    capabilities: String,
}

fn names(account: Option<&str>, app: &str) -> Names {
    let id = store::account::scoped_for("RustyTeams", account);
    Names {
        app: app.to_owned(),
        link_type: format!("{id}.link"),
        capabilities: format!("Software\\{id}\\Capabilities"),
    }
}

/// Key, name and text of every entry, all below the current user.
fn entries(names: &Names, executable: &Path, account: &[String]) -> Vec<[String; 3]> {
    let program = executable.display();
    let link_type = format!("Software\\Classes\\{}", names.link_type);
    let account: String = account.iter().map(|part| format!(" {part}")).collect();
    let entry = |key: &str, name: &str, text: String| [key.to_owned(), name.to_owned(), text];
    let mut entries = vec![
        entry(&link_type, "", format!("URL:{}", names.app)),
        entry(&link_type, "URL Protocol", String::new()),
        entry(
            &format!("{link_type}\\DefaultIcon"),
            "",
            format!("\"{program}\",0"),
        ),
        entry(
            &format!("{link_type}\\shell\\open\\command"),
            "",
            format!("\"{program}\"{account} {HANDLED_LINK_FLAG} \"%1\""),
        ),
        entry(&names.capabilities, "ApplicationName", names.app.clone()),
        entry(
            &names.capabilities,
            "ApplicationDescription",
            names.app.clone(),
        ),
    ];
    let schemes = format!("{}\\URLAssociations", names.capabilities);
    entries.extend(SCHEMES.map(|scheme| entry(&schemes, scheme, names.link_type.clone())));
    // Last: with it Windows offers the app.
    entries.push(entry(
        REGISTERED_APPS,
        &names.app,
        names.capabilities.clone(),
    ));
    entries
}

fn own_names() -> Names {
    names(store::account::process().name(), &crate::app_name())
}

#[cfg(windows)]
pub fn is_offered() -> bool {
    registry::exists(REGISTERED_APPS, &own_names().app)
}

#[cfg(not(windows))]
pub fn is_offered() -> bool {
    false
}

#[cfg(windows)]
pub fn offer(on: bool) -> io::Result<()> {
    let names = own_names();
    if on {
        let account = store::account::process().arguments();
        for [key, name, text] in entries(&names, &std::env::current_exe()?, &account) {
            registry::write(&key, &name, &text)?;
        }
    } else {
        registry::remove_value(REGISTERED_APPS, &names.app)?;
        registry::remove_tree(&format!("Software\\Classes\\{}", names.link_type))?;
        let own = names.capabilities.trim_end_matches("\\Capabilities");
        registry::remove_tree(own)?;
    }
    registry::tell_windows();
    Ok(())
}

#[cfg(not(windows))]
pub fn offer(_on: bool) -> io::Result<()> {
    let _ = (own_names, entries);
    Ok(())
}

#[cfg(windows)]
mod registry {
    use std::io;

    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW,
        RegSetKeyValueW,
    };
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    use windows::core::HSTRING;

    fn outcome(status: WIN32_ERROR) -> io::Result<()> {
        status
            .ok()
            .map_err(|error| io::Error::other(error.message()))
    }

    fn removed(status: WIN32_ERROR) -> io::Result<()> {
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        outcome(status)
    }

    pub fn exists(key: &str, name: &str) -> bool {
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                None,
                None,
            )
            .is_ok()
        }
    }

    pub fn write(key: &str, name: &str, text: &str) -> io::Result<()> {
        let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        outcome(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(text.as_ptr().cast()),
                (text.len() * size_of::<u16>()) as u32,
            )
        })
    }

    pub fn remove_value(key: &str, name: &str) -> io::Result<()> {
        removed(unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
        })
    }

    pub fn remove_tree(key: &str) -> io::Result<()> {
        removed(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) })
    }

    pub fn tell_windows() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }

    #[test]
    fn a_key_is_written_found_and_removed() {
        let key = format!("Software\\RustyTeamsTest-{}", std::process::id());
        let below = format!("{key}\\shell");
        assert!(!exists(&below, "name"));
        write(&below, "name", "text").unwrap();
        write(&key, "other", "").unwrap();
        assert!(exists(&below, "name") && exists(&key, "other"));
        remove_value(&key, "other").unwrap();
        remove_value(&key, "other").unwrap();
        assert!(!exists(&key, "other"));
        remove_tree(&key).unwrap();
        remove_tree(&key).unwrap();
        assert!(!exists(&below, "name"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn a_link_cannot_add_flags() {
        let link = "msteams:/l/meetup-join/19%3Aa%40thread.v2/0?context=%7B%7D";
        for fine in [
            &["--demo"][..],
            &[HANDLED_LINK_FLAG, link],
            &[
                "--account",
                "work",
                HANDLED_LINK_FLAG,
                "MSTeams:/l/chat/0/0",
            ],
            &[HANDLED_LINK_FLAG, "web+msteams://teams.microsoft.com/l/x"],
        ] {
            assert!(!is_tampered(&arguments(fine)), "{fine:?}");
        }
        for wrong in [
            &[HANDLED_LINK_FLAG][..],
            &[HANDLED_LINK_FLAG, ""],
            &[HANDLED_LINK_FLAG, "--endpoint"],
            &[HANDLED_LINK_FLAG, "https://example.com"],
            &[HANDLED_LINK_FLAG, "msteams"],
            &[HANDLED_LINK_FLAG, link, "--endpoint", "http://example.com"],
        ] {
            assert!(is_tampered(&arguments(wrong)), "{wrong:?}");
        }
    }

    #[test]
    fn the_entries_offer_the_app_without_taking_the_links() {
        let program = Path::new("C:\\Apps\\Rusty Teams\\teams.exe");
        let own = names(Some("work"), "Rusty Teams (work)");
        let entries = entries(&own, program, &arguments(&["--account", "work"]));
        let text = |key: &str, name: &str| {
            let found = entries
                .iter()
                .find(|entry| entry[0] == key && entry[1] == name);
            found.map(|entry| entry[2].as_str())
        };
        assert_eq!(
            text(
                "Software\\Classes\\RustyTeams-work.link\\shell\\open\\command",
                ""
            ),
            Some("\"C:\\Apps\\Rusty Teams\\teams.exe\" --account work --handled-link \"%1\"")
        );
        let schemes = "Software\\RustyTeams-work\\Capabilities\\URLAssociations";
        assert_eq!(text(schemes, "msteams"), Some("RustyTeams-work.link"));
        assert_eq!(
            text(REGISTERED_APPS, "Rusty Teams (work)"),
            Some("Software\\RustyTeams-work\\Capabilities")
        );
        let taken = |entry: &[String; 3]| entry[0].starts_with("Software\\Classes\\msteams");
        assert!(!entries.iter().any(taken));
    }
}
