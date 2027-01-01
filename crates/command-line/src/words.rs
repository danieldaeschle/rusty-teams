//! Tells a command from the app's own arguments. The console starter (`crates/app/starter`) compiles
//! this file by itself, so it uses nothing but the standard library.

const WITH_VALUE: &[&str] = &["--account", "--output", "-o"];

const NOUNS: &[&str] = &[
    "absence",
    "activity",
    "agent",
    "app",
    "attendance",
    "availability",
    "calendar",
    "call",
    "conversation",
    "device",
    "draft",
    "event",
    "file",
    "folder",
    "gif",
    "help",
    "meeting",
    "member",
    "message",
    "org",
    "participant",
    "person",
    "presence",
    "reaction",
    "recording",
    "run",
    "setting",
    "share",
    "tab",
    "team",
    "transcript",
];

/// Whether these arguments (without the program's own name) are a command. Everything else starts
/// the app, as before.
pub fn is_command(arguments: &[String]) -> bool {
    let mut left = arguments.iter();
    while let Some(argument) = left.next() {
        match argument.as_str() {
            "--help" | "-h" | "--version" | "-V" => return true,
            flag if WITH_VALUE.contains(&flag) => {
                left.next();
            }
            flag if flag.starts_with("--account=")
                || flag.starts_with("--output=")
                || flag.starts_with("-o") => {}
            word => return NOUNS.contains(&word),
        }
    }
    false
}
