#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn demo_stdio_lists_reads_and_denies_writes() {
    let temp = std::env::temp_dir().join(format!(
        "kaleido-mcp-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kaleido"))
        .args(["mcp", "--demo"])
        .env("XDG_CONFIG_HOME", &temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    fn send(input: &mut impl Write, value: Value) {
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
    }
    fn receive(output: &mut impl BufRead) -> Value {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
    );
    assert!(receive(&mut output)["result"].is_object());
    send(
        &mut input,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    let tools = receive(&mut output);
    let tools = tools["result"]["tools"].as_array().unwrap();
    for name in [
        "kaleido_list_resources",
        "kaleido_patch_resource",
        "kaleido_apply_resource",
        "kaleido_restart_resource",
        "kaleido_cordon_node",
        "kaleido_uncordon_node",
        "kaleido_drain_node",
        "kaleido_get_pod_logs",
        "kaleido_can_i",
        "kaleido_get_node_usage",
        "kaleido_watch_resources",
        "kaleido_exec_pod",
        "kaleido_port_forward",
        "kaleido_run_shell",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name), "missing {name}");
    }
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kaleido_list_resources","arguments":{"cluster":"demo","kind":"Pod"}}}),
    );
    let result = receive(&mut output);
    assert_ne!(result["result"]["isError"], true);
    let items: Value = serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(!items["items"].as_array().unwrap().is_empty());
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"kaleido_delete_resource","arguments":{"cluster":"demo","kind":"Pod","namespace":"default","name":"test"}}}),
    );
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"kaleido_get_resource","arguments":{"cluster":"demo","kind":"Secret","namespace":"payments","name":"postgres-credentials"}}}),
    );
    let secret = receive(&mut output);
    let yaml = secret["result"]["content"][0]["text"].as_str().unwrap();
    let object: Value = serde_yaml_ng::from_str(yaml).unwrap();
    assert_eq!(object["data"]["value"], "[REDACTED]");
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"kaleido_list_resources","arguments":{"cluster":"demo","kind":"Pod","labels":"app=api-gateway"}}}),
    );
    let filtered = receive(&mut output);
    let filtered: Value = serde_json::from_str(filtered["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(!filtered["items"].as_array().unwrap().is_empty());
    assert!(
        filtered["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["name"].as_str().unwrap().starts_with("api-gateway"))
    );
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"kaleido_list_resources","arguments":{"cluster":"demo","kind":"Application.argoproj.io"}}}),
    );
    let applications = receive(&mut output);
    let applications: Value =
        serde_json::from_str(applications["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        applications["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|column| column == "Sync Status")
    );
    let policy_dir = temp.join("kaleido");
    std::fs::create_dir_all(&policy_dir).unwrap();
    std::fs::write(policy_dir.join("mcp.json"), json!({"version":1,"mode":"read_only","allowed_clusters":[],"namespaces":{},"disabled_tools":["kaleido_list_resources"],"reveal_secrets":false}).to_string()).unwrap();
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/list","params":{}}),
    );
    assert!(
        !receive(&mut output)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "kaleido_list_resources")
    );
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"kaleido_list_resources","arguments":{"cluster":"demo","kind":"Pod"}}}),
    );
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    use std::os::unix::fs::{PermissionsExt, symlink};
    let history = policy_dir.join("mcp-calls.jsonl");
    assert_eq!(std::fs::metadata(&history).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::remove_file(&history).unwrap();
    let victim = temp.join("victim");
    std::fs::write(&victim, "do not modify").unwrap();
    symlink(&victim, &history).unwrap();
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"kaleido_list_clusters","arguments":{}}}),
    );
    assert_ne!(receive(&mut output)["result"]["isError"], true);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "do not modify");
    drop(input);
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(temp).unwrap();
}

#[test]
fn shell_tool_runs_only_allowlisted_pipes() {
    let temp = std::env::temp_dir().join(format!(
        "kaleido-mcp-shell-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kaleido"))
        .args(["mcp", "--demo"])
        .env("XDG_CONFIG_HOME", &temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    fn send(input: &mut impl Write, value: Value) {
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
    }
    fn receive(output: &mut impl BufRead) -> Value {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn call(id: u64, command: &str, input: &mut impl Write) {
        send(
            input,
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"kaleido_run_shell","arguments":{"command":command}}}),
        );
    }
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
    );
    assert!(receive(&mut output)["result"].is_object());
    send(
        &mut input,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    // An empty allowlist denies everything.
    call(2, "echo hello", &mut input);
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    let policy = temp.join("kaleido");
    std::fs::create_dir_all(&policy).unwrap();
    std::fs::write(
        policy.join("mcp.json"),
        json!({"version":1,"mode":"read_only","allowed_clusters":[],"namespaces":{},"disabled_tools":[],"reveal_secrets":false,"shell_allowlist":["echo","grep"]}).to_string(),
    )
    .unwrap();
    call(3, "echo hello", &mut input);
    let result = receive(&mut output);
    assert_ne!(result["result"]["isError"], true);
    let value: Value = serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(value["exit_code"], 0);
    assert_eq!(value["stdout"], "hello\n");
    call(4, "echo hello | grep ell", &mut input);
    let piped: Value =
        serde_json::from_str(receive(&mut output)["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(piped["stdout"], "hello\n");
    // Unallowlisted segment, separators and other shell syntax stay denied.
    call(5, "echo hello | tr a-z A-Z", &mut input);
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    call(6, "echo hi; echo bye", &mut input);
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    call(7, "echo hi & echo bye", &mut input);
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    std::fs::write(
        policy.join("mcp.json"),
        json!({"version":1,"mode":"read_only","allowed_clusters":[],"namespaces":{},"disabled_tools":["kaleido_run_shell"],"reveal_secrets":false,"shell_allowlist":["echo"]}).to_string(),
    )
    .unwrap();
    call(8, "echo hello", &mut input);
    assert_eq!(receive(&mut output)["result"]["isError"], true);
    drop(input);
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(temp).unwrap();
}

#[test]
fn http_requires_token_and_rejects_web_origins_and_other_hosts() {
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    let temp = std::env::temp_dir().join(format!(
        "kaleido-http-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&temp).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kaleido"))
        .args(["mcp", "--demo", "--http"])
        .env("XDG_CONFIG_HOME", &temp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let path = temp.join("kaleido/mcp-http.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let info: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let url = info["url"].as_str().unwrap();
    let address = url.strip_prefix("http://").unwrap().split('/').next().unwrap();
    let token = info["token"].as_str().unwrap();
    let payload = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}).to_string();
    let request = |host: &str, authorization: &str, origin: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        write!(stream, "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: {authorization}\r\n{origin}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    };
    let bearer = format!("Bearer {token}");
    assert!(request(address, "Bearer invalid", "").contains("403"));
    assert!(request("example.invalid", &bearer, "").contains("403"));
    assert!(request(address, &bearer, "Origin: http://example.invalid\r\n").contains("403"));
    assert!(request(address, &bearer, "").contains("200"));
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_dir_all(temp).unwrap();
}
