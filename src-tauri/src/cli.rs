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
    /// デスクトップアプリ
    #[command(subcommand)]
    App(AppCommand),
}

#[derive(Subcommand, Debug)]
pub enum AppCommand {
    /// 字幕バーとスタジオを開く。動いているものがあれば、そのスタジオを前に出して終わる
    StartApp(StartAppArgs),
}

#[derive(Args, Debug, Clone)]
pub struct StartAppArgs {
    /// ログイン時の自動起動として始める。スタジオを出さない。
    #[arg(long, overrides_with = "no_autostart")]
    pub autostart: bool,
    /// スタジオを出して始める (既定)。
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
        let Some(Command::App(AppCommand::StartApp(args))) = cli.command else { panic!("expected subcommand"); };
        assert!(args.autostart);
    }

    #[test]
    fn accepts_global_flags_without_subcommand() {
        let Parsed::Run(cli) = parse::<Cli>(argv(&["--debug"])) else { panic!("expected run"); };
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
