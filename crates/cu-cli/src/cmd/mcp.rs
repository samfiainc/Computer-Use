//! `mcp`: serve the Model Context Protocol through cu-mcp.

use std::net::SocketAddr;

use cu_core::{Error, Result};
use cu_mcp::{Config, HttpConfig, Server};
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

pub fn mcp(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let backend = ctx.backend()?;
    let server = Server::new(backend, Config::from_env());
    if p.has("tools") {
        let names = server.tool_names();
        return Ok(Out::new(json!({ "tools": names }), names.join("\n")));
    }
    if p.has("http") || p.get("addr").is_some() {
        let mut http = HttpConfig::default();
        if let Some(addr) = p.get("addr") {
            http.addr = addr
                .parse::<SocketAddr>()
                .map_err(|_| Error::InvalidArgument(format!("--addr: {addr:?} is not HOST:PORT")))?;
        }
        http.bearer_token = p.get("token").map(str::to_string).or_else(|| std::env::var("CU_MCP_TOKEN").ok());
        let handle = server.serve_http(http)?;
        let url = handle.url("/mcp");
        eprintln!("cu mcp listening on {url}");
        handle.join();
        ctx.output_done = true;
        return Ok(Out::new(json!({ "url": url }), ""));
    }
    server.serve_stdio()?;
    // stdout belonged to the protocol; print nothing after it.
    ctx.output_done = true;
    Ok(Out::empty())
}
