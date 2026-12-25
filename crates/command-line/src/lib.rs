//! The `teams` command: `teams <noun> <verb>` in the app's own executable (#1236, ADR 0095). It
//! asks the running app over its local server and never opens the app's data for writing.

mod arguments;
mod client;
mod failure;
mod output;
mod save;
mod time;
mod write;

use std::ffi::OsString;

use clap::Parser as _;
use clap::error::ErrorKind;

use arguments::{Arguments, Noun};
use failure::Failure;
use output::{Format, Printer};

const NOUNS: &[&str] = &[
    "app",
    "conversation",
    "file",
    "help",
    "member",
    "message",
    "reaction",
    "team",
];
const WITH_VALUE: &[&str] = &["--account", "--output", "-o"];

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

/// Runs the command and gives its exit code.
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> i32 {
    let arguments = match Arguments::try_parse_from(arguments) {
        Ok(arguments) => arguments,
        Err(error) => {
            let _ = error.print();
            return match error.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => 0,
                _ => failure::WRONG_ARGUMENTS,
            };
        }
    };
    let format = arguments.output;
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return report(&Failure::internal(error), format),
    };
    match runtime.block_on(execute(arguments)) {
        Ok(()) => 0,
        // `teams ... | head` closes the pipe early, which is no failure.
        Err(failure) if failure.code == failure::PIPE_CLOSED => 0,
        Err(failure) => report(&failure, format),
    }
}

fn report(failure: &Failure, format: Format) -> i32 {
    match format {
        Format::Text => eprintln!("teams: {}", failure.message),
        Format::Json | Format::Jsonl => eprintln!("{}", failure.to_json()),
    }
    failure.exit_code()
}

async fn execute(arguments: Arguments) -> Result<(), Failure> {
    if let Some(account) = &arguments.account {
        store::account::select(account).map_err(Failure::argument)?;
    }
    let mut printer = Printer::new(arguments.output);
    match arguments.noun {
        Noun::App { verb } => arguments::app(verb, &mut printer).await,
        Noun::Conversation { verb } => arguments::conversation(verb, &mut printer).await,
        Noun::Team { verb } => arguments::team(verb, &mut printer).await,
        Noun::Member { verb } => arguments::member(verb, &mut printer).await,
        Noun::Message { verb } => arguments::message(verb, &mut printer).await,
        Noun::File { verb } => arguments::file(verb, &mut printer).await,
        Noun::Reaction { verb } => arguments::reaction(verb, &mut printer).await,
    }
}

#[cfg(test)]
mod tests {
    use super::is_command;

    fn asks(line: &str) -> bool {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        is_command(&words)
    }

    #[test]
    fn a_noun_or_a_question_about_the_command_is_one() {
        for line in [
            "conversation list",
            "--account work message list",
            "--account=work -o json app status",
            "-ojson app status",
            "--help",
            "--version",
            "help message",
        ] {
            assert!(asks(line), "{line}");
        }
    }

    #[test]
    fn what_started_the_app_before_still_does() {
        for line in [
            "",
            "--demo",
            "--account work",
            "--account conversation",
            "--account work --demo",
            "--open-conversation 19:x@thread.v2",
            "https://teams.microsoft.com/l/meetup-join/x",
        ] {
            assert!(!asks(line), "{line}");
        }
    }
}
