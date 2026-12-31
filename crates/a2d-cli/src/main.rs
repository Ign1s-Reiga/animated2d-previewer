//! The `animated2d` developer CLI.

#![forbid(unsafe_code)]

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use a2d_cli::{args, commands, Command};

fn main() -> ExitCode {
    let argv = || std::env::args_os().skip(1);
    // A double click on the program, or something dropped on it.
    let from_explorer = argv().all(|arg| Path::new(&arg).exists());
    let code = run(argv().map(|arg| arg.to_string_lossy().into_owned()).collect());
    // Its console closes with the program, before anyone can read why it failed.
    // A script that keeps the output, or starts it without a window, would wait forever.
    // shortcut: one that only hides the window still does; ask for STARTUPINFO if that is ever seen.
    let read_by_someone = || {
        a2d_desktop::has_own_console_window()
            && std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal()
    };
    if code != 0 && from_explorer && read_by_someone() {
        eprintln!("\nPress Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    ExitCode::from(code)
}

/// Runs the command line and returns the exit code.
fn run(argv: Vec<String>) -> u8 {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let command = match args::parse(argv) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    let result = match command {
        Command::Help => {
            let _ = out.write_all(args::HELP.as_bytes());
            return 0;
        }
        Command::Version => {
            let _ = writeln!(out, "animated2d {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        Command::Inspect { input, game } => commands::inspect(&mut out, &input, game.as_deref()),
        Command::Import { input, output, game } => commands::import(&mut out, &input, &output, game.as_deref()),
        Command::Validate { package } => match commands::validate(&mut out, &package) {
            // A package that loads but has warnings is a distinct outcome from
            // one that fails to load, so it gets its own exit code.
            Ok(true) => return 0,
            Ok(false) => return 1,
            Err(e) => Err(e),
        },
        Command::Preview { package, out: frames, exit_after, hidden, game } => {
            match commands::parse_game(game.as_deref()) {
                Ok(game) => {
                    let exit_after = exit_after.map(std::time::Duration::from_secs_f32);
                    let flags = commands::ViewerFlags { exit_after, hidden, game };
                    match package {
                        Some(package) => commands::preview(&mut out, &package, frames.as_deref(), flags),
                        None => commands::open_viewer(&mut out, None, flags),
                    }
                }
                Err(e) => Err(e),
            }
        }
    };

    match result {
        Ok(()) => 0,
        Err(e) => {
            let _ = out.flush();
            eprintln!("error: {e}");
            3
        }
    }
}
