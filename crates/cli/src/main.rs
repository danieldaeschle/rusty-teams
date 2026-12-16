mod cache_commands;
mod chat_commands;
mod target;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, Subcommand};
use graph::Graph;
use session::{DEFAULT_ENDPOINT, Session};

type BoxedResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    name = "teams-probe",
    about = "End-to-end check of the Teams session, Graph and cache layers, and a terminal chat client on the same engine"
)]
struct Arguments {
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    endpoint: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Me,
    Chats {
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Refresh chats, teams and channels into the cache, then read them back from it.
    Sync {
        #[arg(long)]
        database: Option<PathBuf>,
        #[arg(long, default_value_t = 200)]
        chat_limit: usize,
    },
    /// Open a chat or channel by title substring and print counts and timings only.
    Open {
        title: String,
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// Print the recent messages of a chat or channel, matched by title substring or id.
    Read {
        chat: String,
        /// At most 50, the newest page the app keeps open.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..=50))]
        limit: u16,
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// Send a message to a chat, or a new post to a channel. Refuses a title that matches more than one.
    Send {
        chat: String,
        /// Markdown; the remaining words are joined with spaces.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// React to a message with an emoji.
    React {
        chat: String,
        message_id: String,
        emoji: String,
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// Delete one of your own messages, as Teams does (it can be undone in Teams).
    Delete {
        chat: String,
        message_id: String,
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// Print new messages as they arrive, for one chat or channel or for all. Runs until Ctrl-C.
    Watch {
        chat: Option<String>,
        #[arg(long)]
        database: Option<PathBuf>,
    },
}

async fn run(arguments: Arguments) -> BoxedResult<()> {
    let started = Instant::now();
    let graph = Graph::new(Session::connect(&arguments.endpoint).await?);
    match arguments.command {
        Command::Me => {
            let me = graph.me().await?;
            println!("{} ({})", me.display_name.as_deref().unwrap_or("?"), me.id);
        }
        Command::Chats { limit } => {
            let me = graph.me().await?;
            let chats = teams_core::native::NativeChats::new(graph.session())
                .first_page(limit)
                .await?
                .items;
            for chat in chats {
                let last = chat
                    .last_message_time()
                    .map(|time| time.format("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_else(|| "-".to_owned());
                println!("{last}  {}", chat.title(&me.id));
            }
        }
        Command::Sync {
            database,
            chat_limit,
        } => cache_commands::sync(graph, database, chat_limit).await?,
        Command::Open { title, database } => cache_commands::open(graph, database, &title).await?,
        Command::Read {
            chat,
            limit,
            database,
        } => chat_commands::read(graph, database, &chat, usize::from(limit)).await?,
        Command::Send {
            chat,
            text,
            database,
        } => chat_commands::send(graph, database, &chat, &text.join(" ")).await?,
        Command::React {
            chat,
            message_id,
            emoji,
            database,
        } => chat_commands::react(graph, database, &chat, &message_id, &emoji).await?,
        Command::Delete {
            chat,
            message_id,
            database,
        } => chat_commands::delete(graph, database, &chat, &message_id).await?,
        Command::Watch { chat, database } => {
            chat_commands::watch(graph, database, chat.as_deref()).await?
        }
    }
    eprintln!("done in {} ms", started.elapsed().as_millis());
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Arguments::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
