//! Argument parsing.
//!
//! Hand-rolled rather than pulled from a crate: four subcommands and three
//! flags is not enough surface to justify the dependency, and it keeps the CLI
//! buildable offline.

use std::fmt;
use std::path::{Path, PathBuf};

/// A parsed command line.
///
/// Only `PartialEq`: `--exit-after` is a float, so there is no total equality
/// to derive.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Inspect {
        input: PathBuf,
        game: Option<String>,
    },
    Import {
        input: PathBuf,
        output: PathBuf,
        game: Option<String>,
    },
    Validate {
        package: PathBuf,
    },
    Preview {
        package: Option<PathBuf>,
        out: Option<PathBuf>,
        exit_after: Option<f32>,
        hidden: bool,
        game: Option<String>,
    },
    Help,
    Version,
}

/// Why a command line could not be understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgError {
    pub message: String,
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

fn err(message: impl Into<String>) -> ArgError {
    ArgError { message: message.into() }
}

/// Parses arguments, excluding the program name.
pub fn parse<I, S>(args: I) -> Result<Command, ArgError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    // A double click on the program.
    let Some(first) = args.first() else { return preview(&args) };

    match first.as_str() {
        "help" | "--help" | "-h" => return Ok(Command::Help),
        "version" | "--version" | "-V" => return Ok(Command::Version),
        _ => {}
    }

    let rest = &args[1..];
    match first.as_str() {
        "inspect" => {
            let split = split_flags(rest)?;
            if split.output.is_some() {
                return Err(err("`inspect` does not take -o/--output"));
            }
            reject_exit_after(&split)?;
            reject_hidden(&split)?;
            Ok(Command::Inspect { input: one_path(split.positional, "inspect <input>")?, game: split.game })
        }
        "import" => {
            let split = split_flags(rest)?;
            reject_exit_after(&split)?;
            reject_hidden(&split)?;
            let output = split.output.clone().ok_or_else(|| err("`import` needs -o/--output <output.a2dpack>"))?;
            let input = one_path(split.positional, "import <input> -o <output.a2dpack>")?;
            Ok(Command::Import { input, output, game: split.game })
        }
        "validate" => {
            let split = split_flags(rest)?;
            reject_exit_after(&split)?;
            reject_hidden(&split)?;
            reject_extra(split.game, split.output)?;
            Ok(Command::Validate { package: one_path(split.positional, "validate <package>")? })
        }
        "preview" => preview(rest),
        other if other.starts_with('-') => Err(err(format!("unknown option `{other}`; try `animated2d help`"))),
        // A file or folder dropped on the program.
        path if Path::new(path).exists() => preview(&args),
        other => Err(err(format!("unknown command `{other}`, and no such file or folder; try `animated2d help`"))),
    }
}

fn preview(args: &[String]) -> Result<Command, ArgError> {
    let split = split_flags(args)?;
    // Without a path the viewer reopens its last character. Rendering
    // frames and choosing an importer are about one given input.
    let reopen = split.positional.is_empty() && split.output.is_none() && split.game.is_none();
    // `-o` names a directory to write the rendered frames into.
    Ok(Command::Preview {
        package: if reopen { None } else { Some(one_path(split.positional, "preview <input>")?) },
        out: split.output,
        exit_after: split.exit_after,
        hidden: split.hidden,
        game: split.game,
    })
}

/// Flags and positional arguments, separated.
#[derive(Debug, Default)]
struct Split {
    positional: Vec<String>,
    game: Option<String>,
    output: Option<PathBuf>,
    exit_after: Option<f32>,
    hidden: bool,
}

fn split_flags(args: &[String]) -> Result<Split, ArgError> {
    let mut positional = Vec::new();
    let mut game = None;
    let mut output = None;
    let mut exit_after = None;
    let mut hidden = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "-o" | "--output" => {
                let value = args.get(i + 1).ok_or_else(|| err("-o/--output needs a path"))?;
                output = Some(PathBuf::from(value));
                i += 2;
            }
            "--game" => {
                let value = args.get(i + 1).ok_or_else(|| err("--game needs a name"))?;
                game = Some(value.clone());
                i += 2;
            }
            _ if arg.starts_with("--game=") => {
                game = Some(arg["--game=".len()..].to_string());
                i += 1;
            }
            _ if arg.starts_with("--output=") => {
                output = Some(PathBuf::from(&arg["--output=".len()..]));
                i += 1;
            }
            "--hidden" => {
                hidden = true;
                i += 1;
            }
            "--exit-after" => {
                let value = args.get(i + 1).ok_or_else(|| err("--exit-after needs a number of seconds"))?;
                exit_after = Some(parse_seconds(value)?);
                i += 2;
            }
            _ if arg.starts_with("--exit-after=") => {
                exit_after = Some(parse_seconds(&arg["--exit-after=".len()..])?);
                i += 1;
            }
            // A lone `-` is a path, not a flag.
            _ if arg.starts_with('-') && arg.len() > 1 => {
                return Err(err(format!("unknown option `{arg}`")));
            }
            _ => {
                positional.push(arg.clone());
                i += 1;
            }
        }
    }
    Ok(Split { positional, game, output, exit_after, hidden })
}

/// Parses a positive, finite number of seconds.
fn parse_seconds(value: &str) -> Result<f32, ArgError> {
    match value.parse::<f32>() {
        Ok(seconds) if seconds.is_finite() && seconds > 0.0 => Ok(seconds),
        _ => Err(err(format!("--exit-after needs a positive number of seconds, got {value:?}"))),
    }
}

fn one_path(positional: Vec<String>, usage: &str) -> Result<PathBuf, ArgError> {
    match positional.len() {
        1 => Ok(PathBuf::from(&positional[0])),
        0 => Err(err(format!("missing path; usage: animated2d {usage}"))),
        n => Err(err(format!("expected one path, got {n}; usage: animated2d {usage}"))),
    }
}

fn reject_hidden(split: &Split) -> Result<(), ArgError> {
    if split.hidden {
        return Err(err("only `preview` takes --hidden"));
    }
    Ok(())
}

fn reject_exit_after(split: &Split) -> Result<(), ArgError> {
    if split.exit_after.is_some() {
        return Err(err("only `preview` takes --exit-after"));
    }
    Ok(())
}

fn reject_extra(game: Option<String>, output: Option<PathBuf>) -> Result<(), ArgError> {
    if game.is_some() {
        return Err(err("this command does not take --game"));
    }
    if output.is_some() {
        return Err(err("this command does not take -o/--output"));
    }
    Ok(())
}

/// The `help` text.
pub const HELP: &str = "\
animated2d — Animated2D desktop viewer developer CLI

USAGE:
    animated2d <command> [options]

COMMANDS:
    inspect  <input>                        identify assets and report what would load
    import   <input> -o <out.a2dpack>       reconstruct a normalized package
    validate <package.a2dpack>              check a package for missing or unsupported data
    preview  <input> [-o <dir>]             open the viewer, or render frames to <dir>;
                                            takes a package or whatever import does
    preview                                 reopen the character the viewer last showed
                                            (`preview` may be left out of both; on
                                            Windows a double click on the program, or
                                            one file or folder dropped on it, works)
    help                                    show this text
    version                                 show the version

OPTIONS:
    --game <name>    importer to use: generic, spine_bytes, unity_cubism,
                     unity_spine, cubism_files
                     (default: guessed from the assets present)
    -o, --output     destination package directory for `import`, or a directory
                     to write rendered PNG frames into for `preview`
    --exit-after <s> `preview` only: quit the viewer after this many seconds.
                     Takes the same shutdown path as quitting by hand, so it is
                     usable for scripted screenshots and smoke tests.
    --hidden         `preview` only: create the window invisible and unfocused.
                     For scripted runs and tests; everything else is the real
                     path, so frames are still drawn and settings still saved.

NOTES:
    <input> may be a single asset or a directory. Detection reads file contents,
    not extensions, so `.skel.bytes` and `.atlas.txt` are handled directly.
";

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> Command {
        parse(args.iter().copied()).expect("should parse")
    }

    #[test]
    fn no_arguments_and_a_path_alone_open_the_viewer() {
        let here = env!("CARGO_MANIFEST_DIR");
        assert_eq!(parse_ok(&[]), parse_ok(&["preview"]));
        assert_eq!(parse_ok(&[here, "--hidden"]), parse_ok(&["preview", here, "--hidden"]));
    }

    #[test]
    fn help_and_version_have_the_usual_spellings() {
        for spelling in ["help", "--help", "-h"] {
            assert_eq!(parse_ok(&[spelling]), Command::Help);
        }
        for spelling in ["version", "--version", "-V"] {
            assert_eq!(parse_ok(&[spelling]), Command::Version);
        }
    }

    #[test]
    fn inspect_takes_one_path() {
        assert_eq!(
            parse_ok(&["inspect", "hero.skel"]),
            Command::Inspect { input: PathBuf::from("hero.skel"), game: None }
        );
    }

    #[test]
    fn inspect_accepts_an_explicit_game() {
        assert_eq!(
            parse_ok(&["inspect", "assets/", "--game", "spine_bytes"]),
            Command::Inspect { input: PathBuf::from("assets/"), game: Some("spine_bytes".into()) }
        );
        assert_eq!(
            parse_ok(&["inspect", "assets/", "--game=unity_spine"]),
            Command::Inspect { input: PathBuf::from("assets/"), game: Some("unity_spine".into()) }
        );
    }

    #[test]
    fn import_needs_an_output() {
        assert_eq!(
            parse_ok(&["import", "hero.skel", "-o", "hero.a2dpack"]),
            Command::Import { input: PathBuf::from("hero.skel"), output: PathBuf::from("hero.a2dpack"), game: None }
        );
        let err = parse(["import", "hero.skel"]).unwrap_err();
        assert!(err.to_string().contains("-o/--output"), "{err}");
    }

    #[test]
    fn the_long_output_spelling_works_too() {
        assert_eq!(
            parse_ok(&["import", "a", "--output=b"]),
            Command::Import { input: PathBuf::from("a"), output: PathBuf::from("b"), game: None }
        );
    }

    #[test]
    fn flags_may_precede_the_path() {
        assert_eq!(
            parse_ok(&["import", "-o", "out", "in"]),
            Command::Import { input: PathBuf::from("in"), output: PathBuf::from("out"), game: None }
        );
    }

    #[test]
    fn validate_and_preview_take_one_path_and_no_flags() {
        assert_eq!(parse_ok(&["validate", "p.a2dpack"]), Command::Validate { package: "p.a2dpack".into() });
        assert_eq!(
            parse_ok(&["preview", "p.a2dpack"]),
            Command::Preview {
                package: Some("p.a2dpack".into()),
                out: None,
                exit_after: None,
                hidden: false,
                game: None
            }
        );
        assert!(parse(["validate", "p", "--game", "unity_spine"]).is_err());
        // `preview` takes --game for a bundle, where detection can be overridden.
        assert!(matches!(
            parse_ok(&["preview", "p", "--game", "unity_cubism"]),
            Command::Preview { game: Some(ref g), .. } if g == "unity_cubism"
        ));
    }

    #[test]
    fn preview_takes_an_output_directory_for_frames() {
        assert_eq!(
            parse_ok(&["preview", "p.a2dpack", "-o", "frames"]),
            Command::Preview {
                package: Some("p.a2dpack".into()),
                out: Some("frames".into()),
                exit_after: None,
                hidden: false,
                game: None
            }
        );
    }

    #[test]
    fn preview_without_a_path_reopens_but_not_with_flags_about_an_input() {
        assert_eq!(
            parse_ok(&["preview", "--hidden"]),
            Command::Preview { package: None, out: None, exit_after: None, hidden: true, game: None }
        );
        for flags in [["-o", "frames"], ["--game", "unity_spine"]] {
            let e = parse(["preview"].into_iter().chain(flags)).unwrap_err();
            assert!(e.to_string().contains("missing path"), "{e}");
        }
    }

    #[test]
    fn preview_takes_a_scripted_exit_deadline() {
        let expected =
            Command::Preview { package: Some("p".into()), out: None, exit_after: Some(2.5), hidden: false, game: None };
        assert_eq!(parse_ok(&["preview", "p", "--exit-after", "2.5"]), expected);
        assert_eq!(parse_ok(&["preview", "p", "--exit-after=2.5"]), expected);
    }

    #[test]
    fn preview_takes_a_hidden_flag() {
        let expected =
            Command::Preview { package: Some("p".into()), out: None, exit_after: Some(1.0), hidden: true, game: None };
        assert_eq!(parse_ok(&["preview", "p", "--exit-after", "1", "--hidden"]), expected);
        assert_eq!(parse_ok(&["preview", "--hidden", "p", "--exit-after=1"]), expected);
    }

    #[test]
    fn only_preview_takes_hidden() {
        for command in ["inspect", "import", "validate"] {
            let e = parse([command, "p", "--hidden"]).unwrap_err();
            assert!(e.to_string().contains("only `preview`"), "for {command}: {e}");
        }
    }

    #[test]
    fn a_nonsense_exit_deadline_is_refused() {
        for value in ["0", "-1", "abc", "", "inf", "NaN"] {
            let e = parse(["preview", "p", "--exit-after", value]).unwrap_err();
            assert!(e.to_string().contains("positive number of seconds"), "for {value:?}: {e}");
        }
        assert!(parse(["preview", "p", "--exit-after"]).is_err());
    }

    #[test]
    fn only_preview_takes_an_exit_deadline() {
        for command in ["inspect", "validate"] {
            let e = parse([command, "p", "--exit-after", "1"]).unwrap_err();
            assert!(e.to_string().contains("only `preview`"), "for {command}: {e}");
        }
    }

    #[test]
    fn inspect_rejects_an_output_flag() {
        let err = parse(["inspect", "a", "-o", "b"]).unwrap_err();
        assert!(err.to_string().contains("does not take"), "{err}");
    }

    #[test]
    fn a_missing_path_is_reported_with_usage() {
        let err = parse(["inspect"]).unwrap_err();
        assert!(err.to_string().contains("missing path"), "{err}");
        assert!(err.to_string().contains("animated2d inspect"), "{err}");
    }

    #[test]
    fn too_many_paths_are_reported() {
        let err = parse(["inspect", "a", "b"]).unwrap_err();
        assert!(err.to_string().contains("expected one path"), "{err}");
    }

    #[test]
    fn a_flag_without_its_value_is_reported() {
        assert!(parse(["import", "a", "-o"]).is_err());
        assert!(parse(["inspect", "a", "--game"]).is_err());
    }

    #[test]
    fn unknown_commands_and_options_are_reported() {
        assert!(parse(["frobnicate", "a"]).unwrap_err().to_string().contains("unknown command"));
        assert!(parse(["inspect", "--wat", "a"]).unwrap_err().to_string().contains("unknown option"));
    }

    #[test]
    fn help_text_documents_every_command() {
        for command in ["inspect", "import", "validate", "preview"] {
            assert!(HELP.contains(command), "help should mention {command}");
        }
        for game in ["generic", "spine_bytes", "unity_cubism", "unity_spine", "cubism_files"] {
            assert!(HELP.contains(game), "help should mention {game}");
        }
    }
}
