use clap::{CommandFactory, Parser, Subcommand};

/// Local-first command center that runs, watches and reviews coding agents.
#[derive(Parser)]
#[command(name = "igris", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the version
    Version,
}

fn main() {
    match Cli::parse().command {
        Some(Command::Version) => println!("igris {}", env!("CARGO_PKG_VERSION")),
        // shortcut: no TUI yet, so bare `igris` prints help; the TUI replaces this later.
        None => Cli::command().print_help().expect("write help to stdout"),
    }
}
