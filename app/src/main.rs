//! `orch`: the terminal console over several agent streams.
//!
//! The bootstrap binary prints its usage; `orch serve` (the supervisor) and `orch tui` (the client)
//! are the first tasks of the plan. The console is never the owner of the agents: closing it leaves
//! them running in the supervisor.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

/// One line about the program, printed by `--version` and the help.
const VERSION: &str = concat!("orch ", env!("CARGO_PKG_VERSION"));

const USAGE: &str = "\
usage: orch <command>

commands:
  serve                 run the supervisor that owns the agent streams (task A3)
  tui                   open the terminal console against a running supervisor (task B1)
  help                  print this text
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => print!("{USAGE}"),
        Some("--version" | "-V") => println!("{VERSION}"),
        Some(command @ ("serve" | "tui")) => {
            eprintln!("orch: `{command}` is not built yet; the plan files the tasks that build it");
            std::process::exit(1);
        }
        Some(other) => {
            eprintln!("orch: unknown command `{other}`\n\n{USAGE}");
            std::process::exit(2);
        }
        None => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}
