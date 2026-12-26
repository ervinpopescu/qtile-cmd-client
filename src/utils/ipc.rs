use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{bail, Context};
use serde_json::{json, Value};

/// Structured error returned by Qtile's IPC command server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QtileError {
    pub code: u64,
    pub message: String,
    formatted: String,
}

impl std::fmt::Display for QtileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.formatted)
    }
}

impl std::error::Error for QtileError {}

fn default_cache_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".cache"))
        .unwrap_or_else(|| PathBuf::from("~/.cache"))
}

/// Per-syscall read timeout used with `set_read_timeout`. Kept short so that
/// the manual read loop can poll the overall `READ_TOTAL_TIMEOUT` deadline.
const READ_SYSCALL_TIMEOUT: Duration = Duration::from_secs(1);

/// Overall deadline for reading the full response. Requests that produce large
/// responses (e.g. `eval`, `doc`) may need longer than the legacy 5-second cap.
const READ_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout applied to `write_all` so that a hung Qtile process cannot stall
/// `qticc` indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Discovers the Qtile socket file path by checking the following in order:
/// 1.  An explicitly provided display name.
/// 2.  `WAYLAND_DISPLAY` environment variable.
/// 3.  `DISPLAY` environment variable.
/// 4.  Default locations for Wayland (`wayland-0`) and X11 (`:0`).
pub(crate) fn find_sockfile(display: Option<String>) -> PathBuf {
    let xdg_cache_home = std::env::var("XDG_CACHE_HOME").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let x11_display = std::env::var("DISPLAY").ok();

    find_sockfile_with_env(display, xdg_cache_home, wayland_display, x11_display)
}

pub(crate) fn find_sockfile_with_env(
    display: Option<String>,
    xdg_cache_home: Option<String>,
    wayland_display: Option<String>,
    x11_display: Option<String>,
) -> PathBuf {
    let cache_dir = xdg_cache_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_cache_dir);
    let cache_dir = cache_dir.as_path();

    match display {
        Some(s) => cache_dir.join("qtile").join(format!("qtilesocket.{s}")),
        None => {
            if let Some(s) = wayland_display {
                return cache_dir.join("qtile").join(format!("qtilesocket.{s}"));
            }
            if let Some(s) = x11_display {
                return cache_dir.join("qtile").join(format!("qtilesocket.{s}"));
            }

            for default_display in ["wayland-0", ":0", ":99"] {
                let sockfile = cache_dir
                    .join("qtile")
                    .join(format!("qtilesocket.{default_display}"));
                if std::path::Path::exists(&sockfile) {
                    return sockfile;
                }
            }
            // Fallback to wayland-0 if nothing found
            cache_dir.join("qtile").join("qtilesocket.wayland-0")
        }
    }
}

/// Client for communicating with the Qtile IPC socket.
pub struct Client {
    stream: UnixStream,
}

impl Client {
    pub fn connect() -> anyhow::Result<Self> {
        Self::connect_with_path(None)
    }

    pub fn connect_with_path(path: Option<PathBuf>) -> anyhow::Result<Self> {
        let sockfile = path.unwrap_or_else(|| find_sockfile(None));
        let stream = UnixStream::connect(&sockfile)
            .with_context(|| format!("could not connect to socket: {sockfile:?}"))?;
        // Issue 4 / Issue 1: use named constants; set both read and write timeouts.
        // The read timeout is per-syscall; the manual read loop enforces the total deadline.
        stream
            .set_read_timeout(Some(READ_SYSCALL_TIMEOUT))
            .context("Could not set read timeout on the stream")?;
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .context("Could not set write timeout on the stream")?;
        Ok(Self { stream })
    }

    /// Send a message and get a response using a one-off connection.
    pub fn send_request(data: String) -> anyhow::Result<String> {
        Self::send_request_to(None, data)
    }

    /// Send a message to an explicit socket path (or the discovered default when `None`).
    pub fn send_request_to(path: Option<&Path>, data: String) -> anyhow::Result<String> {
        let mut client = Self::connect_with_path(path.map(Path::to_path_buf))?;
        client.stream.write_all(data.as_bytes())?;

        // Issue 2: ENOTCONN / BrokenPipe from shutdown means the server already closed
        // its end — the write was already received, so this is harmless. Only propagate
        // unexpected errors.
        match client.stream.shutdown(std::net::Shutdown::Write) {
            Ok(()) => {}
            Err(e)
                if e.kind() == io::ErrorKind::NotConnected
                    || e.kind() == io::ErrorKind::BrokenPipe =>
            {
                // Server closed first; the payload was already delivered.
            }
            Err(e) => return Err(e).context("Could not shutdown writing on the stream"),
        }

        // Issue 3 / Issue 6: use a manual read loop into Vec<u8> so that a per-syscall
        // WouldBlock/TimedOut does not discard buffered bytes, and so that non-UTF-8
        // responses produce a clear error instead of an opaque io::Error.
        let mut buf = [0u8; 4096];
        let mut raw: Vec<u8> = Vec::new();
        let deadline = Instant::now() + READ_TOTAL_TIMEOUT;
        loop {
            match client.stream.read(&mut buf) {
                Ok(0) => break, // EOF
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    if !raw.is_empty() {
                        // We have data and the timeout fired — treat as EOF.
                        break;
                    }
                    if Instant::now() >= deadline {
                        bail!("ipc: timed out waiting for response after {READ_TOTAL_TIMEOUT:?}");
                    }
                    // No data yet; keep waiting.
                }
                Err(e) => return Err(e).context("ipc: error reading response"),
            }
        }

        // Issue 6: explicit UTF-8 validation with a clear error message.
        String::from_utf8(raw).context("ipc: response is not valid UTF-8")
    }

    /// Legacy wrapper for backward compatibility.
    #[allow(dead_code)]
    pub fn send(data: String) -> anyhow::Result<String> {
        Self::send_request(data)
    }

    /// Validates and parses the Qtile IPC response.
    pub fn match_response(response: anyhow::Result<String>) -> anyhow::Result<Value> {
        let response = response?;
        let mut s: Value = serde_json::from_str(&response).context("ipc.Client: invalid JSON")?;

        // Handle enveloped message if present (new JSON IPC).
        // Issue 5: if message_type is present but not "reply", surface it explicitly
        // rather than falling through to the status/result extraction which will fail
        // with a confusing "missing 'status'" error.
        if let Value::Object(ref mut map) = s {
            if map.contains_key("message_type") {
                if map.get("message_type") == Some(&json!("reply")) {
                    if let Some(content) = map.remove("content") {
                        s = content;
                    }
                } else {
                    let msg_type = map
                        .get("message_type")
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    let content = map
                        .get("content")
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    bail!(
                        "ipc.Client: unexpected envelope message_type={msg_type} content={content}"
                    );
                }
            }
        }

        let s = Self::decode_qtile_tuples(s);
        match s {
            // Modern JSON response format
            Value::Object(map) => {
                // Qtile may return {"error": "..."} directly (e.g. "Session locked.")
                if let Some(Value::String(e)) = map.get("error") {
                    bail!("{e}");
                }

                let status = map
                    .get("status")
                    .context("ipc.Client: missing 'status' in reply content")?;
                let result = map
                    .get("result")
                    .or_else(|| map.get("data"))
                    .unwrap_or(&Value::Null);

                match status {
                    Value::Number(n) => {
                        let n = n.as_u64().context("ipc.Client: invalid status code")?;
                        match n {
                            0 => Ok(result.clone()),
                            n => Err(Self::error_from_result(result, n).into()),
                        }
                    }
                    _ => bail!("ipc.Client: status is not a number: {status:?}"),
                }
            }
            // Legacy tuple-based response format
            Value::Array(array) => {
                if array.is_empty() {
                    bail!("ipc.Client: received empty response array");
                }
                let status = &array[0];
                let result = if array.len() > 1 {
                    &array[1]
                } else {
                    &Value::Null
                };

                match status {
                    Value::Number(n) => {
                        let n = n.as_u64().context("ipc.Client: invalid status code")?;
                        match n {
                            0 => Ok(result.clone()),
                            n => Err(Self::error_from_result(result, n).into()),
                        }
                    }
                    _ => bail!("ipc.Client: status is not a number: {status:?}"),
                }
            }
            _ => bail!("ipc.Client: bad response by qtile!? (Unknown top-level: {s:?})"),
        }
    }

    fn error_from_result(result: &Value, code: u64) -> QtileError {
        let (message, formatted) = match result {
            Value::String(s) => (
                s.clone(),
                format!("ipc.Client: response_code = {code}:\n{s}"),
            ),
            Value::Array(arr) => {
                let msg = arr
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join("");
                (
                    msg.clone(),
                    format!("ipc.Client: response_code = {code}:\n{msg}"),
                )
            }
            Value::Object(map) => {
                if let Some(Value::String(e)) = map.get("error") {
                    (e.clone(), e.clone())
                } else {
                    let s = format!("{result:#}");
                    (
                        s.clone(),
                        format!("ipc.Client: response_code = {code}:\n{s}"),
                    )
                }
            }
            _ => {
                let s = format!("{result:?}");
                (
                    s.clone(),
                    format!("ipc.Client: response_code = {code}: {s}"),
                )
            }
        };
        QtileError {
            code,
            message,
            formatted,
        }
    }

    /// Recursively decode {"$tuple": [...]} into simple arrays.
    fn decode_qtile_tuples(val: Value) -> Value {
        match val {
            Value::Object(mut map) => {
                if map.len() == 1 && matches!(map.get("$tuple"), Some(Value::Array(_))) {
                    if let Some(Value::Array(arr)) = map.remove("$tuple") {
                        return Value::Array(
                            arr.into_iter().map(Self::decode_qtile_tuples).collect(),
                        );
                    }
                }
                Value::Object(
                    map.into_iter()
                        .map(|(k, v)| (k, Self::decode_qtile_tuples(v)))
                        .collect(),
                )
            }
            Value::Array(arr) => {
                Value::Array(arr.into_iter().map(Self::decode_qtile_tuples).collect())
            }
            _ => val,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_find_sockfile() {
        let cache = Some("/tmp/qtile-test-cache".to_string());

        let sock = find_sockfile_with_env(Some(":99".to_string()), cache.clone(), None, None);
        assert!(sock.to_str().unwrap().contains("qtilesocket.:99"));

        let sock_wl =
            find_sockfile_with_env(None, cache.clone(), Some("wayland-test".into()), None);
        assert!(sock_wl
            .to_str()
            .unwrap()
            .contains("qtilesocket.wayland-test"));

        let sock_x11 = find_sockfile_with_env(None, cache, None, Some(":1.0".into()));
        assert!(sock_x11.to_str().unwrap().contains("qtilesocket.:1.0"));

        let sock_default = find_sockfile_with_env(Some(":0".to_string()), None, None, None);
        assert!(sock_default
            .to_str()
            .unwrap()
            .ends_with(".cache/qtile/qtilesocket.:0"));

        let sock_empty_xdg =
            find_sockfile_with_env(Some(":0".to_string()), Some(String::new()), None, None);
        assert_eq!(sock_empty_xdg, sock_default);
    }

    #[test]
    fn test_match_response_new_json_ipc() {
        let payload = json!({
            "message_type": "reply",
            "content": {
                "status": 0,
                "result": {"version": "0.1.dev"}
            }
        });
        let response = serde_json::to_string(&payload).unwrap();
        let result = Client::match_response(Ok(response))
            .expect("Should parse new JSON IPC reply with 'result'");
        assert_eq!(result, json!({"version": "0.1.dev"}));
    }

    #[test]
    fn test_match_response_json_ipc_data() {
        let payload = json!({
            "message_type": "reply",
            "content": {
                "status": 0,
                "data": {"version": "0.1.dev"}
            }
        });
        let response = serde_json::to_string(&payload).unwrap();
        let result = Client::match_response(Ok(response))
            .expect("Should parse new JSON IPC reply with 'data'");
        assert_eq!(result, json!({"version": "0.1.dev"}));
    }

    #[test]
    fn test_match_response_legacy() {
        let response = "[0, {\"version\": \"0.1.dev\"}]".to_string();
        let result = Client::match_response(Ok(response)).expect("Should parse legacy IPC reply");
        assert_eq!(result, json!({"version": "0.1.dev"}));
    }

    #[test]
    fn test_match_response_flexible() {
        let legacy_response = "[0, \"ok\"]".to_string();
        let modern_response = json!({"status": 0, "result": "ok"}).to_string();
        assert_eq!(Client::match_response(Ok(legacy_response)).unwrap(), "ok");
        assert_eq!(Client::match_response(Ok(modern_response)).unwrap(), "ok");
    }

    #[test]
    fn test_match_response_errors() {
        assert!(Client::match_response(Ok("{invalid".into())).is_err());
        assert!(Client::match_response(Ok("[]".into())).is_err());

        let missing_status = json!({"result": "ok"}).to_string();
        assert!(Client::match_response(Ok(missing_status)).is_err());

        let bad_status = json!({"status": "error", "result": "ok"}).to_string();
        assert!(Client::match_response(Ok(bad_status)).is_err());

        let err_resp = json!({"status": 1, "result": "some error"}).to_string();
        let res = Client::match_response(Ok(err_resp));
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("some error"));

        let weird_err = json!({"status": 1, "result": 123}).to_string();
        assert!(Client::match_response(Ok(weird_err)).is_err());

        // Qtile "Session locked." style: plain {"error": "..."} object
        let locked = json!({"error": "Session locked."}).to_string();
        let res = Client::match_response(Ok(locked));
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("Session locked."));

        // Legacy array where result is {"error": "..."}
        let locked_legacy = json!([1, {"error": "Session locked."}]).to_string();
        let res = Client::match_response(Ok(locked_legacy));
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("Session locked."));

        // Array result joins strings and stringified items
        let arr_err = json!([1, ["err: ", 42, " detail"]]).to_string();
        let err = Client::match_response(Ok(arr_err)).unwrap_err();
        let qerr = err.downcast_ref::<QtileError>().unwrap();
        assert_eq!(qerr.code, 1);
        assert_eq!(qerr.message, "err: 42 detail");
        assert_eq!(
            qerr.to_string(),
            "ipc.Client: response_code = 1:\nerr: 42 detail"
        );

        // Object result without string "error" field formats as pretty JSON
        let obj_err = json!([2, {"detail": "bad"}]).to_string();
        let err = Client::match_response(Ok(obj_err)).unwrap_err();
        let qerr = err.downcast_ref::<QtileError>().unwrap();
        assert_eq!(qerr.code, 2);
        assert!(qerr.message.contains("\"detail\": \"bad\""));
        assert!(qerr
            .to_string()
            .starts_with("ipc.Client: response_code = 2:\n"));
    }

    #[test]
    fn test_send_request_to_round_trip() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!(
            "qticc-ipc-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("test.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = String::new();
            stream.read_to_string(&mut req).unwrap();
            stream.write_all(br#"[0, "pong"]"#).unwrap();
            req
        });

        let resp =
            Client::send_request_to(Some(&sock_path), "[[],\"ping\",[],{},true]".into()).unwrap();
        let received = handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(received, "[[],\"ping\",[],{},true]");
        assert_eq!(resp, r#"[0, "pong"]"#);
    }

    #[test]
    fn test_decode_qtile_tuples() {
        let input = json!({
            "a": {"$tuple": [1, 2]},
            "b": [3, {"$tuple": [4, 5]}]
        });
        let expected = json!({
            "a": [1, 2],
            "b": [3, [4, 5]]
        });
        assert_eq!(Client::decode_qtile_tuples(input), expected);
    }

    #[test]
    fn test_decode_qtile_tuples_complex() {
        let input = json!({
            "a": {"$tuple": [{"$tuple": [1, 2]}, 3]},
            "b": [{"$tuple": [4, 5]}, {"c": {"$tuple": [6]}}]
        });
        let expected = json!({
            "a": [[1, 2], 3],
            "b": [[4, 5], {"c": [6]}]
        });
        assert_eq!(Client::decode_qtile_tuples(input), expected);
    }

    #[test]
    fn test_send_request_fail() {
        let path = Some(PathBuf::from("/nonexistent/path/qtile/qtilesocket.:0"));
        assert!(Client::connect_with_path(path).is_err());
    }

    #[test]
    #[ignore = "requires live Qtile socket"]
    fn test_client_connect_success() {
        assert!(Client::connect().is_ok());
    }

    #[test]
    fn test_client_connect_fail() {
        let path = Some(PathBuf::from("/nonexistent/path/qtile/qtilesocket.:0"));
        assert!(Client::connect_with_path(path).is_err());
    }
}
