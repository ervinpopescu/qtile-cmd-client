use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    path::PathBuf,
    process::{Command, Output},
    thread::JoinHandle,
};

fn with_mock_socket(response: &str) -> (PathBuf, JoinHandle<String>) {
    let dir = std::env::temp_dir().join(format!(
        "qticc-cli-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("test.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let reply = response.to_string();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut req = String::new();
        stream.read_to_string(&mut req).unwrap();
        stream.write_all(reply.as_bytes()).unwrap();
        req
    });
    (sock_path, handle)
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qticc"))
        .args(args)
        .output()
        .expect("failed to execute qticc binary")
}

#[test]
fn cli_null_and_value_and_json_output() {
    // Null result prints nothing and exits 0
    let (sock, handle) = with_mock_socket("[0, null]");
    let out = run_cli(&["cmd-obj", "-s", sock.to_str().unwrap(), "-f", "noop"]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // Non-null value matches Python json.dumps(..., indent=2)
    let (sock, handle) = with_mock_socket(r#"[0, {"ok": true, "n": [1, 2], "e": {}}]"#);
    let out = run_cli(&["cmd-obj", "-s", sock.to_str().unwrap(), "-f", "info"]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{\n  \"ok\": true,\n  \"n\": [\n    1,\n    2\n  ],\n  \"e\": {}\n}\n"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // --json outputs compact JSON
    let (sock, handle) = with_mock_socket(r#"[0, {"ok": true}]"#);
    let out = run_cli(&[
        "cmd-obj",
        "-s",
        sock.to_str().unwrap(),
        "-f",
        "info",
        "--json",
    ]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "{\"ok\":true}\n");
}

#[test]
fn cli_stdout_errors_and_exit_codes() {
    // No such command -> stdout, empty stderr, exit 1
    let (sock, handle) = with_mock_socket(r#"[1, "No such command"]"#);
    let out = run_cli(&["cmd-obj", "-s", sock.to_str().unwrap(), "-f", "bad_cmd"]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "error: Sorry no function  bad_cmd\n"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // Bad arguments (code 2) -> stdout, empty stderr, exit 1
    let (sock, handle) = with_mock_socket(r#"[2, "wrong args"]"#);
    let out = run_cli(&[
        "cmd-obj",
        "-s",
        sock.to_str().unwrap(),
        "-f",
        "call",
        "-a",
        "it's",
        "a\\b",
    ]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "error: Sorry cannot run function 'call' with arguments [\"it's\", 'a\\\\b']: wrong args\n"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // Missing selector -> stdout, empty stderr, exit 1
    let (sock, handle) = with_mock_socket(r#"[1, "missing"]"#);
    let out = run_cli(&["cmd-obj", "-s", sock.to_str().unwrap(), "-o", "bar"]);
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "['bar'] object needs a specified identifier e.g. '-o bar top'.\n"
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    // Nonexistent socket -> stderr, empty stdout, exit 1
    let out = run_cli(&[
        "cmd-obj",
        "-s",
        "/nonexistent/qticc-missing.sock",
        "-f",
        "status",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Error:"));

    // Invalid kwargs -> stderr, exit 1
    let out = run_cli(&["cmd-obj", "-f", "eval", "-k", "badpair"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a valid key=value pair"));

    // --info without -f -> clap error, exit 2
    let out = run_cli(&["cmd-obj", "--info"]);
    assert_eq!(out.status.code(), Some(2));
}
