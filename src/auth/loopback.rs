//! The browser redirect, translated from grokcli's `auth/loopback.py`: a tiny
//! HTTP listener on `http://127.0.0.1:<port>/callback` (56121, else any free
//! port), CORS for xAI's sign-in origins, and the manual-paste fallback for
//! remote sessions.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use crate::auth::oauth::{parse_qs_first, REDIRECT_HOST, REDIRECT_PATH, REDIRECT_PORT};
use crate::errors::{Error, Result};

const CORS_ORIGINS: [&str; 2] = ["https://accounts.x.ai", "https://auth.x.ai"];
const CONSOLE_BROWSERS: [&str; 7] = [
    "w3m",
    "lynx",
    "links",
    "links2",
    "elinks",
    "www-browser",
    "browsh",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallbackResult {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

fn from_query(query: &str) -> CallbackResult {
    CallbackResult {
        code: parse_qs_first(query, "code"),
        state: parse_qs_first(query, "state"),
        error: parse_qs_first(query, "error"),
        error_description: parse_qs_first(query, "error_description"),
    }
}

pub struct CallbackServer {
    listener: TcpListener,
    pub redirect_uri: String,
}

struct Incoming {
    method: String,
    target: String,
    origin: Option<String>,
}

fn read_request(stream: &TcpStream) -> Option<Incoming> {
    let mut reader = BufReader::new(stream.take(16 * 1024));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut origin = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("origin") {
                origin = Some(value.trim().to_string());
            }
        }
    }
    Some(Incoming {
        method,
        target,
        origin,
    })
}

fn cors_headers(origin: Option<&str>) -> String {
    match origin {
        Some(origin) if CORS_ORIGINS.contains(&origin) => format!(
            "Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\n\
             Access-Control-Allow-Headers: Content-Type\r\nAccess-Control-Allow-Private-Network: true\r\nVary: Origin\r\n"
        ),
        _ => String::new(),
    }
}

fn reply(stream: &mut TcpStream, status: &str, origin: Option<&str>, message: Option<&str>) {
    let cors = cors_headers(origin);
    let _ = match message {
        Some(message) => {
            let body = format!("<html><body><h2>imagine</h2><p>{message}</p></body></html>");
            write!(
                stream,
                "HTTP/1.1 {status}\r\n{cors}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        None => write!(
            stream,
            "HTTP/1.1 {status}\r\n{cors}Content-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    };
}

impl CallbackServer {
    pub fn bind() -> Result<Self> {
        let mut last_error = None;
        for port in [REDIRECT_PORT, 0] {
            match TcpListener::bind((REDIRECT_HOST, port)) {
                Ok(listener) => {
                    let port = listener
                        .local_addr()
                        .map_err(|e| Error::auth(e.to_string()))?
                        .port();
                    listener
                        .set_nonblocking(true)
                        .map_err(|e| Error::auth(e.to_string()))?;
                    return Ok(CallbackServer {
                        listener,
                        redirect_uri: format!("http://{REDIRECT_HOST}:{port}{REDIRECT_PATH}"),
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(Error::auth(format!(
            "Could not bind the OAuth callback listener on {REDIRECT_HOST}: {}",
            last_error.map(|e| e.to_string()).unwrap_or_default()
        ))
        .code("callback_bind_failed"))
    }

    /// Serves one connection; returns the callback once one carries a code or error.
    fn handle(stream: TcpStream) -> Option<CallbackResult> {
        let mut stream = stream;
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let request = read_request(&stream)?;
        let origin = request.origin.as_deref();
        if request.method.eq_ignore_ascii_case("OPTIONS") {
            reply(&mut stream, "204 No Content", origin, None);
            return None;
        }
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        if path != REDIRECT_PATH {
            reply(&mut stream, "404 Not Found", origin, None);
            return None;
        }
        let incoming = from_query(query);
        if incoming.code.is_none() && incoming.error.is_none() {
            reply(
                &mut stream,
                "400 Bad Request",
                origin,
                Some("No authorization code in callback. Re-run `imagine login`."),
            );
            return None;
        }
        let message = if incoming.error.is_some() {
            "Authorization failed. You can close this tab."
        } else {
            "Authorization received. You can close this tab and return to the terminal."
        };
        reply(&mut stream, "200 OK", origin, Some(message));
        Some(incoming)
    }

    /// Blocks until a callback arrives or `timeout` elapses (at least 5s).
    pub fn wait(&self, timeout: Duration) -> Result<CallbackResult> {
        let deadline = Instant::now() + timeout.max(Duration::from_secs(5));
        while Instant::now() < deadline {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(result) = Self::handle(stream) {
                        return Ok(result);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => {
                    return Err(Error::auth(format!(
                        "The OAuth callback listener failed: {e}"
                    )))
                }
            }
        }
        Err(
            Error::auth("Timed out waiting for the browser to complete authorization.")
                .code("callback_timeout"),
        )
    }
}

/// A pasted callback URL, `?code=...` fragment, or bare code value.
pub fn parse_pasted_callback(raw: &str) -> CallbackResult {
    let stripped = raw.trim();
    if stripped.is_empty() {
        return CallbackResult::default();
    }
    let query = if stripped.starts_with("http://") || stripped.starts_with("https://") {
        stripped
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or_default())
            .unwrap_or_default()
    } else if let Some(rest) = stripped.strip_prefix('?') {
        rest
    } else if stripped.contains('=') {
        stripped
    } else {
        return CallbackResult {
            code: Some(stripped.to_string()),
            ..CallbackResult::default()
        };
    };
    from_query(query)
}

pub fn prompt_manual_paste(redirect_uri: &str) -> CallbackResult {
    eprintln!(
        "\n--- Manual callback paste ---\n\
         After approving, your browser will try to load {redirect_uri}\n\
         (which fails on a remote machine — that's expected). Paste the FULL URL\n\
         from the address bar, a bare '?code=...&state=...' fragment, or, if the\n\
         consent page shows a code in-page, the bare code value."
    );
    eprint!("Callback URL: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    parse_pasted_callback(&line)
}

/// SSH sessions and browser-only cloud consoles, where loopback can't be reached.
pub fn is_remote_session(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |key: &str| env(key).is_some_and(|v| !v.is_empty());
    set("SSH_CLIENT")
        || set("SSH_TTY")
        || [
            "CLOUD_SHELL",
            "CODESPACES",
            "CODESPACE_NAME",
            "GITPOD_WORKSPACE_ID",
            "REPL_ID",
            "STACKBLITZ",
        ]
        .iter()
        .any(|key| set(key))
}

fn is_console_browser(value: &str) -> bool {
    let token = value.split_whitespace().next().unwrap_or_default();
    let name = std::path::Path::new(token)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    CONSOLE_BROWSERS.contains(&name.as_str())
}

/// True only when a real graphical browser is likely to open.
pub fn can_open_browser(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let browser = env("BROWSER").unwrap_or_default();
    if !browser.is_empty() && is_console_browser(&browser) {
        return false;
    }
    if cfg!(target_os = "linux")
        && env("DISPLAY").is_none()
        && env("WAYLAND_DISPLAY").is_none()
        && browser.is_empty()
    {
        return false;
    }
    true
}

/// Best-effort browser launch. On Windows `rundll32` takes the URL as one
/// argument, so no shell parses the `&`s in it.
pub fn open_browser(url: &str) -> bool {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    command.spawn().is_ok()
}

/// Confirms a redirect URI is http on 127.0.0.1 with an explicit port.
pub fn validate_loopback_redirect(redirect_uri: &str) -> Result<u16> {
    let invalid = || {
        Error::auth("OAuth redirect URI must be http://127.0.0.1:<port>.").code("redirect_invalid")
    };
    let rest = redirect_uri.strip_prefix("http://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = authority.split_once(':').ok_or_else(invalid)?;
    if host != REDIRECT_HOST {
        return Err(invalid());
    }
    port.parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_callbacks_in_every_shape() {
        let full = parse_pasted_callback("http://127.0.0.1:56121/callback?code=abc%2B1&state=s1#x");
        assert_eq!(
            (full.code.as_deref(), full.state.as_deref()),
            (Some("abc+1"), Some("s1"))
        );
        assert_eq!(
            parse_pasted_callback("?code=c&state=s").code.as_deref(),
            Some("c")
        );
        assert_eq!(parse_pasted_callback("code=c").code.as_deref(), Some("c"));
        let bare = parse_pasted_callback("  opaque ");
        assert_eq!((bare.code.as_deref(), bare.state), (Some("opaque"), None));
        let denied = parse_pasted_callback("?error=access_denied&error_description=no+plan");
        assert_eq!(denied.error_description.as_deref(), Some("no plan"));
        assert_eq!(parse_pasted_callback(""), CallbackResult::default());
    }

    #[test]
    fn redirects_sessions_and_browsers() {
        assert_eq!(
            validate_loopback_redirect("http://127.0.0.1:56121/callback").unwrap(),
            56121
        );
        assert!(validate_loopback_redirect("http://localhost:1/callback").is_err());
        assert!(validate_loopback_redirect("https://127.0.0.1:1/callback").is_err());
        assert!(validate_loopback_redirect("http://127.0.0.1/callback").is_err());
        let ssh = |k: &str| (k == "SSH_TTY").then(|| "/dev/pts/0".to_string());
        assert!(is_remote_session(&ssh));
        assert!(!is_remote_session(&|_: &str| None));
        let lynx = |k: &str| (k == "BROWSER").then(|| "/usr/bin/lynx -x".to_string());
        assert!(!can_open_browser(&lynx));
    }

    #[test]
    fn the_server_answers_preflight_ignores_strays_and_takes_the_callback() {
        let server = CallbackServer::bind().unwrap();
        let address = server
            .redirect_uri
            .trim_start_matches("http://")
            .trim_end_matches(REDIRECT_PATH)
            .to_string();
        let client = std::thread::spawn(move || {
            let send = |request: &str| {
                let mut stream = TcpStream::connect(&address).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                let mut reply = String::new();
                let _ = stream.read_to_string(&mut reply);
                reply
            };
            (
                send("OPTIONS /callback HTTP/1.1\r\nOrigin: https://accounts.x.ai\r\n\r\n"),
                send("GET /favicon.ico HTTP/1.1\r\n\r\n"),
                send("GET /callback?code=c1&state=s1 HTTP/1.1\r\nOrigin: https://evil.com\r\n\r\n"),
            )
        });
        let result = server.wait(Duration::from_secs(10)).unwrap();
        let (preflight, stray, callback) = client.join().unwrap();
        assert_eq!(
            (result.code.as_deref(), result.state.as_deref()),
            (Some("c1"), Some("s1"))
        );
        assert!(
            preflight.starts_with("HTTP/1.1 204")
                && preflight.contains("Access-Control-Allow-Origin: https://accounts.x.ai")
        );
        assert!(stray.starts_with("HTTP/1.1 404"));
        assert!(
            callback.contains("Authorization received") && !callback.contains("Access-Control")
        );
    }
}
