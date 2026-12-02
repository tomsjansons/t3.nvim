//! Sign-in: MCP OAuth (PKCE) against the local T3 server.
use crate::client::http_json;
use crate::error::{err, T3Error, R};
use crate::paths::{hostname, save_token, server_origin};
use serde_json::json;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};
use t3code_nvim_model::Get;

/// How long to wait for the browser to come back.
pub const LOGIN_WAIT: Duration = Duration::from_secs(300);

/// Sign in to the local server and save the token: you approve t3code-nvim in T3's page and pick its
/// access. Pick "Full access": threads running in full-access mode only take messages from
/// clients allowed that much. The token lasts 30 days.
pub fn login(open_browser: bool) -> R<String> {
    let origin = server_origin()?;
    let tok = login_flow(&origin, LOGIN_WAIT, |url| {
        println!("Approve t3code-nvim in T3 (choose Full access so it can message full-access threads):\n  {url}");
        if open_browser {
            xdg_open(url);
        }
    })?;
    save_token(&tok).map_err(|e| T3Error::Local(format!("saving the token: {e}")))?;
    Ok(tok)
}

/// Open a URL in the desktop's browser, in the background.
pub fn xdg_open(url: &str) {
    use std::process::{Command, Stdio};
    let _ = Command::new("xdg-open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// The OAuth flow against `origin`, without saving anything: register a client, hand the
/// approval URL to `show`, wait up to `wait` for the browser's redirect to a loopback port, and
/// trade the code for a token.
pub fn login_flow(origin: &str, wait: Duration, show: impl FnOnce(&str)) -> R<String> {
    use base64::Engine;
    use sha2::Digest;
    let origin = origin.trim_end_matches('/').to_string();
    let local = |e: std::io::Error| T3Error::Local(e.to_string());
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
    let meta =
        http_json(agent.get(&format!("{origin}/.well-known/oauth-authorization-server")).call(), "oauth metadata")?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(local)?;
    let port = listener.local_addr().map_err(local)?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let reg = http_json(
        agent.post(meta.st("registration_endpoint")).send_json(json!({
            "client_name": format!("t3code-nvim ({})", hostname()), "redirect_uris": [redirect],
            "grant_types": ["authorization_code"], "response_types": ["code"],
            "token_endpoint_auth_method": "none"})),
        "client registration",
    )?;
    let client_id = reg.st("client_id").to_string();
    let verifier = random_urlsafe(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    let state = random_urlsafe(16);
    let mut url = url::Url::parse(meta.st("authorization_endpoint")).map_err(|e| T3Error::Local(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("scope", "orchestration:read orchestration:operate")
        .append_pair("resource", &format!("{origin}/mcp"));
    show(url.as_str());
    let got = wait_for_redirect(&listener, wait)?;
    if got.get("state") != Some(&state) || !got.contains_key("code") {
        let why = got.get("error_description").or(got.get("error")).cloned().unwrap_or("state mismatch".into());
        return err(format!("not approved: {why}"));
    }
    let tok = http_json(
        agent.post(meta.st("token_endpoint")).send_form(&[
            ("grant_type", "authorization_code"),
            ("code", &got["code"]),
            ("redirect_uri", &redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
            ("resource", &format!("{origin}/mcp")),
        ]),
        "token",
    )?;
    let tok = tok.st("access_token").to_string();
    if tok.is_empty() {
        return err("token endpoint returned no access_token");
    }
    Ok(tok)
}

/// The loopback redirect: wait for the browser to come back with a code (or an error).
fn wait_for_redirect(listener: &std::net::TcpListener, wait: Duration) -> R<HashMap<String, String>> {
    listener.set_nonblocking(true).ok();
    let deadline = Instant::now() + wait;
    let mut got: HashMap<String, String> = HashMap::new();
    while !got.contains_key("code") && !got.contains_key("error") {
        if Instant::now() > deadline {
            return err(format!("no answer from the browser within {} minutes", wait.as_secs() / 60));
        }
        let (mut stream, _) = match listener.accept() {
            Ok(s) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        stream.set_nonblocking(false).ok();
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        if !path.starts_with("/callback") {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        if let Ok(u) = url::Url::parse(&format!("http://127.0.0.1{path}")) {
            for (k, v) in u.query_pairs() {
                got.insert(k.into_owned(), v.into_owned());
            }
        }
        let why = got.get("error_description").or(got.get("error")).cloned().unwrap_or("?".into());
        let text = if got.contains_key("code") {
            "t3code-nvim is signed in. You can close this tab.".to_string()
        } else {
            format!("t3code-nvim was not approved: {why}")
        };
        let body = format!("<p style='font:16px system-ui;margin:3em'>{}</p>", html_escape(&text));
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    }
    Ok(got)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `nbytes` random bytes from `/dev/urandom`, URL-safe base64.
pub fn random_urlsafe(nbytes: usize) -> String {
    use base64::Engine;
    use std::io::Read;
    let mut buf = vec![0u8; nbytes];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}
