#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use overhear_core::anki::AnkiConnect;
use overhear_core::dict::{DictEntry, DictSense, Dictionary, DictionaryRegistry, Pos};
use overhear_core::pipeline::Services;
use overhear_core::secrets::{ApiKeys, MemoryBackend};
use overhear_core::settings::SettingsStore;
use overhear_core::translate::TranslatorRegistry;
use overhear_core::vocab::VocabStore;
use overhear_core::{EngineChoice, Overhear, RuntimeConfig};
use overhear_server::types::{
    Segment, clamp_i64_to_i32, clamp_u32_to_i32, clamp_usize_to_i32, ms_to_f64,
};
use overhear_server::{AppState, build_router, build_schema};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct StubDictionary;

impl Dictionary for StubDictionary {
    fn id(&self) -> &'static str {
        "stub"
    }

    fn display_name(&self) -> &str {
        "Stub Dictionary"
    }

    fn lookup(&self, surface: &str) -> Vec<DictEntry> {
        match surface {
            "fox" => vec![DictEntry {
                lemma: "fox".into(),
                pos: Some(Pos::Noun),
                ipa_us: None,
                senses: vec![DictSense {
                    definition: "a small wild canine".into(),
                    synonyms: vec![],
                    examples: vec!["the quick brown fox".into()],
                }],
                source: "stub".into(),
            }],
            "dog" => vec![DictEntry {
                lemma: "dog".into(),
                pos: Some(Pos::Noun),
                ipa_us: None,
                senses: vec![DictSense {
                    definition: "a domesticated carnivore".into(),
                    synonyms: vec!["hound".into()],
                    examples: vec![],
                }],
                source: "stub".into(),
            }],
            _ => Vec::new(),
        }
    }
}

struct TestServer {
    addr: std::net::SocketAddr,
    token: Option<String>,
    overhear: Arc<Overhear>,
    handle: tokio::task::JoinHandle<()>,
    _data_dir: TempDir,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    async fn start(token: Option<&str>, graphiql: bool) -> Self {
        let data_dir = TempDir::new().unwrap();
        let settings = Arc::new(SettingsStore::open(data_dir.path()).unwrap());
        let vocab = Arc::new(VocabStore::open(data_dir.path()).unwrap());
        let api_keys = Arc::new(ApiKeys::load(Box::new(MemoryBackend::default()), &[]).unwrap());
        let translators =
            Arc::new(TranslatorRegistry::with_defaults(Arc::clone(&api_keys)).unwrap());
        translators.set_default("none").unwrap();

        let dictionaries = DictionaryRegistry::new(vec![Arc::new(StubDictionary)]);
        let services = Services {
            translators,
            whisper_threads: None,
            dictionaries: Arc::new(dictionaries),
            vocab,
            anki: Arc::new(AnkiConnect::new("http://127.0.0.1:1")),
            settings,
            api_keys,
        };
        let config = RuntimeConfig {
            engine: EngineChoice::Mock,
            spawn_capture: false,
            silence_threshold: 0,
            ..RuntimeConfig::default()
        };
        let overhear = Overhear::start(config, services).unwrap();
        let schema = build_schema(Arc::clone(&overhear));
        let token_owned = token.map(str::to_string);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(
            AppState {
                schema,
                overhear: Arc::clone(&overhear),
                token: token_owned.clone(),
            },
            graphiql,
            addr.port(),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        Self {
            addr,
            token: token_owned,
            overhear,
            handle,
            _data_dir: data_dir,
        }
    }

    async fn raw_http(
        &self,
        method: &str,
        path: &str,
        auth_header: Option<&str>,
        json_body: Option<&Value>,
    ) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let body_bytes = json_body
            .map(|v| serde_json::to_vec(v).unwrap())
            .unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            self.addr
        );
        if let Some(auth) = auth_header {
            req.push_str(&format!("Authorization: {auth}\r\n"));
        }
        if json_body.is_some() {
            req.push_str("Content-Type: application/json\r\n");
            req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        if !body_bytes.is_empty() {
            stream.write_all(&body_bytes).await.unwrap();
        }
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).await.unwrap();

        let split = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response missing header terminator");
        let head = String::from_utf8_lossy(&resp[..split]).to_string();
        let status_line = head.lines().next().unwrap_or("");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let body = decode_http_body(&head, &resp[split + 4..]);
        (status, head, body)
    }

    async fn graphql(&self, query: &str, variables: Value) -> Value {
        let auth = self.token.as_deref().map(|t| format!("Bearer {t}"));
        let payload = json!({ "query": query, "variables": variables });
        let (status, _headers, body) = self
            .raw_http("POST", "/graphql", auth.as_deref(), Some(&payload))
            .await;
        assert_eq!(status, 200, "unexpected HTTP status: {status}");
        serde_json::from_slice(&body).unwrap()
    }

    async fn feed_first_mock_sentence(&self) {
        // First MockRecognizer sentence has 9 words * 400ms = 3,600ms (57,600 samples at 16kHz).
        self.overhear.push_audio(&[1_200i16; 16_000 * 4]);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(seg) = self.overhear.segment(1)
                && seg.status == overhear_core::model::SegmentStatus::Final
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for MockRecognizer to finalize segment 1");
    }
}

fn decode_http_body(headers: &str, raw: &[u8]) -> Vec<u8> {
    let is_chunked = headers.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    if !is_chunked {
        return raw.to_vec();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        pos += rel_end + 2;
        if chunk_len == 0 || pos + chunk_len > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
    out
}

struct WsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl WsClient {
    async fn connect(addr: std::net::SocketAddr) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let ws_nonce = "dGhlIHNhbXBsZSBub25jZQ==";
        let req = [
            "GET /graphql HTTP/1.1".to_string(),
            format!("Host: {addr}"),
            "Upgrade: websocket".to_string(),
            "Connection: Upgrade".to_string(),
            format!("Sec-WebSocket-Key: {ws_nonce}"),
            "Sec-WebSocket-Version: 13".to_string(),
            "Sec-WebSocket-Protocol: graphql-transport-ws".to_string(),
            String::new(),
            String::new(),
        ]
        .join("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF during WebSocket handshake");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]);
        assert!(
            headers.starts_with("HTTP/1.1 101"),
            "expected 101 upgrade, got: {headers}"
        );
        let remaining = buf[header_end..].to_vec();
        Self {
            stream,
            buf: remaining,
        }
    }

    async fn send_json(&mut self, msg: &Value) {
        let payload = serde_json::to_vec(msg).unwrap();
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(0x81); // FIN + text frame
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else {
            let len16 = u16::try_from(payload.len()).expect("frame too large for test helper");
            frame.push(0x80 | 126);
            frame.extend_from_slice(&len16.to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn recv_json(&mut self) -> Option<Value> {
        loop {
            if let Some((opcode, payload, consumed)) = try_parse_ws_frame(&self.buf) {
                self.buf.drain(..consumed);
                match opcode {
                    0x1 => return Some(serde_json::from_slice(&payload).unwrap()),
                    0x8 => return None, // Close frame
                    0x9 => {
                        // Reply Pong to Ping.
                        let pong = [0x8A, 0x80, 1, 2, 3, 4];
                        let _ = self.stream.write_all(&pong).await;
                    }
                    _ => {}
                }
                continue;
            }
            let mut tmp = [0u8; 2048];
            let n = tokio::time::timeout(Duration::from_secs(3), self.stream.read(&mut tmp))
                .await
                .expect("timed out reading WebSocket frame")
                .ok()?;
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }
}

fn try_parse_ws_frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let opcode = buf[0] & 0x0f;
    let masked = (buf[1] & 0x80) != 0;
    let mut len = (buf[1] & 0x7f) as usize;
    let mut pos = 2;
    if len == 126 {
        if buf.len() < 4 {
            return None;
        }
        len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        pos = 4;
    } else if len == 127 {
        if buf.len() < 10 {
            return None;
        }
        len = u64::from_be_bytes(buf[2..10].try_into().unwrap()) as usize;
        pos = 10;
    }
    let mask = if masked {
        if buf.len() < pos + 4 {
            return None;
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        Some(m)
    } else {
        None
    };
    if buf.len() < pos + len {
        return None;
    }
    let mut payload = buf[pos..pos + len].to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Some((opcode, payload, pos + len))
}

#[tokio::test]
async fn http_auth_enforces_strict_bearer_token_and_allows_no_auth() {
    let srv = TestServer::start(Some("tok-http"), false).await;
    let body = json!({ "query": "{ captureState { asrEngine } }" });

    for bad_auth in [
        None,
        Some("tok-http"),
        Some("Bearer Bearer tok-http"),
        Some("Bearer bad"),
        Some("Basic tok-http"),
    ] {
        let (status, _, _) = srv
            .raw_http("POST", "/graphql", bad_auth, Some(&body))
            .await;
        assert_eq!(status, 401, "expected 401 for auth={bad_auth:?}");
    }

    let (status, _, resp) = srv
        .raw_http("POST", "/graphql", Some("Bearer tok-http"), Some(&body))
        .await;
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_slice(&resp).unwrap();
    assert_eq!(parsed["data"]["captureState"]["asrEngine"], "mock");

    let dev_srv = TestServer::start(None, true).await;
    let (status, _, _) = dev_srv
        .raw_http("POST", "/graphql", None, Some(&body))
        .await;
    assert_eq!(status, 200);
    let (graphiql_status, _, html) = dev_srv.raw_http("GET", "/", None, None).await;
    assert_eq!(graphiql_status, 200);
    assert!(String::from_utf8_lossy(&html).contains("GraphiQL"));
}

/// Send `request_line` with exactly the given headers and return the response head.
async fn send_head(srv: &TestServer, request_line: &str, headers: &[(&str, &str)]) -> String {
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let mut req = format!("{request_line} HTTP/1.1\r\n");
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await.unwrap();
        assert!(n > 0, "connection closed before the response head");
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&buf).to_ascii_lowercase()
}

#[tokio::test]
async fn foreign_origins_and_hosts_are_rejected_on_every_route_without_auth() {
    let srv = TestServer::start(None, true).await;
    let host = srv.addr.to_string();
    let localhost = format!("localhost:{}", srv.addr.port());
    let own_origin = format!("http://{host}");
    let websocket = [
        ("Upgrade", "websocket"),
        ("Connection", "Upgrade"),
        ("Sec-WebSocket-Key", concat!("dGhlIHNhbXBs", "ZSBub25jZQ==")),
        ("Sec-WebSocket-Version", "13"),
        ("Sec-WebSocket-Protocol", "graphql-transport-ws"),
    ];
    let preflight = [
        ("Access-Control-Request-Method", "POST"),
        (
            "Access-Control-Request-Headers",
            "authorization,content-type",
        ),
    ];

    for (request_line, extra, accepted) in [
        ("GET /graphql", &websocket[..], "http/1.1 101"),
        ("OPTIONS /graphql", &preflight[..], "http/1.1 200"),
        ("GET /", &[], "http/1.1 200"),
        ("GET /audio/1.wav", &[], "http/1.1 404"),
    ] {
        for (host, origin, allowed) in [
            (host.as_str(), None, true),
            (localhost.as_str(), Some("tauri://localhost"), true),
            (host.as_str(), Some(own_origin.as_str()), true),
            (host.as_str(), Some("https://evil.example"), false),
            (host.as_str(), Some("null"), false),
            ("evil.example", None, false),
            ("127.0.0.1", None, false),
        ] {
            let mut headers = vec![("Host", host)];
            headers.extend(origin.map(|origin| ("Origin", origin)));
            headers.extend_from_slice(extra);
            let head = send_head(&srv, request_line, &headers).await;
            let expected = if allowed { accepted } else { "http/1.1 403" };
            assert!(
                head.starts_with(expected),
                "{request_line} host={host} origin={origin:?}: {head}"
            );
            let allow_origin = head.contains("access-control-allow-origin:");
            assert!(allowed || !allow_origin, "{head}");
            if let Some(origin) = origin.filter(|_| allowed) {
                assert!(
                    head.contains(&format!("access-control-allow-origin: {origin}")),
                    "{head}"
                );
            }
        }
    }

    let preflight_head = send_head(
        &srv,
        "OPTIONS /graphql",
        &[
            ("Host", host.as_str()),
            ("Origin", "http://localhost:1420"),
            preflight[0],
            preflight[1],
        ],
    )
    .await;
    assert!(
        preflight_head.contains("access-control-allow-headers: authorization,content-type"),
        "{preflight_head}"
    );
}

#[tokio::test]
async fn foreign_origins_cannot_run_mutations_without_auth() {
    let srv = TestServer::start(None, false).await;
    let body = r#"{"query":"mutation { setTargetLang(lang: \"en\") { targetLang } }"}"#;
    let host = srv.addr.to_string();
    let length = body.len().to_string();
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let req = format!(
        "POST /graphql HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    assert!(resp.starts_with(b"HTTP/1.1 403"));
    assert_eq!(srv.overhear.target_lang(), "ja");
}

#[tokio::test]
async fn audio_endpoint_covers_401_400_404_and_200_valid_wav() {
    let srv = TestServer::start(Some("tok-wav"), false).await;
    srv.feed_first_mock_sentence().await;

    let (s401, _, _) = srv.raw_http("GET", "/audio/1.wav", None, None).await;
    assert_eq!(s401, 401);
    let (s401_wrong, _, _) = srv
        .raw_http("GET", "/audio/1.wav", Some("Bearer wrong"), None)
        .await;
    assert_eq!(s401_wrong, 401);

    for bad_path in ["/audio/bad.wav", "/audio/1.mp3", "/audio/-1.wav"] {
        let (s400, _, _) = srv
            .raw_http("GET", bad_path, Some("Bearer tok-wav"), None)
            .await;
        assert_eq!(s400, 400, "path={bad_path}");
    }

    let (s404, _, _) = srv
        .raw_http("GET", "/audio/999.wav", Some("Bearer tok-wav"), None)
        .await;
    assert_eq!(s404, 404);

    let (s200, headers, wav) = srv
        .raw_http("GET", "/audio/1.wav", Some("Bearer tok-wav"), None)
        .await;
    assert_eq!(s200, 200);
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: audio/wav")
    );
    assert!(wav.len() > 44);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
    assert_eq!(&wav[36..40], b"data");
}

#[tokio::test]
async fn websocket_auth_and_live_subscriptions_work_end_to_end() {
    let srv = TestServer::start(Some("tok-ws"), false).await;

    // Missing or wrong connectionParams.token must never receive connection_ack.
    for bad_payload in [json!({}), json!({ "token": "wrong" })] {
        let mut ws_bad = WsClient::connect(srv.addr).await;
        ws_bad
            .send_json(&json!({ "type": "connection_init", "payload": bad_payload }))
            .await;
        let msg = ws_bad.recv_json().await;
        assert!(
            msg.as_ref().is_none_or(|m| m["type"] != "connection_ack"),
            "unexpected ack for {bad_payload}: {msg:?}"
        );
    }

    // Valid token receives connection_ack and streams both rubySettingsUpdates and segmentUpdates.
    let mut ws = WsClient::connect(srv.addr).await;
    ws.send_json(&json!({
        "type": "connection_init",
        "payload": { "token": "tok-ws" }
    }))
    .await;
    let ack = ws.recv_json().await.expect("expected connection_ack");
    assert_eq!(ack["type"], "connection_ack");

    ws.send_json(&json!({
        "id": "ruby-1",
        "type": "subscribe",
        "payload": {
            "query": "subscription { rubySettingsUpdates { enabled knownWords size } }"
        }
    }))
    .await;
    let initial_ruby = ws.recv_json().await.unwrap();
    assert_eq!(initial_ruby["id"], "ruby-1");
    assert_eq!(initial_ruby["type"], "next");
    assert_eq!(
        initial_ruby["payload"]["data"]["rubySettingsUpdates"]["knownWords"],
        1000
    );

    let res = srv
        .graphql(
            "mutation($enabled: Boolean!, $knownWords: Int!, $size: Int!) { \
               setRubySettings(enabled: $enabled, knownWords: $knownWords, size: $size) { \
                 enabled knownWords size \
               } \
             }",
            json!({ "enabled": false, "knownWords": 3000, "size": 90 }),
        )
        .await;
    assert!(res.get("errors").is_none(), "{res}");

    let updated_ruby = ws.recv_json().await.unwrap();
    assert_eq!(updated_ruby["id"], "ruby-1");
    assert_eq!(
        updated_ruby["payload"]["data"]["rubySettingsUpdates"],
        json!({ "enabled": false, "knownWords": 3000, "size": 90 })
    );

    let receivers = srv.overhear.updates.receiver_count();
    ws.send_json(&json!({
        "id": "seg-1",
        "type": "subscribe",
        "payload": {
            "query": "subscription { segmentUpdates { id status sourceText } }"
        }
    }))
    .await;
    // Updates are only broadcast to current subscribers, so wait until the server has registered
    // this one before producing audio.
    let deadline = Instant::now() + Duration::from_secs(3);
    while srv.overhear.updates.receiver_count() <= receivers {
        assert!(
            Instant::now() < deadline,
            "segmentUpdates was not registered"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    srv.overhear.push_audio(&[1_200i16; 16_000 * 4]);
    let mut saw_final = false;
    for _ in 0..16 {
        let msg = ws.recv_json().await.expect("expected segment update");
        if msg["id"] == "seg-1" && msg["type"] == "next" {
            let seg = &msg["payload"]["data"]["segmentUpdates"];
            if seg["status"] == "FINAL" {
                assert_eq!(
                    seg["sourceText"],
                    "the quick brown fox jumps over the lazy dog"
                );
                saw_final = true;
                break;
            }
        }
    }
    assert!(saw_final, "did not receive FINAL segment over WebSocket");
}

#[tokio::test]
async fn queries_and_mutations_cover_vocab_preferences_keys_and_anki_errors() {
    let srv = TestServer::start(Some("tok-gql"), false).await;
    srv.feed_first_mock_sentence().await;

    // Segments, single segment, dictionary lookup, preferences, translation engines.
    let initial = srv
        .graphql(
            "{ \
               segments(limit: 5) { id status sourceText audioUrl tokens { index surface } } \
               segment(id: \"1\") { id sourceText } \
               lookup(word: \"FOX,\") { lemma posLabel source senses { definition } } \
               preferences { targetLang ollamaModel apiKeys { engineId configured } } \
               translationEngines { id isDefault } \
             }",
            json!({}),
        )
        .await;
    assert!(initial.get("errors").is_none(), "{initial}");
    assert_eq!(initial["data"]["segments"].as_array().unwrap().len(), 1);
    assert_eq!(
        initial["data"]["segment"]["sourceText"],
        "the quick brown fox jumps over the lazy dog"
    );
    assert_eq!(initial["data"]["lookup"][0]["lemma"], "fox");
    assert_eq!(
        initial["data"]["lookup"][0]["senses"][0]["definition"],
        "a small wild canine"
    );

    // Mute capture, set target language, set Ollama model, set default translator, set API keys.
    let muted = srv
        .graphql("mutation { muteCapture(ms: 2000) { muted } }", json!({}))
        .await;
    assert_eq!(muted["data"]["muteCapture"]["muted"], true);

    let lang = srv
        .graphql(
            "mutation { setTargetLang(lang: \"en\") { targetLang } }",
            json!({}),
        )
        .await;
    assert_eq!(lang["data"]["setTargetLang"]["targetLang"], "en");

    let bad_lang = srv
        .graphql(
            "mutation { setTargetLang(lang: \"   \") { targetLang } }",
            json!({}),
        )
        .await;
    assert!(bad_lang.get("errors").is_some());

    let bad_ruby = srv
        .graphql(
            "mutation { setRubySettings(enabled: true, knownWords: 20000, size: 75) { size } }",
            json!({}),
        )
        .await;
    assert!(bad_ruby.get("errors").is_some());

    let model = srv
        .graphql(
            "mutation { setOllamaModel(model: \"llama3:8b\") { ollamaModel } }",
            json!({}),
        )
        .await;
    assert_eq!(model["data"]["setOllamaModel"]["ollamaModel"], "llama3:8b");

    let bad_engine = srv
        .graphql(
            "mutation { setDefaultTranslator(engineId: \"nonexistent\") { id } }",
            json!({}),
        )
        .await;
    assert!(bad_engine.get("errors").is_some());

    let key_set = srv
        .graphql(
            "mutation { setApiKey(engineId: \"deepl\", key: \"dummy\") { apiKeys { engineId configured } } }",
            json!({}),
        )
        .await;
    assert!(key_set.get("errors").is_none(), "{key_set}");
    let deepl_configured = key_set["data"]["setApiKey"]["apiKeys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["engineId"] == "deepl")
        .unwrap()["configured"]
        .as_bool()
        .unwrap();
    assert!(deepl_configured);

    let key_cleared = srv
        .graphql(
            "mutation { setApiKey(engineId: \"deepl\", key: \"\") { apiKeys { engineId configured } } }",
            json!({}),
        )
        .await;
    let deepl_after_clear = key_cleared["data"]["setApiKey"]["apiKeys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["engineId"] == "deepl")
        .unwrap()["configured"]
        .as_bool()
        .unwrap();
    assert!(!deepl_after_clear);

    let unsupported_key = srv
        .graphql(
            "mutation { setApiKey(engineId: \"ollama\", key: \"x\") { targetLang } }",
            json!({}),
        )
        .await;
    assert!(unsupported_key.get("errors").is_some());

    // Save two vocabulary words, paginate with limit + offset, export invalid IDs, and remove.
    let sentence = "the quick brown fox jumps over the lazy dog";
    let saved_fox = srv
        .graphql(
            "mutation($text: String!) { \
               saveVocab(segmentId: \"1\", tokenIndex: 3, sourceText: $text, surface: \"fox\") { \
                 id lemma definition hasAudio \
               } \
             }",
            json!({ "text": sentence }),
        )
        .await;
    assert!(saved_fox.get("errors").is_none(), "{saved_fox}");
    let fox_id = saved_fox["data"]["saveVocab"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(saved_fox["data"]["saveVocab"]["lemma"], "fox");
    assert_eq!(
        saved_fox["data"]["saveVocab"]["definition"],
        "a small wild canine"
    );
    assert_eq!(saved_fox["data"]["saveVocab"]["hasAudio"], true);

    let saved_dog = srv
        .graphql(
            "mutation($text: String!) { \
               saveVocab(segmentId: \"1\", tokenIndex: 8, sourceText: $text, surface: \"dog\") { \
                 id lemma hasAudio \
               } \
             }",
            json!({ "text": sentence }),
        )
        .await;
    assert!(saved_dog.get("errors").is_none(), "{saved_dog}");

    let page0 = srv
        .graphql(
            "{ vocabCount vocab(limit: 1, offset: 0) { lemma } }",
            json!({}),
        )
        .await;
    assert_eq!(page0["data"]["vocabCount"], 2);
    assert_eq!(page0["data"]["vocab"][0]["lemma"], "dog");

    let page1 = srv
        .graphql("{ vocab(limit: 1, offset: 1) { id lemma } }", json!({}))
        .await;
    assert_eq!(page1["data"]["vocab"][0]["lemma"], "fox");
    assert_eq!(page1["data"]["vocab"][0]["id"], fox_id);

    // Invalid vocab IDs in exportToAnki must be reported per-item rather than silently dropped.
    let export = srv
        .graphql(
            "mutation { exportToAnki(vocabIds: [\"not-an-int\", \"bad-id\"]) { exported failures { vocabId reason } } }",
            json!({}),
        )
        .await;
    assert!(export.get("errors").is_none(), "{export}");
    assert_eq!(
        export["data"]["exportToAnki"]["exported"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        export["data"]["exportToAnki"]["failures"],
        json!([
            { "vocabId": "not-an-int", "reason": "invalid vocab id" },
            { "vocabId": "bad-id", "reason": "invalid vocab id" }
        ])
    );

    let removed_once = srv
        .graphql(
            "mutation($id: ID!) { removeVocab(id: $id) }",
            json!({ "id": fox_id }),
        )
        .await;
    assert_eq!(removed_once["data"]["removeVocab"], true);

    let removed_twice = srv
        .graphql(
            "mutation($id: ID!) { removeVocab(id: $id) }",
            json!({ "id": fox_id }),
        )
        .await;
    assert_eq!(removed_twice["data"]["removeVocab"], false);
}

#[tokio::test]
async fn millisecond_fields_stay_exact_beyond_the_int_range() {
    let start_ms = i32::MAX as u64 + 10_000;
    assert_eq!(ms_to_f64(start_ms), 2_147_493_647.0);

    let segment = Segment::from(overhear_core::model::Segment {
        id: 1,
        start_ms,
        end_ms: start_ms + 1,
        status: overhear_core::model::SegmentStatus::Final,
        source_text: String::new(),
        tokens: Vec::new(),
        translations: Vec::new(),
        translation_error: None,
        asr_engine: "mock".into(),
    });
    assert_eq!(segment.end_ms - segment.start_ms, 1.0);

    let srv = TestServer::start(None, false).await;
    let schema = srv
        .graphql(
            "{ segment: __type(name: \"Segment\") { fields { name type { ofType { name } } } } \
               token: __type(name: \"Token\") { fields { name type { ofType { name } } } } \
               state: __type(name: \"CaptureState\") { fields { name type { ofType { name } } } } }",
            json!({}),
        )
        .await;
    for (kind, field) in [
        ("segment", "startMs"),
        ("segment", "endMs"),
        ("token", "startMs"),
        ("state", "capturedMs"),
        ("state", "bufferedMs"),
    ] {
        let fields = schema["data"][kind]["fields"].as_array().unwrap();
        let found = fields.iter().find(|f| f["name"] == field).unwrap();
        assert_eq!(found["type"]["ofType"]["name"], "Float", "{kind}.{field}");
    }
}

#[test]
fn i32_clamp_helpers_saturate_without_wrapping_negative() {
    assert_eq!(clamp_usize_to_i32(usize::MAX), i32::MAX);
    assert_eq!(clamp_u32_to_i32(u32::MAX), i32::MAX);
    assert_eq!(clamp_i64_to_i32(-50), 0);
    assert_eq!(clamp_i64_to_i32(i64::MAX), i32::MAX);
}
