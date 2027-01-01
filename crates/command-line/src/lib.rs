//! The `teams` command: `teams <noun> <verb>` in the app's own executable (#1236, ADR 0096). It
//! asks the running app over its local server and never opens the app's data for writing.

mod arguments;
mod client;
mod event;
mod failure;
mod meeting;
mod offline;
mod output;
mod run;
mod save;
mod time;
mod words;
mod write;

pub use words::is_command;

use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser as _;
use clap::error::ErrorKind;

use arguments::{Arguments, Noun};
use failure::Failure;
use output::{Format, Printer};

/// Runs the command and gives its exit code.
/// `database`: the cache of the account to ask, which only the app can name. It is asked for once
/// the account is selected.
pub fn run(
    arguments: impl IntoIterator<Item = OsString>,
    database: impl FnOnce() -> Option<PathBuf>,
) -> i32 {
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
    match runtime.block_on(execute(arguments, database)) {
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

async fn execute(
    arguments: Arguments,
    database: impl FnOnce() -> Option<PathBuf>,
) -> Result<(), Failure> {
    if let Some(account) = &arguments.account {
        store::account::select(account).map_err(Failure::argument)?;
    }
    client::ask_account_with(database());
    let mut printer = Printer::new(arguments.output);
    match arguments.noun {
        Noun::App { verb } => arguments::app(verb, &mut printer).await,
        Noun::Conversation { verb } => arguments::conversation(verb, &mut printer).await,
        Noun::Folder { verb } => arguments::folder(verb, &mut printer).await,
        Noun::Draft { verb } => arguments::draft(verb, &mut printer).await,
        Noun::Team { verb } => arguments::team(verb, &mut printer).await,
        Noun::Org { verb } => arguments::org(verb, &mut printer).await,
        Noun::Setting { verb } => arguments::setting(verb, &mut printer).await,
        Noun::Agent { verb } => run::agent(verb, &mut printer).await,
        Noun::Run { verb } => run::run(verb, &mut printer).await,
        Noun::Tab { verb } => arguments::tab(verb, &mut printer).await,
        Noun::Gif { verb } => arguments::gif(verb, &mut printer).await,
        Noun::Member { verb } => arguments::member(verb, &mut printer).await,
        Noun::Activity { verb } => arguments::activity(verb, &mut printer).await,
        Noun::Person { verb } => arguments::person(verb, &mut printer).await,
        Noun::Absence { verb } => arguments::absence(verb, &mut printer).await,
        Noun::Presence { verb } => arguments::presence(verb, &mut printer).await,
        Noun::Message { verb } => arguments::message(verb, &mut printer).await,
        Noun::File { verb } => arguments::file(verb, &mut printer).await,
        Noun::Reaction { verb } => arguments::reaction(verb, &mut printer).await,
        Noun::Calendar { verb } => meeting::calendar(verb, &mut printer).await,
        Noun::Meeting { verb } => meeting::meeting(verb, &mut printer).await,
        Noun::Availability { verb } => meeting::availability(verb, &mut printer).await,
        Noun::Call { verb } => meeting::call(verb, &mut printer).await,
        Noun::Share { verb } => meeting::share(verb, &mut printer).await,
        Noun::Participant { verb } => meeting::participant(verb, &mut printer).await,
        Noun::Device { verb } => meeting::device(verb, &mut printer).await,
        Noun::Recording { verb } => meeting::recording(verb, &mut printer).await,
        Noun::Attendance { verb } => meeting::attendance(verb, &mut printer).await,
        Noun::Transcript { verb } => meeting::transcript(verb, &mut printer).await,
        Noun::Event { verb } => event::event(verb, arguments.output, &mut printer).await,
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
