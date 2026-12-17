//! A very small Chrome DevTools Protocol client.
//!
//! Steam's UI is Chromium. With `-cef-enable-debugging` it exposes the CDP
//! endpoint on localhost, which is the only supported way to run our own script
//! inside the client's main window.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{json, Value};
use tungstenite::http::Uri;

static HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(1)))
        .user_agent(crate::http::USER_AGENT)
        .build()
        .into()
});

fn loopback_addrs(port: u16) -> [SocketAddr; 2] {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
}

fn get_json(addr: SocketAddr, path: &str) -> Option<Value> {
    let mut response = HTTP.get(format!("http://{addr}{path}")).call().ok()?;
    if !response.status().is_success() {
        return None;
    }
    serde_json::from_reader(response.body_mut().as_reader()).ok()
}

fn websocket_uri(ws_url: &str) -> Option<(Uri, SocketAddr)> {
    let uri = ws_url.parse::<Uri>().ok()?;
    let addr: SocketAddr = uri.authority()?.as_str().parse().ok()?;
    (uri.scheme_str() == Some("ws")
        && addr.ip().is_loopback()
        && uri.path().starts_with("/devtools/"))
    .then_some((uri, addr))
}

fn advertises_debugger(value: &Value, addr: SocketAddr) -> bool {
    target_addr(value) == Some(addr)
}

fn valid_version(value: &Value, addr: SocketAddr) -> bool {
    value["Browser"]
        .as_str()
        .is_some_and(|browser| !browser.is_empty())
        && value["Protocol-Version"]
            .as_str()
            .and_then(|version| version.split_once('.'))
            .is_some_and(|(major, minor)| {
                major.parse::<u32>().is_ok() && minor.parse::<u32>().is_ok()
            })
        && (value.get("webSocketDebuggerUrl").is_none() || advertises_debugger(value, addr))
}

fn targets_at(addr: SocketAddr) -> Option<Vec<Value>> {
    let Value::Array(mut list) = get_json(addr, "/json/list")? else {
        return None;
    };
    list.retain(|target| target["type"].is_string() && advertises_debugger(target, addr));
    (!list.is_empty()).then_some(list)
}

pub fn debug_addr(port: u16) -> Option<SocketAddr> {
    loopback_addrs(port).into_iter().find(|&addr| {
        get_json(addr, "/json/version").is_some_and(|value| valid_version(&value, addr))
            || targets_at(addr).is_some()
    })
}

pub fn browser_websocket(port: u16) -> Option<String> {
    loopback_addrs(port).into_iter().find_map(|addr| {
        let value = get_json(addr, "/json/version")?;
        if !valid_version(&value, addr) {
            return None;
        }
        value
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

pub fn targets(port: u16) -> Vec<Value> {
    loopback_addrs(port)
        .into_iter()
        .filter_map(targets_at)
        .flatten()
        .collect()
}

pub fn target_addr(target: &Value) -> Option<SocketAddr> {
    target["webSocketDebuggerUrl"]
        .as_str()
        .and_then(websocket_uri)
        .map(|(_, addr)| addr)
}

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>;

fn connect(ws_url: &str) -> Result<Socket, String> {
    let (uri, _) = websocket_uri(ws_url).ok_or("invalid local CDP WebSocket URL")?;
    tungstenite::client::connect_with_config(uri, None, 0)
        .map(|(socket, _)| socket)
        .map_err(|error| format!("cannot connect to CDP: {error}"))
}

/// One live socket per target. A handshake costs a few milliseconds and the pump
/// asks for state every 400 ms, so reconnecting each time was pure churn.
static SOCKETS: std::sync::Mutex<Option<std::collections::HashMap<String, Socket>>> =
    std::sync::Mutex::new(None);

fn take_socket(ws_url: &str, timeout: std::time::Duration) -> Result<Socket, String> {
    let cached = {
        let mut guard = SOCKETS
            .lock()
            .map_err(|_| "CDP socket cache is poisoned".to_string())?;
        guard
            .get_or_insert_with(std::collections::HashMap::new)
            .remove(ws_url)
    };
    let mut socket = match cached {
        Some(socket) => socket,
        None => connect(ws_url)?,
    };
    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() {
        let _ = stream.set_read_timeout(Some(timeout));
    }
    Ok(socket)
}

fn keep_socket(ws_url: &str, socket: Socket) {
    if let Ok(mut guard) = SOCKETS.lock() {
        let map = guard.get_or_insert_with(std::collections::HashMap::new);
        if map.len() >= 24 {
            map.clear();
        }
        map.insert(ws_url.to_string(), socket);
    }
}

pub fn command(
    ws_url: &str,
    method: &str,
    params: Value,
    session_id: Option<&str>,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    use tungstenite::Message;

    let mut socket = take_socket(ws_url, timeout)?;
    let mut request = json!({ "id": 1, "method": method, "params": params });
    if let Some(session_id) = session_id {
        request["sessionId"] = json!(session_id);
    }
    socket
        .send(Message::Text(request.to_string().into()))
        .map_err(|error| format!("cannot send to CDP: {error}"))?;

    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::time::Instant::now() > deadline {
            return Err(format!("CDP timed out waiting for {method}"));
        }
        let message = match socket.read() {
            Ok(message) => message,
            Err(error) => return Err(format!("CDP read failed: {error}")),
        };
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Close(_) => return Err("CDP closed the connection".into()),
            _ => continue,
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if parsed.get("id").and_then(Value::as_i64) != Some(1) {
            continue;
        }
        if let Some(error) = parsed.get("error") {
            return Err(error.to_string());
        }
        keep_socket(ws_url, socket);
        return Ok(parsed.get("result").cloned().unwrap_or_else(|| json!({})));
    }
}

pub fn evaluate(
    ws_url: &str,
    expression: &str,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    let result = command(
        ws_url,
        "Runtime.evaluate",
        json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
        None,
        timeout,
    )?;
    if let Some(details) = result.get("exceptionDetails") {
        let detail = details.get("text").cloned();
        return Err(detail
            .map(|value| value.to_string())
            .unwrap_or_else(|| "evaluation threw".into()));
    }
    Ok(result
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null))
}

/// Evaluate inside a named isolated world of the page. The world is created on the
/// current document, so it shares the DOM with Steam's UI but not its JavaScript
/// globals; a plugin cannot see or overwrite the page's own objects.
pub fn evaluate_isolated(
    ws_url: &str,
    world_name: &str,
    expression: &str,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::Message;

    let mut socket = connect(ws_url)?;
    if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
        let _ = stream.set_read_timeout(Some(timeout));
    }

    let mut next_id = 0i64;
    let mut send = |socket: &mut tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>,
                    method: &str,
                    params: Value|
     -> Result<Value, String> {
        next_id += 1;
        let id = next_id;
        let request = json!({ "id": id, "method": method, "params": params });
        socket
            .send(Message::Text(request.to_string().into()))
            .map_err(|error| format!("cannot send to CDP: {error}"))?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if std::time::Instant::now() > deadline {
                return Err(format!("CDP timed out waiting for {method}"));
            }
            let message = match socket.read() {
                Ok(message) => message,
                Err(error) => return Err(format!("CDP read failed: {error}")),
            };
            let text = match message {
                Message::Text(text) => text.to_string(),
                Message::Close(_) => return Err("CDP closed the connection".into()),
                _ => continue,
            };
            let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if parsed.get("id").and_then(Value::as_i64) != Some(id) {
                continue;
            }
            if let Some(error) = parsed.get("error") {
                return Err(error.to_string());
            }
            return Ok(parsed.get("result").cloned().unwrap_or_else(|| json!({})));
        }
    };

    // Page.enable is best-effort: some windows answer it with an error and still
    // accept the rest.
    let _ = send(&mut socket, "Page.enable", json!({}));
    let tree = send(&mut socket, "Page.getFrameTree", json!({}))?;
    let frame = tree
        .pointer("/frameTree/frame/id")
        .and_then(Value::as_str)
        .ok_or("no frame to attach to")?
        .to_string();
    let world = send(
        &mut socket,
        "Page.createIsolatedWorld",
        json!({ "frameId": frame, "worldName": world_name, "grantUniversalAccess": false }),
    )?;
    let context = world
        .get("executionContextId")
        .and_then(Value::as_i64)
        .ok_or("CDP did not return an isolated world")?;
    let result = send(
        &mut socket,
        "Runtime.evaluate",
        json!({ "expression": expression, "contextId": context, "returnByValue": true, "awaitPromise": true }),
    )?;
    if let Some(details) = result.get("exceptionDetails") {
        return Err(details.to_string());
    }
    Ok(result
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn accept(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    return stream;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("test client did not connect: {error}"),
            }
        }
    }

    fn serve_http(
        listener: TcpListener,
        replies: Vec<(&'static str, &'static str, Value)>,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            for (path, status, body) in replies {
                let mut stream = accept(&listener);
                let mut lines = BufReader::new(&mut stream).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("GET {path} HTTP/1.1")
                );
                let headers: Vec<_> = lines
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect();
                let expected_host = format!("host: {}", listener.local_addr().unwrap());
                assert!(headers
                    .iter()
                    .any(|line| line.eq_ignore_ascii_case(&expected_host)));
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        })
    }

    #[test]
    fn falls_back_to_ipv6_when_ipv4_is_not_cdp() {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = v4.local_addr().unwrap().port();
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).unwrap();
        let ipv6_addr = v6.local_addr().unwrap();
        let target_url = format!("ws://{ipv6_addr}/devtools/page/ABC");
        let v4 = serve_http(
            v4,
            vec![
                ("/json/version", "404 Not Found", json!({"error":"missing"})),
                ("/json/list", "404 Not Found", json!({"error":"missing"})),
                (
                    "/json/list",
                    "200 OK",
                    json!([{"type":"page", "url":"https://example.com"}]),
                ),
            ],
        );
        let v6 = serve_http(
            v6,
            vec![
                (
                    "/json/version",
                    "200 OK",
                    json!({"Browser":"Chrome/131", "Protocol-Version":"1.3"}),
                ),
                (
                    "/json/list",
                    "200 OK",
                    json!([{"type":"page", "webSocketDebuggerUrl":target_url}]),
                ),
            ],
        );
        assert_eq!(debug_addr(port), Some(ipv6_addr));
        assert_eq!(targets(port)[0]["webSocketDebuggerUrl"], target_url);
        v4.join().unwrap();
        v6.join().unwrap();
    }

    #[test]
    fn collects_both_target_lists_when_ipv4_has_an_unrelated_debugger() {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = v4.local_addr().unwrap().port();
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).unwrap();
        let browser = json!({
            "type": "page", "title": "Browser", "url": "https://example.com",
            "webSocketDebuggerUrl": format!("ws://{}/devtools/page/browser", v4.local_addr().unwrap())
        });
        let steam = json!({
            "type": "page", "title": "Steam", "url": "about:blank?createflags=18",
            "webSocketDebuggerUrl": format!("ws://{}/devtools/page/steam", v6.local_addr().unwrap())
        });
        let v4 = serve_http(v4, vec![("/json/list", "200 OK", json!([browser]))]);
        let v6 = serve_http(v6, vec![("/json/list", "200 OK", json!([steam]))]);
        assert_eq!(targets(port), vec![browser, steam]);
        v4.join().unwrap();
        v6.join().unwrap();
    }

    #[test]
    fn parses_ipv4_and_bracketed_ipv6_debugger_urls() {
        for host in ["127.0.0.1:8080", "[::1]:8080"] {
            let (uri, addr) = websocket_uri(&format!("ws://{host}/devtools/page/ABC")).unwrap();
            assert_eq!(uri.path(), "/devtools/page/ABC");
            assert_eq!(addr.to_string(), host);
        }
    }

    #[test]
    #[expect(
        clippy::result_large_err,
        reason = "tungstenite defines the handshake callback error type"
    )]
    fn websocket_handshake_uses_the_selected_address_and_host_header() {
        for ip in [
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST),
            Ipv6Addr::LOCALHOST.into(),
        ] {
            let listener = TcpListener::bind((ip, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let stream = accept(&listener);
                tungstenite::accept_hdr(
                    stream,
                    |request: &tungstenite::handshake::server::Request, response| {
                        assert_eq!(request.uri().path(), "/devtools/page/ABC");
                        assert_eq!(request.headers()["Host"], addr.to_string());
                        Ok(response)
                    },
                )
                .unwrap();
            });
            connect(&format!("ws://{addr}/devtools/page/ABC")).unwrap();
            server.join().unwrap();
        }
    }
}
