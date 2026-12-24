//! `Host` and `Origin` restrictions for the localhost server.
//!
//! Binding to `127.0.0.1` does not stop web pages opened in a browser on the same machine
//! from reaching the server. Every route, including the WebSocket upgrade that CORS does
//! not cover, rejects foreign `Origin` values and `Host` values that do not name this
//! server, which also defeats DNS rebinding.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower_http::cors::{AllowOrigin, CorsLayer};

/// Origins of the Tauri webviews and the Vite dev server.
const APP_ORIGINS: [&str; 5] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
    "http://localhost:1420",
    "http://127.0.0.1:1420",
];

#[derive(Debug)]
pub struct AccessPolicy {
    hosts: [String; 2],
    origins: Vec<HeaderValue>,
}

impl AccessPolicy {
    /// Build the policy for a server bound to `127.0.0.1:<port>`.
    pub fn new(port: u16) -> Self {
        let own_origin = HeaderValue::try_from(format!("http://127.0.0.1:{port}"))
            .expect("an address and port form a valid header value");
        Self {
            hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")],
            origins: APP_ORIGINS
                .into_iter()
                .map(HeaderValue::from_static)
                .chain([own_origin])
                .collect(),
        }
    }

    pub fn cors(&self) -> CorsLayer {
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(self.origins.iter().cloned()))
            .allow_methods([Method::GET, Method::POST])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
    }

    /// Exactly one `Host` header must name this server.
    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        let mut hosts = headers.get_all(header::HOST).iter();
        let (Some(host), None) = (hosts.next(), hosts.next()) else {
            return false;
        };
        host.to_str().is_ok_and(|host| {
            self.hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host))
        })
    }

    /// Non-browser clients send no `Origin` and are allowed.
    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(header::ORIGIN)
            .iter()
            .all(|origin| self.origins.contains(origin))
    }
}

pub async fn enforce(
    State(policy): State<Arc<AccessPolicy>>,
    request: Request,
    next: Next,
) -> Response {
    if !policy.host_allowed(request.headers()) {
        return (StatusCode::FORBIDDEN, "host not allowed").into_response();
    }
    if !policy.origin_allowed(request.headers()) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(name: header::HeaderName, values: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(name.clone(), HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn host_must_name_this_server() {
        let policy = AccessPolicy::new(4747);
        for host in ["127.0.0.1:4747", "localhost:4747", "LOCALHOST:4747"] {
            assert!(
                policy.host_allowed(&headers(header::HOST, &[host])),
                "{host}"
            );
        }
        for hosts in [
            &[][..],
            &["127.0.0.1"],
            &["127.0.0.1:4748"],
            &["evil.example:4747"],
            &["127.0.0.1:4747", "evil.example:4747"],
        ] {
            assert!(
                !policy.host_allowed(&headers(header::HOST, hosts)),
                "{hosts:?}"
            );
        }
    }

    #[test]
    fn origin_must_be_listed_when_present() {
        let policy = AccessPolicy::new(4747);
        assert!(policy.origin_allowed(&HeaderMap::new()));
        for origin in APP_ORIGINS.into_iter().chain(["http://127.0.0.1:4747"]) {
            assert!(
                policy.origin_allowed(&headers(header::ORIGIN, &[origin])),
                "{origin}"
            );
        }
        for origins in [
            &["null"][..],
            &["https://evil.example"],
            &["http://127.0.0.1:9999"],
            &["http://localhost:1420.evil.example"],
            &["tauri://localhost", "https://evil.example"],
        ] {
            assert!(
                !policy.origin_allowed(&headers(header::ORIGIN, origins)),
                "{origins:?}"
            );
        }
    }
}
