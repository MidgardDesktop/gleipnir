//! The command line, read before anything else in `main`.
//!
//! Starting this program locks the screen, so every command line has to be
//! understood first: a person who only asks for the version must not end up
//! typing their password to get back in.

use std::ffi::OsString;
use std::io::Write;

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// No arguments: lock the session.
    Lock,
    Help,
    Version,
    /// An argument this program does not take. It does not lock.
    Unknown(OsString),
}

const USAGE: &str = "\
Usage: gleipnir [--version | --help]

The Midgard lock screen, also installed as midgard-lockscreen.
With no arguments it locks the session.

Options:
  --help     Print this text and exit
  --version  Print the version and exit
";

/// Reads the arguments that follow the program's own name.
///
/// `OsString` rather than `String` because `std::env::args` panics on an
/// argument that is not valid UTF-8.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Command {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Command::Lock;
    };
    let command = match first.to_str() {
        Some("--help") => Command::Help,
        Some("--version") => Command::Version,
        _ => return Command::Unknown(first),
    };
    match args.next() {
        Some(extra) => Command::Unknown(extra),
        None => command,
    }
}

/// Prints the answer to any command but [`Command::Lock`] and returns the
/// exit code.
///
/// `writeln!` with its result ignored, because `println!` and `eprintln!`
/// panic when the other end of the pipe is closed.
pub fn answer(command: &Command, out: &mut impl Write, err: &mut impl Write) -> i32 {
    match command {
        // Nothing to say: `main` goes on to lock.
        Command::Lock => 0,
        Command::Help => {
            let _ = write!(out, "{USAGE}");
            0
        }
        Command::Version => {
            let _ = writeln!(out, "gleipnir {}", env!("CARGO_PKG_VERSION"));
            0
        }
        // Not locking is deliberate, so say it: a caller that passes another
        // locker's option (`-f`) would otherwise leave the screen open
        // without a word. `{:?}` escapes control characters in the argument.
        Command::Unknown(argument) => {
            let _ = writeln!(
                err,
                "gleipnir: unknown argument {argument:?}; the screen was NOT locked. \
                 Run it with no arguments to lock, or with --help for the options."
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Command {
        parse(args.iter().map(OsString::from))
    }

    /// The exit code, stdout and stderr for one command.
    fn answered(command: Command) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = answer(&command, &mut out, &mut err);
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    #[test]
    fn no_arguments_lock() {
        assert_eq!(parsed(&[]), Command::Lock);
    }

    #[test]
    fn version_is_recognised() {
        assert_eq!(parsed(&["--version"]), Command::Version);
    }

    #[test]
    fn help_is_recognised() {
        assert_eq!(parsed(&["--help"]), Command::Help);
    }

    #[test]
    fn an_unknown_option_does_not_lock() {
        for arg in ["-f", "-h", "-V", "--daemonize", "now", ""] {
            assert_eq!(parsed(&[arg]), Command::Unknown(arg.into()), "{arg:?}");
        }
    }

    #[test]
    fn anything_after_a_known_option_is_unknown() {
        assert_eq!(parsed(&["--version", "-f"]), Command::Unknown("-f".into()));
        assert_eq!(
            parsed(&["--help", "--version"]),
            Command::Unknown("--version".into())
        );
    }

    #[test]
    fn an_argument_that_is_not_utf8_does_not_lock() {
        use std::os::unix::ffi::OsStringExt;
        let arg = OsString::from_vec(vec![b'-', 0xff]);
        assert_eq!(parse([arg.clone()]), Command::Unknown(arg));
    }

    #[test]
    fn version_prints_the_name_and_version_and_succeeds() {
        let (code, out, err) = answered(Command::Version);
        assert_eq!(code, 0);
        assert_eq!(out, format!("gleipnir {}\n", env!("CARGO_PKG_VERSION")));
        assert_eq!(err, "");
    }

    #[test]
    fn help_prints_the_usage_and_succeeds() {
        let (code, out, err) = answered(Command::Help);
        assert_eq!(code, 0);
        assert!(out.starts_with("Usage: gleipnir"), "{out}");
        assert!(out.contains("--version") && out.contains("--help"), "{out}");
        assert!(out.contains("midgard-lockscreen"), "{out}");
        assert_eq!(err, "");
    }

    #[test]
    fn an_unknown_argument_fails_and_says_the_screen_is_not_locked() {
        let (code, out, err) = answered(Command::Unknown("-f".into()));
        assert_eq!(code, 2);
        assert_eq!(out, "");
        assert!(err.contains("\"-f\""), "{err}");
        assert!(err.contains("NOT locked"), "{err}");
        assert!(err.contains("--help"), "{err}");
    }

    /// `println!` would panic here; the answer must still exit cleanly.
    #[test]
    fn a_closed_output_does_not_panic() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        assert_eq!(answer(&Command::Help, &mut Closed, &mut Closed), 0);
        let unknown = Command::Unknown("-f".into());
        assert_eq!(answer(&unknown, &mut Closed, &mut Closed), 2);
    }
}
