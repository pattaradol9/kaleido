//! MCP server and access policy.

pub mod bridge;
pub mod history;
mod http;
pub mod install;
pub mod policy;
mod shell;
mod server;

use anyhow::{Result, bail};
use rmcp::{ServiceExt, transport::stdio};

pub async fn run(args: impl IntoIterator<Item = String>) -> Result<()> {
    let mut demo = false;
    let mut http = false;
    for arg in args {
        match arg.as_str() {
            "--demo" => demo = true,
            "--http" => http = true,
            _ => bail!("unknown MCP option: {arg}"),
        }
    }
    if http {
        return http::serve(demo).await;
    }
    server::Server::new(demo).serve(stdio()).await?.waiting().await?;
    Ok(())
}
