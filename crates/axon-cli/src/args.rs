//! Minimal pure-`std` CLI argument parsing for the `axon` binary (issue #7).
//!
//! Intentionally free of third-party dependencies so it stays portable and
//! deterministic before TUI/CLI crates are approved and pinned.

use std::ffi::{OsStr, OsString};
use std::fmt;

/// Parsed CLI command requested by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Open a document in the terminal viewport.
    Open {
        path: String,
        readonly: bool,
    },
    OpenWithOfflineAgent {
        path: String,
        readonly: bool,
        config: String,
    },
    OpenWithRecovery {
        path: String,
        directory: String,
    },
    /// Print usage text and exit with status 0.
    Help,
    /// Print version text and exit with status 0.
    Version,
}

/// Errors produced when parsing CLI arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// No document path was provided.
    MissingPath,
    MissingAgentConfig,
    MissingRecoveryDirectory,
    RecoveryConflict,
    /// More than one positional path argument was provided.
    UnexpectedArg(String),
    /// An unrecognized option flag was provided.
    UnknownFlag(String),
    /// An argument could not be decoded as valid UTF-8.
    InvalidUtf8Arg,
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPath => f.write_str("missing document path (run `axon --help` for usage)"),
            Self::MissingAgentConfig => f.write_str("missing explicit offline agent config path"),
            Self::MissingRecoveryDirectory => f.write_str("missing explicit recovery directory"),
            Self::RecoveryConflict => {
                f.write_str("recovery mode cannot be combined with readonly or offline agent mode")
            }
            Self::UnexpectedArg(arg) => write!(f, "unexpected positional argument: {arg}"),
            Self::UnknownFlag(flag) => write!(f, "unknown option: {flag}"),
            Self::InvalidUtf8Arg => f.write_str("argument is not valid UTF-8"),
        }
    }
}

impl std::error::Error for CliError {}

/// Usage text printed for `--help` / `-h`.
pub const USAGE: &str = "\
Usage: axon [OPTIONS] <PATH>

Shortcuts:
  Ctrl+S              Save document
  Ctrl+Q              Quit (prompts Save / Keep editing / Discard when dirty)
  Ctrl+Z / Ctrl+Y     Undo / Redo
  q                   Quit (read-only mode only)

Arguments:
  <PATH>              UTF-8 document path to open

Options:
  -r, --readonly      Open document in read-only mode
  --offline-agent-config <PATH>  Opt-in Linux offline agent; F8 prompt, F9 approve
  --recovery-dir <DIR>           Opt-in Linux single-document crash recovery
  -h, --help          Print help information
  -V, --version       Print version information
  --                  Treat remaining arguments as positional paths
";

/// Parse process arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut readonly = false;
    let mut path: Option<String> = None;
    let mut config: Option<String> = None;
    let mut recovery: Option<String> = None;
    let mut after_double_dash = false;

    let mut args = args.into_iter();
    while let Some(raw) = args.next() {
        let os: OsString = raw.into();
        let text = os_to_utf8(&os)?;

        if !after_double_dash {
            match text {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "-h" | "--help" => return Ok(CliAction::Help),
                "-V" | "--version" => return Ok(CliAction::Version),
                "-r" | "--readonly" => {
                    readonly = true;
                    continue;
                }
                "--recovery-dir" => {
                    if recovery.is_some() {
                        return Err(CliError::UnexpectedArg(text.into()));
                    }
                    let value: OsString = args
                        .next()
                        .ok_or(CliError::MissingRecoveryDirectory)?
                        .into();
                    let value = os_to_utf8(&value)?;
                    if value.is_empty() || value.starts_with('-') {
                        return Err(CliError::MissingRecoveryDirectory);
                    }
                    recovery = Some(value.to_owned());
                    continue;
                }
                "--offline-agent-config" => {
                    if config.is_some() {
                        return Err(CliError::UnexpectedArg(text.into()));
                    }
                    let value: OsString = args.next().ok_or(CliError::MissingAgentConfig)?.into();
                    let value = os_to_utf8(&value)?;
                    if value.is_empty() || value.starts_with('-') {
                        return Err(CliError::MissingAgentConfig);
                    }
                    config = Some(value.to_owned());
                    continue;
                }
                flag if flag.starts_with('-') && flag != "-" => {
                    return Err(CliError::UnknownFlag(flag.to_string()));
                }
                _ => {}
            }
        }

        if path.is_some() {
            return Err(CliError::UnexpectedArg(text.to_string()));
        }
        path = Some(text.to_string());
    }

    if let Some(directory) = recovery {
        if readonly || config.is_some() {
            return Err(CliError::RecoveryConflict);
        }
        return Ok(CliAction::OpenWithRecovery {
            path: path.ok_or(CliError::MissingPath)?,
            directory,
        });
    }
    match (path, config) {
        (Some(path), Some(config)) => Ok(CliAction::OpenWithOfflineAgent {
            path,
            readonly,
            config,
        }),
        (Some(path), None) => Ok(CliAction::Open { path, readonly }),
        (None, _) => Err(CliError::MissingPath),
    }
}

fn os_to_utf8(os: &OsStr) -> Result<&str, CliError> {
    os.to_str().ok_or(CliError::InvalidUtf8Arg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_requires_explicit_directory_and_excludes_other_modes() {
        assert_eq!(
            parse_args(["--recovery-dir", "state", "file.txt"]),
            Ok(CliAction::OpenWithRecovery {
                path: "file.txt".into(),
                directory: "state".into()
            })
        );
        assert_eq!(
            parse_args(["--recovery-dir"]),
            Err(CliError::MissingRecoveryDirectory)
        );
        assert_eq!(
            parse_args(["--recovery-dir", "state", "-r", "file.txt"]),
            Err(CliError::RecoveryConflict)
        );
        assert_eq!(
            parse_args([
                "--recovery-dir",
                "state",
                "--offline-agent-config",
                "profile",
                "file.txt"
            ]),
            Err(CliError::RecoveryConflict)
        );
    }

    #[test]
    fn explicit_offline_profile_only() {
        assert_eq!(
            parse_args(["--offline-agent-config", "profile.json", "code.rs"]),
            Ok(CliAction::OpenWithOfflineAgent {
                path: "code.rs".into(),
                readonly: false,
                config: "profile.json".into()
            })
        );
        assert_eq!(
            parse_args(["code.rs", "--offline-agent-config"]),
            Err(CliError::MissingAgentConfig)
        );
        assert_eq!(
            parse_args(["--offline-agent-config", "--readonly", "code.rs"]),
            Err(CliError::MissingAgentConfig)
        );
        assert!(matches!(
            parse_args([
                "--offline-agent-config",
                "a",
                "--offline-agent-config",
                "b",
                "code.rs"
            ]),
            Err(CliError::UnexpectedArg(_))
        ));
    }

    #[test]
    fn parses_open_path() {
        assert_eq!(
            parse_args(["README.md"]),
            Ok(CliAction::Open {
                path: "README.md".to_string(),
                readonly: false,
            })
        );
    }

    #[test]
    fn parses_readonly_before_and_after_path() {
        assert_eq!(
            parse_args(["--readonly", "notes.txt"]),
            Ok(CliAction::Open {
                path: "notes.txt".to_string(),
                readonly: true,
            })
        );
        assert_eq!(
            parse_args(["notes.txt", "-r"]),
            Ok(CliAction::Open {
                path: "notes.txt".to_string(),
                readonly: true,
            })
        );
    }

    #[test]
    fn supports_double_dash_for_dash_prefixed_paths() {
        assert_eq!(
            parse_args(["-r", "--", "-weird-name.txt"]),
            Ok(CliAction::Open {
                path: "-weird-name.txt".to_string(),
                readonly: true,
            })
        );
    }

    #[test]
    fn parses_help_and_version_short_circuit() {
        assert_eq!(parse_args(["--help"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["-h"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["--version"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["-V"]), Ok(CliAction::Version));
    }

    #[test]
    fn rejects_missing_path_unknown_flag_and_extra_positional() {
        assert_eq!(parse_args(Vec::<&str>::new()), Err(CliError::MissingPath));
        assert_eq!(parse_args(["--readonly"]), Err(CliError::MissingPath));
        assert_eq!(
            parse_args(["--unknown"]),
            Err(CliError::UnknownFlag("--unknown".to_string()))
        );
        assert_eq!(
            parse_args(["a.txt", "b.txt"]),
            Err(CliError::UnexpectedArg("b.txt".to_string()))
        );
        assert_eq!(
            parse_args(["--", "-a.txt", "-b.txt"]),
            Err(CliError::UnexpectedArg("-b.txt".to_string()))
        );
    }

    #[test]
    fn preserves_unicode_paths() {
        let p = "docs/日本語🦀.md";
        assert_eq!(
            parse_args([p]),
            Ok(CliAction::Open {
                path: p.to_string(),
                readonly: false,
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_arg() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![0xff, 0xfe]);
        assert_eq!(parse_args([bad]), Err(CliError::InvalidUtf8Arg));
    }
}
