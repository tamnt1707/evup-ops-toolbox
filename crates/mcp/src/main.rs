//! MCP server over stdio: coding agents read what Ops Toolbox reads, and change nothing.
mod tools;

use ops_app::{cloud::Cloud, Paths};
use rmcp::{transport::stdio, ServiceExt};

#[tokio::main]
async fn main() {
    // Agents get English, whatever the window is set to.
    ops_core::i18n::set_lang("en");
    let server = tools::Server::new(Cloud::default(), Paths::default_home());
    match server.serve(stdio()).await {
        Ok(running) => {
            let _ = running.waiting().await;
        }
        Err(e) => {
            eprintln!("ops-toolbox-mcp: {e}");
            std::process::exit(1);
        }
    }
}
