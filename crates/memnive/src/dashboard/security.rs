use crate::http::{digest, header, random_token};
use hyper::HeaderMap;
use sha2::{Sha256, digest::CtOutput};
use std::{io, sync::Mutex};

enum Credential {
    Launch(CtOutput<Sha256>),
    Session(CtOutput<Sha256>),
}

pub(super) struct BrowserAuth {
    cookie_name: String,
    credential: Mutex<Credential>,
}

impl BrowserAuth {
    pub(super) fn new(port: u16, launch_token: &str) -> Self {
        Self {
            // Cookies share a host across ports. Give concurrent Dashboards distinct names.
            cookie_name: format!("memnive_dashboard_{port}"),
            credential: Mutex::new(Credential::Launch(digest(launch_token))),
        }
    }

    pub(super) fn redeem(&self, token: &str) -> io::Result<Option<String>> {
        let mut credential = self
            .credential
            .lock()
            .expect("dashboard credential lock poisoned");
        let Credential::Launch(expected) = &*credential else {
            return Ok(None);
        };
        if *expected != digest(token) {
            return Ok(None);
        }
        let session = random_token()?;
        *credential = Credential::Session(digest(&session));
        Ok(Some(format!(
            "{}={session}; Path=/api; HttpOnly; SameSite=Strict",
            self.cookie_name
        )))
    }

    pub(super) fn accepts(&self, headers: &HeaderMap) -> bool {
        let Some(cookies) = header(headers, "cookie") else {
            return false;
        };
        let credential = self
            .credential
            .lock()
            .expect("dashboard credential lock poisoned");
        let Credential::Session(expected) = &*credential else {
            return false;
        };
        // Another loopback server can set a cookie of this name, and the
        // browser then sends both. One that carries the session is enough:
        // the secret of `valid_csrf`, not the cookie, tells the ports apart.
        cookies.split(';').any(|pair| {
            pair.trim()
                .split_once('=')
                .is_some_and(|(name, value)| name == self.cookie_name && *expected == digest(value))
        })
    }
}

/// The cookie reaches every port of this host, so it cannot identify a browser
/// on its own. This secret is only handed to the page in a URL fragment, which
/// stays within the origin, port included.
pub(super) fn valid_csrf(headers: &HeaderMap, csrf: &str) -> bool {
    header(headers, "x-memnive-csrf").is_some_and(|token| digest(token) == digest(csrf))
}

pub(super) fn valid_origin(headers: &HeaderMap, port: u16, require_origin: bool) -> bool {
    let Some(host) = header(headers, "host") else {
        return false;
    };
    let host = host.trim();
    if host != format!("127.0.0.1:{port}") && !(port == 80 && host == "127.0.0.1") {
        return false;
    }
    if !headers.contains_key("origin") {
        return !require_origin;
    }
    let Some(origin) = header(headers, "origin").and_then(|value| url::Url::parse(value).ok())
    else {
        return false;
    };
    origin.scheme() == "http"
        && origin.host_str() == Some("127.0.0.1")
        && origin.port_or_known_default() == Some(port)
        && origin.username().is_empty()
        && origin.password().is_none()
        && matches!(origin.path(), "" | "/")
        && origin.query().is_none()
        && origin.fragment().is_none()
}

pub(super) fn safe_path(target: &str) -> Option<String> {
    let path = target.split('?').next()?;
    if !path.starts_with('/') || path.contains('\\') || path.contains("//") {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = char::from(input.next()?).to_digit(16)?;
            let low = char::from(input.next()?).to_digit(16)?;
            let decoded = ((high << 4) | low) as u8;
            if matches!(decoded, b'/' | b'\\' | b'.' | 0) {
                return None;
            }
            bytes.push(decoded);
        } else if byte == 0 {
            return None;
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}
