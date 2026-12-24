//! Localhost HTTP and WebSocket GraphQL server for `overhear`.
//!
//! Exposes `127.0.0.1` HTTP and `graphql-ws` endpoints rather than custom Tauri IPC
//! so streaming subtitle revisions flow natively into Apollo Client subscriptions.

pub mod access;
pub mod cli;
pub mod schema;
pub mod types;

use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context as _;
use async_graphql::http::{ALL_WEBSOCKET_PROTOCOLS, GraphiQLSource};
use async_graphql::{Data, Schema};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::Router;
use axum::extract::{Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use overhear_cli::{CliError, GlobalArgs};
use overhear_core::anki::AnkiConnect;
use overhear_core::dict::DictionaryRegistry;
use overhear_core::pipeline::Services;
use overhear_core::ring::encode_wav;
use overhear_core::secrets::{ApiKeys, KeyringBackend};
use overhear_core::settings::SettingsStore;
use overhear_core::translate::TranslatorRegistry;
use overhear_core::vocab::VocabStore;
use overhear_core::{EngineChoice, Overhear, RuntimeConfig};
use rand::RngExt;

use access::AccessPolicy;
use cli::{Cli, Command, ServerCommand, StartServerArgs, StartServerOutput};
use schema::{MutationRoot, OverhearSchema, QueryRoot, SubscriptionRoot};

#[derive(Clone)]
pub struct AppState {
    pub schema: OverhearSchema,
    pub overhear: Arc<Overhear>,
    pub token: Option<String>,
}

pub fn build_schema(overhear: Arc<Overhear>) -> OverhearSchema {
    Schema::build(QueryRoot, MutationRoot, SubscriptionRoot)
        .data(overhear)
        .finish()
}

/// Build the router for a server bound to `127.0.0.1:<port>`.
pub fn build_router(state: AppState, enable_graphiql: bool, port: u16) -> Router {
    let policy = Arc::new(AccessPolicy::new(port));
    let mut app = Router::new()
        .route("/graphql", post(graphql_handler))
        .route("/graphql", get(graphql_ws_handler))
        .route("/audio/{file}", get(audio_handler));
    if enable_graphiql {
        app = app.route("/", get(graphiql));
    }
    app.layer(policy.cors())
        .layer(middleware::from_fn_with_state(policy, access::enforce))
        .with_state(state)
}

fn random_token() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..32)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

/// Constant-time comparison for authentication tokens.
pub fn token_matches(provided: &str, expected: &str) -> bool {
    let a = provided.as_bytes();
    let b = expected.as_bytes();
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

pub fn header_matches_token(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true; // --no-auth
    };
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .is_some_and(|provided| token_matches(provided, expected))
}

/// Validate the `Authorization` header token against server state.
fn header_token_ok(state: &AppState, headers: &HeaderMap) -> bool {
    header_matches_token(headers, state.token.as_deref())
}

async fn graphql_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: GraphQLRequest,
) -> Response {
    if !header_token_ok(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid token").into_response();
    }
    let resp: GraphQLResponse = state.schema.execute(req.into_inner()).await.into();
    resp.into_response()
}

/// `graphql-ws` endpoint consumed by Apollo's `GraphQLWsLink`; authenticates via `connectionParams.token`.
async fn graphql_ws_handler(
    State(state): State<AppState>,
    protocol: GraphQLProtocol,
    websocket: WebSocketUpgrade,
) -> Response {
    let schema = state.schema.clone();
    let expected = state.token.clone();
    websocket
        .protocols(ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| {
            GraphQLWebSocket::new(socket, schema, protocol)
                .on_connection_init(move |value| {
                    let expected = expected.clone();
                    async move {
                        let Some(expected) = expected else {
                            return Ok(Data::default());
                        };
                        let provided = value.get("token").and_then(|v| v.as_str());
                        if provided.is_some_and(|p| token_matches(p, &expected)) {
                            Ok(Data::default())
                        } else {
                            Err(async_graphql::Error::new("invalid token"))
                        }
                    }
                })
                .serve()
        })
}

/// Serve WAV audio clips for buffered segments without embedding binary blobs inside GraphQL payloads.
async fn audio_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    // Authenticate exclusively via the `Authorization` header (never URL query tokens);
    // the frontend fetches the clip into a Blob URL before handing it to `<audio>`.
    if !header_token_ok(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid token").into_response();
    }
    let Some(id) = file
        .strip_suffix(".wav")
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return (StatusCode::BAD_REQUEST, "bad segment id").into_response();
    };
    let Some(samples) = state.overhear.segment_audio(id) else {
        return (StatusCode::NOT_FOUND, "audio is no longer buffered").into_response();
    };
    let wav = encode_wav(&samples, state.overhear.config.sample_rate);
    ([(header::CONTENT_TYPE, "audio/wav")], wav).into_response()
}

async fn graphiql() -> impl IntoResponse {
    Html(
        GraphiQLSource::build()
            .endpoint("/graphql")
            .subscription_endpoint("/graphql")
            .finish(),
    )
}

pub fn resolve_refinement_enabled(whisper: bool, no_whisper: bool, settings_enabled: bool) -> bool {
    if no_whisper {
        false
    } else if whisper {
        true
    } else {
        settings_enabled
    }
}

fn other(err: anyhow::Error) -> CliError {
    CliError::Other(format!("{err:#}"))
}

async fn start_server(global: &GlobalArgs, args: StartServerArgs) -> Result<(), CliError> {
    let data_dir = overhear_core::data_dir().map_err(other)?;
    let settings = Arc::new(
        SettingsStore::open(&data_dir)
            .context("failed to load settings")
            .map_err(other)?,
    );

    // Continue without preloaded keys if Secret Service is unavailable so local subtitles still work;
    // saving a new API key will surface an error at save time.
    let api_keys = match ApiKeys::load(Box::new(KeyringBackend), &["deepl", "google"]) {
        Ok(keys) => keys,
        Err(err) => {
            tracing::warn!(%err, "failed to read API keys; continuing without them");
            ApiKeys::load(Box::new(KeyringBackend), &[]).map_err(other)?
        }
    };
    let api_keys = Arc::new(api_keys);

    let registry = TranslatorRegistry::with_defaults(Arc::clone(&api_keys))
        .context("failed to configure translation engines")
        .map_err(other)?;
    match &args.translator {
        Some(id) => registry
            .set_default(id)
            .map_err(|err| CliError::Target(format!("--translator: {err}")))?,
        None => {
            if let Some(id) = settings.get().translator {
                registry.set_default(&id).map_err(other)?;
            }
        }
    }
    if let Some(model) = settings.get().ollama_model {
        registry.ollama().set_model(&model).map_err(other)?;
    }

    let config = RuntimeConfig {
        silence_threshold: args
            .silence_threshold
            .unwrap_or(overhear_core::gate::DEFAULT_THRESHOLD),
        ring_seconds: args.ring_seconds.unwrap_or(600),
        target_lang: args
            .target_lang
            .clone()
            .or_else(|| settings.get().target_lang)
            .unwrap_or_else(|| "ja".to_string()),
        engine: if args.mock {
            EngineChoice::Mock
        } else {
            EngineChoice::April
        },
        ..RuntimeConfig::default()
    };

    let dictionaries = DictionaryRegistry::from_env();
    if dictionaries.is_empty() {
        tracing::warn!("no dictionaries were loaded; word definitions will be unavailable");
    }
    let vocab = VocabStore::open(&data_dir)
        .context("failed to open the vocabulary store")
        .map_err(other)?;
    tracing::info!(
        saved = vocab.count().unwrap_or(0),
        "loaded the vocabulary store"
    );

    let translators = Arc::new(registry);
    // Warm up the default translation model in the background so the first request does not stall.
    tokio::spawn({
        let translators = Arc::clone(&translators);
        async move { translators.warm_up_default().await }
    });

    let refinement_enabled = resolve_refinement_enabled(
        args.whisper,
        args.no_whisper,
        settings.get().refinement_enabled,
    );
    let services = Services {
        translators,
        whisper_threads: (!args.no_whisper).then_some(args.whisper_threads.unwrap_or(2)),
        dictionaries: Arc::new(dictionaries),
        vocab: Arc::new(vocab),
        anki: Arc::new(AnkiConnect::from_env()),
        settings,
        api_keys,
    };

    let overhear = Overhear::start(config, services)
        .context("failed to start the pipeline")
        .map_err(other)?;
    if refinement_enabled {
        overhear.set_refinement_enabled(true).await.map_err(other)?;
    }

    let schema = build_schema(Arc::clone(&overhear));

    let token = if args.no_auth {
        tracing::warn!(
            "authentication is disabled by --no-auth; any local process can read subtitles and change settings"
        );
        None
    } else {
        Some(random_token())
    };

    let state = AppState {
        schema,
        overhear,
        token: token.clone(),
    };
    // Bind strictly to 127.0.0.1, defaulting to an OS-assigned ephemeral port.
    let addr = SocketAddr::from(([127, 0, 0, 1], args.port.unwrap_or(0)));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| CliError::Target(format!("failed to bind {addr}: {err}")))?;
    let local = listener
        .local_addr()
        .map_err(|err| CliError::Other(err.to_string()))?;
    let app = build_router(state, args.graphiql, local.port());

    // Emit startup connection metadata consumed by Tauri and webviews.
    let announce = StartServerOutput {
        base_url: format!("http://{local}"),
        graphql_url: format!("http://{local}/graphql"),
        websocket_url: format!("ws://{local}/graphql"),
        token,
    };
    let value = serde_json::to_value(announce).map_err(|err| CliError::Other(err.to_string()))?;
    overhear_cli::emit(global, &value);
    let _ = std::io::stdout().flush();

    tracing::info!(%local, "started overhear-server");
    axum::serve(listener, app)
        .await
        .map_err(|err| CliError::Other(err.to_string()))
}

fn execute(cli: Cli) -> Result<(), CliError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| CliError::Other(format!("failed to start tokio: {err}")))?;
    match cli.command {
        Command::Server(ServerCommand::StartServer(args)) => {
            runtime.block_on(start_server(&cli.global, args))
        }
    }
}

pub fn run_main() -> ! {
    // Reserve stdout strictly for startup connection JSON; send all logs to stderr.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,overhear=debug".into()),
        )
        .init();
    std::process::exit(overhear_cli::run::<Cli>(
        std::env::args_os().collect(),
        execute,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn bearer_header_validation_is_strict() {
        let mut headers = HeaderMap::new();
        assert!(header_matches_token(&headers, None));
        assert!(!header_matches_token(&headers, Some("secret")));

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("secret"));
        assert!(!header_matches_token(&headers, Some("secret")));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer Bearer secret"),
        );
        assert!(!header_matches_token(&headers, Some("secret")));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!header_matches_token(&headers, Some("secret")));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert!(header_matches_token(&headers, Some("secret")));
    }

    #[test]
    fn whisper_flag_precedence_matches_three_states() {
        assert!(!resolve_refinement_enabled(true, true, true));
        assert!(!resolve_refinement_enabled(false, true, true));
        assert!(resolve_refinement_enabled(true, false, false));
        assert!(resolve_refinement_enabled(false, false, true));
        assert!(!resolve_refinement_enabled(false, false, false));
    }

    #[test]
    fn token_matches_checks_equality_and_length() {
        assert!(token_matches("abc123", "abc123"));
        assert!(!token_matches("abc123", "abc124"));
        assert!(!token_matches("abc", "abc123"));
        assert!(!token_matches("abc123", "abc"));
        assert!(token_matches("", ""));
    }
}
