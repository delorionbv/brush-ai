//! End-to-end tests for the `--features ai-shell` integration against a local HTTP/SSE stub.

#![cfg(all(unix, feature = "ai-shell"))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tempfile::TempDir;

struct StubServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StubServer {
    fn start() -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = handle_connection(&mut stream);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_connection(stream: &mut TcpStream) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(headers_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..headers_end]);
            let content_len = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if buf.len() >= headers_end + 4 + content_len {
                break;
            }
        }
    }

    let req = String::from_utf8_lossy(&buf);
    let first_line = req.lines().next().unwrap_or("");
    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

    if first_line.starts_with("GET /v1/models") {
        let payload = r#"{"object":"list","data":[{"id":"stub-model","owned_by":"local"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(resp.as_bytes())?;
    } else if first_line.starts_with("POST /v1/chat/completions") {
        let is_stream = body.contains(r#""stream":true"#);
        if is_stream && body.contains("summarize demo.txt") && !body.contains("TOOL_SECRET_MARKER")
        {
            let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"demo.txt\\\"}\"}}]},\"finish_reason\":null}]}\n\n\
                 data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                 data: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            stream.write_all(resp.as_bytes())?;
            return stream.flush();
        }

        let reply_text = if body.contains(r"<stdin_data>\nhello\n</stdin_data>") {
            "HELLO"
        } else if body.contains("setup") {
            "Setup prompt treated literally."
        } else if body.contains("TOOL_SECRET_MARKER") {
            "Read demo.txt containing TOOL_SECRET_MARKER."
        } else {
            "stub-ok"
        };

        if is_stream {
            let sse = format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{reply_text}\"}},\"finish_reason\":null}}]}}\n\n\
                 data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                 data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            stream.write_all(resp.as_bytes())?;
        } else {
            let payload = format!(
                "{{\"id\":\"chatcmpl-1\",\"choices\":[{{\"index\":0,\"message\":{{\"role\":\"assistant\",\"content\":\"{reply_text}\"}},\"finish_reason\":\"stop\"}}]}}"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            stream.write_all(resp.as_bytes())?;
        }
    } else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }

    stream.flush()
}

fn write_test_config(xdg_dir: &Path, base_url: &str) -> anyhow::Result<()> {
    let brush_dir = xdg_dir.join("brush");
    std::fs::create_dir_all(&brush_dir)?;
    let toml = format!(
        "schema_version = 1\ndefault_profile = \"local\"\n\n[profiles.local]\nbase_url = \"{base_url}\"\nmodel = \"stub-model\"\ncredential = {{ kind = \"none\" }}\n"
    );
    std::fs::write(brush_dir.join("ai.toml"), toml)?;
    Ok(())
}

#[test]
fn pipe_filter_non_streaming_and_streaming_against_local_stub() -> anyhow::Result<()> {
    let server = StubServer::start()?;
    let xdg = TempDir::new()?;
    write_test_config(xdg.path(), &server.base_url())?;
    let bin = assert_cmd::cargo::cargo_bin!("brush");

    let out = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--no-config",
            "--norc",
            "--noprofile",
            "-c",
            "printf 'hello' | ai 'uppercase'",
        ])
        .output()?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "HELLO");

    let out_stream = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--no-config",
            "--norc",
            "--noprofile",
            "-c",
            "printf 'hello' | ai --stream 'uppercase'",
        ])
        .output()?;
    assert_eq!(
        out_stream.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_stream.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out_stream.stdout), "HELLO");

    let out_literal = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args(["--no-config", "--norc", "--noprofile", "-c", "ai -- setup"])
        .output()?;
    assert_eq!(
        out_literal.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_literal.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_literal.stdout),
        "Setup prompt treated literally."
    );

    Ok(())
}

#[test]
fn subshell_mutation_and_no_ai_and_unconfigured_pipe_are_rejected() -> anyhow::Result<()> {
    let xdg = TempDir::new()?;
    let bin = assert_cmd::cargo::cargo_bin!("brush");

    let subshell_mut = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--no-config",
            "--norc",
            "--noprofile",
            "-c",
            "echo hi | ai mode ai",
        ])
        .output()?;
    assert_eq!(subshell_mut.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&subshell_mut.stderr).contains("subshell"));

    let no_ai = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--no-ai",
            "--no-config",
            "--norc",
            "--noprofile",
            "-c",
            "type ai",
        ])
        .output()?;
    assert_ne!(no_ai.status.code(), Some(0));

    let unconfigured = std::process::Command::new(bin)
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--no-config",
            "--norc",
            "--noprofile",
            "-c",
            "printf 'data' | ai 'explain'",
        ])
        .output()?;
    assert_eq!(unconfigured.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&unconfigured.stderr).is_empty());

    Ok(())
}

#[test]
fn interactive_ai_mode_slash_commands_shell_escape_and_agent_tool_call() -> anyhow::Result<()> {
    let server = StubServer::start()?;
    let xdg = TempDir::new()?;
    let workdir = TempDir::new()?;
    write_test_config(xdg.path(), &server.base_url())?;
    std::fs::write(
        workdir.path().join("demo.txt"),
        "contents: TOOL_SECRET_MARKER\n",
    )?;

    let bin = assert_cmd::cargo::cargo_bin!("brush");
    let mut child = std::process::Command::new(bin)
        .current_dir(workdir.path())
        .env("XDG_CONFIG_HOME", xdg.path())
        .args([
            "--ai",
            "--input-backend",
            "minimal",
            "-s",
            "--no-config",
            "--norc",
            "--noprofile",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "/status")?;
        writeln!(stdin, "summarize demo.txt")?;
        writeln!(stdin, "!echo FROM_SHELL_ESCAPE")?;
        writeln!(stdin, "/shell")?;
        writeln!(stdin, "echo BACK_IN_SHELL")?;
    }

    let output = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(stdout.contains("profile: local"), "stdout: {stdout}");
    assert!(
        stdout.contains("Read demo.txt containing TOOL_SECRET_MARKER."),
        "stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(stdout.contains("FROM_SHELL_ESCAPE"), "stdout: {stdout}");
    assert!(stdout.contains("BACK_IN_SHELL"), "stdout: {stdout}");

    Ok(())
}
