//! The bearer token `/mcp` requires: made once, kept in `conduit-mcp-token` beside the settings
//! store (the desktop app keeps it in the keychain), compared in constant time on every request.

use std::path::PathBuf;

use axum::{
    extract::Request,
    http::{header, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use once_cell::sync::Lazy;

use crate::server::ai::panel;

pub(super) fn token_file() -> PathBuf {
    crate::server::settings::data_dir().join("conduit-mcp-token")
}

/// The token in `path`, or a new one created there. The file is owner-only on Unix, from the
/// moment it exists, and an existing one is narrowed to that too. `None` when neither works:
/// the endpoint then refuses every request rather than run without a token.
fn load_or_create(path: &std::path::Path) -> Option<String> {
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim().to_owned();
        if t.len() >= 32 {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            return Some(t);
        }
        let _ = std::fs::remove_file(path);
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, token.as_bytes()));
    match written {
        Ok(()) => Some(token),
        // Another Conduit process created it first: use that one.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            match std::fs::read_to_string(path).map(|t| t.trim().to_owned()) {
                Ok(t) if t.len() >= 32 => Some(t),
                _ => {
                    eprintln!(
                        "mcp: {} exists but cannot be read as a token; the MCP endpoint refuses every request",
                        path.display()
                    );
                    None
                }
            }
        }
        Err(e) => {
            eprintln!(
                "mcp: could not create {}: {e}; the MCP endpoint refuses every request",
                path.display()
            );
            None
        }
    }
}

/// The default token: read (or made) once, replaced when the user asks for a new one.
static TOKEN: Lazy<std::sync::RwLock<Option<String>>> =
    Lazy::new(|| std::sync::RwLock::new(load_token()));

pub(super) fn token() -> Option<String> {
    TOKEN.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn fresh_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// A new default token in place of the old, which stops working at once: every client set up
/// with the old one has to be set up again. Kept as the old one was (the Keychain, or the
/// development server's file).
pub(super) fn replace_token() -> Result<(), String> {
    use crate::server::keychain::{self, MCP_TOKEN};
    let new = fresh_token();
    if keychain::system_service().is_some() {
        keychain::set(MCP_TOKEN, &new)?;
    } else {
        let path = token_file();
        crate::server::store::write_atomic(&path, new.as_bytes()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
    *TOKEN.write().unwrap_or_else(|e| e.into_inner()) = Some(new);
    eprintln!("mcp: the default token was replaced; clients set up with the old one are refused");
    Ok(())
}

/// The token. The desktop app keeps it in the Keychain: one an older Conduit left in the file is
/// moved there, and a new one is made only when the Keychain has none (not when it is locked).
/// The development server keeps it in its file.
fn load_token() -> Option<String> {
    use crate::server::keychain::{self, MCP_TOKEN};
    if keychain::system_service().is_none() {
        return load_or_create(&token_file());
    }
    match keychain::get(MCP_TOKEN) {
        Ok(t) if t.len() >= 32 => return Some(t),
        Ok(_) => {}
        Err(e) if !e.starts_with(keychain::NOT_FOUND) => {
            eprintln!("mcp: the token could not be read from the Keychain ({e}); the MCP endpoint refuses every request");
            return None;
        }
        Err(_) => {}
    }
    let old = std::fs::read_to_string(token_file())
        .map(|t| t.trim().to_owned())
        .ok()
        .filter(|t| t.len() >= 32);
    let token = old.unwrap_or_else(|| {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    });
    match keychain::set(MCP_TOKEN, &token) {
        Ok(()) => {
            let _ = std::fs::remove_file(token_file());
            Some(token)
        }
        Err(e) => {
            eprintln!("mcp: the token could not be kept in the Keychain ({e}); the MCP endpoint refuses every request");
            None
        }
    }
}

/// Compares every byte, so the time taken does not tell how much of a guess was right.
pub(super) fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The credentials of an `Authorization: Bearer …` header; the scheme in any case (RFC 7235).
fn bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, credentials) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| credentials.trim())
}

fn authorized(headers: &axum::http::HeaderMap, token: Option<&str>) -> bool {
    match (bearer(headers), token) {
        (Some(given), Some(token)) => same(given.as_bytes(), token.as_bytes()),
        _ => false,
    }
}

pub(super) async fn require_token(mut request: Request, next: Next) -> Response {
    // Without a token there is nothing to compare, so the token file is not even read. The
    // default token is everyone's; one made in the AI panel says which agent it is for.
    let who = match bearer(request.headers()) {
        Some(_) if authorized(request.headers(), token().as_deref()) => {
            Some(panel::rules::TokenIdentity::default())
        }
        Some(given) => panel::rules::identify(given),
        None => None,
    };
    match who {
        Some(who) => {
            request.extensions_mut().insert(who);
            next.run(request).await
        }
        None => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "missing or wrong bearer token; see Conduit's AI panel, Connect",
        )
            .into_response(),
    }
}

/// The token Conduit's own hook helper uses (see `hook::publish`): good for the hooks' two
/// routes (`/api/ai/now`, `/api/ai/event`) only, as the default token's, never for `/mcp`.
static HOOK_TOKEN: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub(super) fn set_hook_token(t: &str) {
    *HOOK_TOKEN.write().unwrap_or_else(|e| e.into_inner()) = Some(t.to_string());
}

/// What the hooks' routes take: the hook token, or any token `/mcp` takes (a hook set up with
/// the client's own token, an agent's included, touches that token's sessions).
pub(super) async fn require_hook_token(mut request: Request, next: Next) -> Response {
    let hook = HOOK_TOKEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let (Some(given), Some(hook)) = (bearer(request.headers()), hook.as_deref()) {
        if same(given.as_bytes(), hook.as_bytes()) {
            request
                .extensions_mut()
                .insert(panel::rules::TokenIdentity::default());
            return next.run(request).await;
        }
    }
    require_token(request, next).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    #[test]
    fn only_the_exact_bearer_token_is_authorized() {
        let token = "a".repeat(64);
        let good = format!("Bearer {token}");
        assert!(authorized(
            &headers(&[("authorization", &good)]),
            Some(&token)
        ));
        assert!(!authorized(
            &headers(&[("authorization", &format!("Bearer {}", "b".repeat(64)))]),
            Some(&token)
        ));
        assert!(
            !authorized(&headers(&[("authorization", &token)]), Some(&token)),
            "no scheme"
        );
        assert!(!authorized(&headers(&[]), Some(&token)));
        assert!(
            !authorized(&headers(&[("authorization", &good)]), None),
            "no token: refuse all"
        );
    }

    #[test]
    fn the_scheme_is_matched_in_any_case() {
        let token = "a".repeat(64);
        assert!(authorized(
            &headers(&[("authorization", &format!("bearer {token}"))]),
            Some(&token)
        ));
        assert!(authorized(
            &headers(&[("authorization", &format!("BEARER  {token} "))]),
            Some(&token)
        ));
        assert!(!authorized(
            &headers(&[("authorization", &format!("Basic {token}"))]),
            Some(&token)
        ));
    }

    #[test]
    fn a_token_file_another_process_created_first_is_used() {
        let dir = crate::server::scratch::Scratch::new("conduit-mcp", "");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("conduit-mcp-token");
        let theirs = "d".repeat(64);
        std::fs::write(&path, &theirs).unwrap();
        assert_eq!(load_or_create(&path).unwrap(), theirs);
    }

    #[test]
    fn a_token_is_created_once_and_read_back() {
        let dir = crate::server::scratch::Scratch::new("conduit-mcp", "");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("conduit-mcp-token");
        let first = load_or_create(&path).unwrap();
        assert_eq!(first.len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600, "owner-only from creation");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(load_or_create(&path).unwrap(), first, "kept across starts");
            assert_eq!(mode(&path), 0o600, "an existing one is narrowed");
        }
        std::fs::write(&path, "short").unwrap();
        let replaced = load_or_create(&path).unwrap();
        assert!(
            replaced.len() == 64 && replaced != first,
            "a malformed one is replaced"
        );
    }
}
