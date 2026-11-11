//! Install the local MCP server into an agent's user configuration without overwriting entries.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Claude,
    Cursor,
    Vscode,
    Codex,
    Windsurf,
    Gemini,
    Qwen,
    Copilot,
    Kiro,
    Junie,
    LmStudio,
    Zed,
    Kilo,
    OpenCode,
    Continue,
    Cline,
    Roo,
    Antigravity,
    ClaudeDesktop,
    OpenCodeV1,
}

impl Client {
    pub const ALL: &'static [Self] = &[
        Self::Claude,
        Self::Cursor,
        Self::Vscode,
        Self::Codex,
        Self::Windsurf,
        Self::Gemini,
        Self::Qwen,
        Self::Copilot,
        Self::Kiro,
        Self::Junie,
        Self::LmStudio,
        Self::Zed,
        Self::Kilo,
        Self::OpenCode,
        Self::Continue,
        Self::Cline,
        Self::Roo,
        Self::Antigravity,
        Self::ClaudeDesktop,
        Self::OpenCodeV1,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Cursor => "Cursor",
            Self::Vscode => "VS Code",
            Self::Codex => "Codex",
            Self::Windsurf => "Windsurf",
            Self::Gemini => "Gemini CLI",
            Self::Qwen => "Qwen Code",
            Self::Copilot => "GitHub Copilot CLI",
            Self::Kiro => "Kiro",
            Self::Junie => "JetBrains Junie",
            Self::LmStudio => "LM Studio",
            Self::Zed => "Zed",
            Self::Kilo => "Kilo Code",
            Self::OpenCode => "OpenCode v2",
            Self::Continue => "Continue",
            Self::Cline => "Cline",
            Self::Roo => "Roo Code",
            Self::Antigravity => "Google Antigravity",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::OpenCodeV1 => "OpenCode v1",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Claude => "User configuration via Claude CLI",
            Self::Vscode => "VS Code default user profile",
            Self::Codex => "Codex user config.toml",
            Self::OpenCode => "OpenCode v2 user configuration",
            Self::OpenCodeV1 => "OpenCode v1 user configuration",
            Self::ClaudeDesktop => "Claude Desktop local MCP settings",
            Self::Continue => "Add JSON to workspace .continue/mcpServers/",
            Self::Cline | Self::Roo => "Add in the extension's MCP settings",
            _ => "User MCP configuration",
        }
    }

    pub fn can_install(self) -> bool {
        !matches!(self, Self::Continue | Self::Cline | Self::Roo)
    }

    pub fn configuration(self, binary: &str) -> String {
        if self == Self::Codex {
            let quoted = serde_json::to_string(binary).expect("string is serializable");
            return format!("[mcp_servers.kaleido]\ncommand = {quoted}\nargs = [\"mcp\"]\n");
        }
        serde_json::to_string_pretty(&self.json_configuration(binary)).expect("JSON value is serializable")
    }

    fn json_configuration(self, binary: &str) -> Value {
        let entry = match self {
            Self::Vscode => json!({"type":"stdio", "command":binary, "args":["mcp"]}),
            Self::Copilot => json!({"type":"local", "command":binary, "args":["mcp"], "tools":["*"]}),
            Self::Kilo | Self::OpenCode | Self::OpenCodeV1 => json!({"type":"local", "command":[binary,"mcp"]}),
            _ => json!({"command":binary, "args":["mcp"]}),
        };
        match self {
            Self::Vscode => json!({"servers":{"kaleido":entry}}),
            Self::Zed => json!({"context_servers":{"kaleido":entry}}),
            Self::Kilo | Self::OpenCodeV1 => json!({"mcp":{"kaleido":entry}}),
            Self::OpenCode => json!({"mcp":{"servers":{"kaleido":entry}}}),
            _ => json!({"mcpServers":{"kaleido":entry}}),
        }
    }

    fn json_key(self) -> &'static str {
        match self {
            Self::Vscode => "servers",
            Self::Zed => "context_servers",
            Self::Kilo | Self::OpenCodeV1 | Self::OpenCode => "mcp",
            _ => "mcpServers",
        }
    }
}

pub async fn install(client: Client, binary: String) -> Result<String> {
    if matches!(client, Client::Claude) {
        let output = tokio::process::Command::new("claude")
            .args(["mcp", "get", "kaleido"])
            .kill_on_drop(true)
            .output();
        let existing = tokio::time::timeout(std::time::Duration::from_secs(15), output)
            .await
            .context("Claude CLI timed out")?
            .context("Claude CLI not found; install Claude Code first")?;
        if existing.status.success() {
            bail!("Claude Code already has a kaleido server; remove it with Claude Code before installing");
        }
        let output = tokio::process::Command::new("claude")
            .args([
                "mcp",
                "add",
                "--scope",
                "user",
                "--transport",
                "stdio",
                "kaleido",
                "--",
                &binary,
                "mcp",
            ])
            .kill_on_drop(true)
            .output();
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), output)
            .await
            .context("Claude CLI timed out")??;
        if !result.status.success() {
            bail!(
                "Claude Code rejected installation: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return Ok("Installed for Claude Code".into());
    }
    tokio::task::spawn_blocking(move || install_file(client, &binary)).await?
}

fn install_file(client: Client, binary: &str) -> Result<String> {
    let home = dirs::home_dir().context("home directory unavailable")?;
    let path = match client {
        Client::Cursor => home.join(".cursor/mcp.json"),
        Client::Windsurf => home.join(".codeium/windsurf/mcp_config.json"),
        Client::Vscode => dirs::config_dir()
            .context("configuration directory unavailable")?
            .join("Code/User/mcp.json"),
        Client::Codex => std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"))
            .join("config.toml"),
        Client::Gemini => home.join(".gemini/settings.json"),
        Client::Antigravity => home.join(".gemini/config/mcp_config.json"),
        Client::ClaudeDesktop => dirs::config_dir()
            .context("configuration directory unavailable")?
            .join("Claude/claude_desktop_config.json"),
        Client::OpenCode | Client::OpenCodeV1 => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("opencode");
            let json = base.join("opencode.json");
            let jsonc = base.join("opencode.jsonc");
            if json.exists() && jsonc.exists() {
                bail!("both OpenCode global configuration files exist; configure manually");
            }
            if jsonc.exists() { jsonc } else { json }
        }
        Client::Qwen => home.join(".qwen/settings.json"),
        Client::Copilot => std::env::var_os("COPILOT_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".copilot"))
            .join("mcp-config.json"),
        Client::Kiro => home.join(".kiro/settings/mcp.json"),
        Client::Junie => home.join(".junie/mcp/mcp.json"),
        Client::LmStudio => home.join(".lmstudio/mcp.json"),
        Client::Zed => {
            let base = if cfg!(target_os = "linux") {
                dirs::config_dir().context("configuration directory unavailable")?
            } else {
                home.join(".config")
            };
            base.join("zed/settings.json")
        }
        Client::Kilo => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("kilo");
            let candidates = [
                base.join("kilo.jsonc"),
                base.join("kilo.json"),
                base.join("config.json"),
            ];
            candidates
                .iter()
                .find(|path| path.exists())
                .cloned()
                .unwrap_or_else(|| base.join("kilo.json"))
        }
        Client::Continue | Client::Cline | Client::Roo => {
            bail!("this client requires manual configuration")
        }
        Client::Claude => unreachable!(),
    };
    install_at(client, binary, &path)?;
    Ok(format!("Installed for {}: {}", client.name(), path.display()))
}

fn install_at(client: Client, binary: &str, path: &Path) -> Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("configuration is a symbolic link; configure it manually");
    }
    let previous = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if previous.as_ref().is_some_and(|b| b.len() > 2_000_000) {
        bail!("configuration is too large");
    }
    let contents =
        std::str::from_utf8(previous.as_deref().unwrap_or_default()).context("configuration is not UTF-8")?;
    let bytes = if matches!(client, Client::Codex) {
        let mut doc = contents
            .parse::<toml_edit::DocumentMut>()
            .context("cannot parse existing Codex configuration")?;
        if doc.get("mcp_servers").and_then(|v| v.get("kaleido")).is_some() {
            bail!("a kaleido server already exists; remove it manually first");
        }
        if !doc.contains_key("mcp_servers") {
            doc["mcp_servers"] = toml_edit::table();
        }
        let servers = doc["mcp_servers"]
            .as_table_mut()
            .context("mcp_servers is not a table")?;
        let mut server = toml_edit::Table::new();
        server.insert("command", toml_edit::value(binary));
        let mut args = toml_edit::Array::new();
        args.push("mcp");
        server.insert("args", toml_edit::value(args));
        servers.insert("kaleido", toml_edit::Item::Table(server));
        doc.to_string().into_bytes()
    } else {
        let mut doc: Value = if contents.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(contents)
                .context("cannot parse existing JSON configuration (comments are not supported)")?
        };
        let root = doc.as_object_mut().context("configuration must be an object")?;
        let key = client.json_key();
        let root_servers = root
            .entry(key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("server list must be an object")?;
        let config = client.json_configuration(binary);
        let (servers, entry) = if client == Client::OpenCode {
            if root_servers.iter().any(|(name, value)| {
                name != "servers"
                    && value
                        .as_object()
                        .is_some_and(|object| object.contains_key("type") && object.contains_key("command"))
            }) {
                bail!("OpenCode v1 servers exist in this configuration; migrate it to v2 first");
            }
            let servers = root_servers
                .entry("servers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("OpenCode mcp.servers must be an object")?;
            if servers.contains_key("type") || servers.contains_key("command") {
                bail!("OpenCode v1 server named servers conflicts with the v2 layout");
            }
            (servers, config["mcp"]["servers"]["kaleido"].clone())
        } else {
            if client == Client::OpenCodeV1
                && root_servers
                    .get("servers")
                    .is_some_and(|value| value.is_object() && value.get("type").is_none())
            {
                bail!("OpenCode v2 servers exist in this configuration; use OpenCode v2");
            }
            (root_servers, config[key]["kaleido"].clone())
        };
        if servers.contains_key("kaleido") {
            bail!("a kaleido server already exists; remove it manually first");
        }
        servers.insert("kaleido".into(), entry);
        serde_json::to_vec_pretty(&doc)?
    };
    std::fs::create_dir_all(path.parent().context("configuration has no parent directory")?)?;
    let current = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if current != previous {
        bail!("configuration changed during installation; retry");
    }
    crate::catalog::write_private(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_client_configurations_match_written_entries() {
        for &client in Client::ALL {
            if !client.can_install() || matches!(client, Client::Claude | Client::Codex) {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, r#"{"unrelated":{"keep":true}}"#).unwrap();
            install_at(client, "/path with spaces/kaleido", &path).unwrap();
            let actual: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let copied: Value = serde_json::from_str(&client.configuration("/path with spaces/kaleido")).unwrap();
            let pointer = if client == Client::OpenCode {
                "/mcp/servers/kaleido".into()
            } else {
                format!("/{}/kaleido", client.json_key())
            };
            assert_eq!(actual.pointer(&pointer), copied.pointer(&pointer), "{}", client.name());
            assert_eq!(actual["unrelated"]["keep"], true);
            assert!(install_at(client, "/other", &path).is_err());
        }
    }

    #[test]
    fn opencode_versions_never_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        install_at(Client::OpenCodeV1, "/bin/first", &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(install_at(Client::OpenCode, "/bin/second", &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(&path).unwrap();
        install_at(Client::OpenCode, "/bin/first", &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(install_at(Client::OpenCodeV1, "/bin/second", &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn distinct_client_schemas_use_the_documented_shape() {
        let cmd = "/path with spaces/kaleido";
        let parse = |client: Client| serde_json::from_str::<Value>(&client.configuration(cmd)).unwrap();
        assert_eq!(parse(Client::Copilot)["mcpServers"]["kaleido"]["tools"], json!(["*"]));
        assert_eq!(parse(Client::Zed)["context_servers"]["kaleido"]["args"], json!(["mcp"]));
        assert_eq!(parse(Client::Kilo)["mcp"]["kaleido"]["command"], json!([cmd, "mcp"]));
        assert_eq!(
            parse(Client::OpenCode)["mcp"]["servers"]["kaleido"]["command"],
            json!([cmd, "mcp"])
        );
        assert_eq!(
            parse(Client::OpenCodeV1)["mcp"]["kaleido"]["command"],
            json!([cmd, "mcp"])
        );
        assert!(Client::OpenCode.can_install());
        assert!(!Client::Continue.can_install());
    }

    #[test]
    fn preserves_other_servers_and_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers":{"other":{"command":"other"}}}"#).unwrap();
        install_at(Client::Cursor, "/bin/kaleido", &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let value: Value = serde_json::from_slice(&before).unwrap();
        assert_eq!(value["mcpServers"]["other"]["command"], "other");
        assert_eq!(value["mcpServers"]["kaleido"]["args"][0], "mcp");
        assert!(install_at(Client::Cursor, "/other", &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    #[test]
    fn invalid_configuration_is_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, b"{ invalid").unwrap();
        assert!(install_at(Client::Cursor, "/bin/kaleido", &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ invalid");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.json");
        let path = dir.path().join("mcp.json");
        std::fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(install_at(Client::Cursor, "/bin/kaleido", &path).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"{}");
    }

    #[test]
    fn preserves_toml_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# keep\nmodel = \"test\"\n").unwrap();
        install_at(Client::Codex, "/bin/kaleido", &path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("# keep"));
        assert!(text.contains("[mcp_servers.kaleido]"));
    }
}
