use clap::{Args, Parser, Subcommand};
use overhear_cli::{GlobalArgs, parse_integer, parse_string};
use serde::Serialize;

#[derive(Parser, Debug)]
#[command(
    name = "overhear-server",
    version,
    about = "Localhost GraphQL server that turns system audio into live subtitles",
    subcommand_required = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// GraphQL server commands
    #[command(subcommand)]
    Server(ServerCommand),
}

#[derive(Subcommand, Debug)]
pub enum ServerCommand {
    /// Start the server, emit startup connection info, and serve requests
    StartServer(StartServerArgs),
}

#[derive(Args, Debug, Clone)]
pub struct StartServerArgs {
    /// TCP port on 127.0.0.1 (omit or pass 0 to let the OS assign an ephemeral port).
    #[arg(long, value_name = "INTEGER", value_parser = parse_integer::<u16>)]
    pub port: Option<u16>,
    /// Require bearer token authentication (default).
    #[arg(long, overrides_with = "no_auth")]
    pub auth: bool,
    /// Disable bearer token authentication (development only).
    #[arg(long, overrides_with = "auth")]
    pub no_auth: bool,
    /// Serve GraphiQL IDE at `/` (development only).
    #[arg(long, overrides_with = "no_graphiql")]
    pub graphiql: bool,
    /// Do not serve GraphiQL IDE at `/` (default).
    #[arg(long, overrides_with = "graphiql")]
    pub no_graphiql: bool,
    /// Run with the deterministic mock ASR engine (no native April model required).
    #[arg(long, overrides_with = "no_mock")]
    pub mock: bool,
    /// Run with the native `april-asr` engine (default).
    #[arg(long, overrides_with = "mock")]
    pub no_mock: bool,
    /// Enable second-pass `whisper.cpp` subtitle refinement (overrides saved setting).
    #[arg(long, overrides_with = "no_whisper")]
    pub whisper: bool,
    /// Disable second-pass `whisper.cpp` subtitle refinement.
    #[arg(long, overrides_with = "whisper")]
    pub no_whisper: bool,
    /// Worker thread count passed to `whisper-server` (default 2).
    #[arg(long, value_name = "INTEGER", value_parser = parse_integer::<usize>)]
    pub whisper_threads: Option<usize>,
    /// PCM16 amplitude threshold below which audio is gated as silence (0 disables gating).
    #[arg(long, value_name = "INTEGER", value_parser = parse_integer::<u16>)]
    pub silence_threshold: Option<u16>,
    /// Ring buffer length in seconds (default 600, max 86400).
    #[arg(long, value_name = "INTEGER", value_parser = parse_ring_seconds)]
    pub ring_seconds: Option<usize>,
    /// Target translation language code (defaults to saved UI setting or `ja`).
    #[arg(long, value_name = "STRING", value_parser = parse_string)]
    pub target_lang: Option<String>,
    /// Default translation engine ID (defaults to saved UI setting or `ollama`).
    #[arg(long, value_name = "STRING", value_parser = parse_string)]
    pub translator: Option<String>,
}

pub const MAX_RING_SECONDS: usize = 86_400;

fn parse_ring_seconds(raw: &str) -> Result<usize, String> {
    let value = parse_integer::<usize>(raw)?;
    if value > MAX_RING_SECONDS {
        return Err(format!("ring-seconds must be <= {MAX_RING_SECONDS}"));
    }
    Ok(value)
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "PascalCase")]
pub struct StartServerOutput {
    pub base_url: String,
    pub graphql_url: String,
    pub websocket_url: String,
    pub token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use overhear_cli::{EXIT_PARAM, Parsed, parse};
    use std::ffi::OsString;

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("overhear-server")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    fn start_server(args: &[&str]) -> StartServerArgs {
        match parse::<Cli>(argv(args)) {
            Parsed::Run(cli) => {
                let Command::Server(ServerCommand::StartServer(args)) = cli.command;
                args
            }
            Parsed::Exit(code) => panic!("exited with {code}"),
        }
    }

    #[test]
    fn parses_dev_server_flags() {
        let args = start_server(&[
            "server",
            "start-server",
            "--port",
            "4747",
            "--no-auth",
            "--graphiql",
            "--no-whisper",
        ]);
        assert_eq!(args.port, Some(4747));
        assert!(args.no_auth);
        assert!(args.graphiql);
        assert!(args.no_whisper);
        assert!(!args.mock);
    }

    #[test]
    fn rejects_the_flat_syntax() {
        let Parsed::Exit(code) = parse::<Cli>(argv(&["--port", "4747"])) else {
            panic!("expected exit");
        };
        assert_eq!(code, EXIT_PARAM);
    }

    #[test]
    fn output_keys_are_pascal_case() {
        let output = StartServerOutput {
            base_url: "http://127.0.0.1:4747".into(),
            graphql_url: "http://127.0.0.1:4747/graphql".into(),
            websocket_url: "ws://127.0.0.1:4747/graphql".into(),
            token: Some("t".into()),
        };
        assert_eq!(
            serde_json::to_value(output).unwrap(),
            serde_json::json!({
                "BaseUrl": "http://127.0.0.1:4747",
                "GraphqlUrl": "http://127.0.0.1:4747/graphql",
                "WebsocketUrl": "ws://127.0.0.1:4747/graphql",
                "Token": "t"
            })
        );
    }
}
