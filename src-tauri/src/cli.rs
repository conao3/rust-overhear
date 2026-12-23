use clap::{Args, Parser, Subcommand};
use overhear_cli::GlobalArgs;

#[derive(Parser, Debug)]
#[command(
    name = "overhear",
    version,
    about = "Language learning desktop app that turns system audio into subtitles"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Desktop application commands
    #[command(subcommand)]
    App(AppCommand),
}

#[derive(Subcommand, Debug)]
pub enum AppCommand {
    /// Open the caption bar and studio window, or focus an existing running instance
    StartApp(StartAppArgs),
}

#[derive(Args, Debug, Clone)]
pub struct StartAppArgs {
    /// Start in login autostart mode without opening the studio window.
    #[arg(long, overrides_with = "no_autostart")]
    pub autostart: bool,
    /// Open the studio window on startup (default).
    #[arg(long, overrides_with = "autostart")]
    pub no_autostart: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use overhear_cli::{EXIT_PARAM, Parsed, parse};
    use std::ffi::OsString;

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("overhear")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn parses_autostart() {
        let Parsed::Run(cli) = parse::<Cli>(argv(&["app", "start-app", "--autostart"])) else {
            panic!("expected run");
        };
        let Some(Command::App(AppCommand::StartApp(args))) = cli.command else {
            panic!("expected subcommand");
        };
        assert!(args.autostart);
    }

    #[test]
    fn accepts_global_flags_without_subcommand() {
        let Parsed::Run(cli) = parse::<Cli>(argv(&["--debug"])) else {
            panic!("expected run");
        };
        assert!(cli.global.debug);
        assert!(cli.command.is_none());
    }

    #[test]
    fn rejects_the_flat_flag() {
        let Parsed::Exit(code) = parse::<Cli>(argv(&["--autostart"])) else {
            panic!("expected exit");
        };
        assert_eq!(code, EXIT_PARAM);
    }
}
