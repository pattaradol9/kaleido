//! Bounded, private audit records shared by concurrent MCP server processes.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};

use anyhow::{Context, Result};
use fs2::FileExt;
use serde::Serialize;

use crate::settings::Settings;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Serialize)]
pub struct Record<'a> {
    pub time: String,
    pub tool: &'a str,
    pub cluster: Option<&'a str>,
    pub success: bool,
    pub duration_ms: u128,
}

pub fn append(record: &Record<'_>) -> Result<()> {
    let dir = Settings::dir();
    std::fs::create_dir_all(&dir)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let path = dir.join("mcp-calls.jsonl");
    let mut file = options
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock_exclusive()?;
    anyhow::ensure!(file.metadata()?.is_file(), "MCP history is not a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        anyhow::ensure!(file.metadata()?.nlink() == 1, "MCP history has multiple hard links");
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let line = serde_json::to_vec(record)?;
    anyhow::ensure!((line.len() as u64) < MAX_BYTES, "MCP history record exceeds size limit");
    if file.metadata()?.len().saturating_add(line.len() as u64 + 1) > MAX_BYTES {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&line)?;
    file.write_all(b"\n")?;
    file.flush()?;
    FileExt::unlock(&file)?;
    Ok(())
}

/// The newest audit records, in reverse chronological order.
pub fn recent(limit: usize) -> Result<Vec<serde_json::Value>> {
    let path = Settings::dir().join("mcp-calls.jsonl");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("opening {}", path.display())),
    };
    anyhow::ensure!(file.metadata()?.is_file(), "MCP history is not a regular file");
    FileExt::lock_shared(&file)?;
    let mut records = std::collections::VecDeque::new();
    for line in BufReader::new(&file).lines() {
        let line = line?;
        if let Ok(record) = serde_json::from_str(&line) {
            if records.len() == limit && limit > 0 {
                records.pop_front();
            }
            if limit > 0 {
                records.push_back(record);
            }
        }
    }
    FileExt::unlock(&file)?;
    Ok(records.into_iter().rev().collect())
}
