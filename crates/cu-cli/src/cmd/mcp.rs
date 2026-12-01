//! `mcp`: serve the Model Context Protocol through cu-mcp, and `mcp config CLIENT`.

use std::net::SocketAddr;

use cu_core::{Error, Result};
use cu_mcp::{Config, HttpConfig, Server};
use cu_osworld::linux_keys::LinuxKeyReader;
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

/// Serving flags that map onto a `CU_MCP_*` variable: `(flag, variable, is a switch)`.
const FLAG_VARS: &[(&str, &str, bool)] = &[
    ("profile", "CU_MCP_PROFILE", false),
    ("observe", "CU_MCP_OBSERVE", false),
    ("settle-ms", "CU_MCP_SETTLE_MS", false),
    ("read-only", "CU_MCP_READ_ONLY", true),
    ("allow", "CU_MCP_ALLOW", false),
    ("deny", "CU_MCP_DENY", false),
    ("max-dim", "CU_MCP_MAX_DIMENSION", false),
    ("image-format", "CU_MCP_IMAGE_FORMAT", false),
    ("coordinates", "CU_MCP_COORDINATES", false),
];

/// Reject values cu-mcp would silently ignore (its environment parser is lenient).
fn validate(p: &Parsed) -> Result<()> {
    let one_of = |flag: &str, allowed: &[&str]| match p.get(flag) {
        Some(v) if !allowed.contains(&v) => {
            Err(Error::InvalidArgument(format!("--{flag}: {v:?} is not one of {}", allowed.join(", "))))
        }
        _ => Ok(()),
    };
    one_of("profile", &["granular", "minimal", "computer", "both"])?;
    one_of("observe", &["none", "tree", "diff", "screenshot"])?;
    one_of("image-format", &["jpeg", "jpg", "png"])?;
    one_of("coordinates", &["screenshot", "points"])?;
    p.num::<u32>("settle-ms")?;
    if p.num::<u32>("max-dim")? == Some(0) {
        return Err(Error::InvalidArgument("--max-dim must be positive".into()));
    }
    Ok(())
}

/// The server configuration: defaults, then `CU_MCP_*`, then flags.
fn config(p: &Parsed) -> Result<Config> {
    validate(p)?;
    Ok(Config::default().with_vars(|key| {
        let flag = FLAG_VARS.iter().find(|(_, var, _)| *var == key);
        match flag {
            Some((flag, _, true)) if p.has(flag) => Some("1".to_string()),
            Some((flag, _, false)) if p.get(flag).is_some() => p.get(flag).map(str::to_string),
            _ => std::env::var(key).ok(),
        }
    }))
}

fn http_config(p: &Parsed) -> Result<HttpConfig> {
    let mut http = HttpConfig::default();
    if let Some(addr) = p.get("addr") {
        http.addr = addr
            .parse::<SocketAddr>()
            .map_err(|_| Error::InvalidArgument(format!("--addr: {addr:?} is not HOST:PORT")))?;
    }
    http.bearer_token = p
        .get("token")
        .map(str::to_string)
        .or_else(|| std::env::var("CU_MCP_TOKEN").ok())
        .filter(|t| !t.is_empty());
    http.allow_remote = p.has("allow-remote");
    http.allowed_origins.extend(p.all("allowed-origin").into_iter().map(str::to_string));
    http.allowed_hosts.extend(p.all("allowed-host").into_iter().map(str::to_string));
    // Say what is wrong in terms of the flags before cu-mcp refuses in terms of its fields.
    if !http.addr.ip().is_loopback() {
        if !http.allow_remote {
            return Err(Error::InvalidArgument(format!(
                "--addr {} is not a loopback address: this server controls the machine, so binding it \
                 needs --allow-remote and a --token of 16+ characters",
                http.addr
            )));
        }
        if http.bearer_token.as_deref().is_none_or(|t| t.len() < 16) {
            return Err(Error::InvalidArgument(
                "--allow-remote needs --token (or CU_MCP_TOKEN) of 16+ characters".into(),
            ));
        }
    }
    Ok(http)
}

pub fn mcp(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    match p.pos.first().map(String::as_str) {
        None => {}
        Some("config") => return client_config(ctx, p),
        Some(other) => {
            return Err(Error::InvalidArgument(format!(
                "unknown mcp action {other:?} (try `cu mcp` or `cu mcp config CLIENT`)"
            )))
        }
    }
    let config = config(p)?;
    let http = if p.has("http") || p.get("addr").is_some() { Some(http_config(p)?) } else { None };
    let backend = ctx.backend()?;
    let server = Server::new(backend, config);
    if p.has("tools") {
        let names = server.tool_names();
        return Ok(Out::new(json!({ "tools": names }), names.join("\n")));
    }
    if let Some(http) = http {
        let handle = server.serve_http(http)?;
        let url = handle.url("/mcp");
        eprintln!("cu mcp listening on {url}");
        handle.join();
        ctx.output_done = true;
        return Ok(Out::new(json!({ "url": url }), ""));
    }
    if ctx.g.osworld_url.is_some() {
        // Keep remote Linux key names aligned with the dedicated cu-osworld MCP server.
        server.serve_io(LinuxKeyReader::new(std::io::stdin().lock()), std::io::stdout())?;
    } else {
        server.serve_stdio()?;
    }
    // stdout belonged to the protocol; print nothing after it.
    ctx.output_done = true;
    Ok(Out::empty())
}

/// How a client is told about the server.
struct Launch {
    name: String,
    command: String,
    args: Vec<String>,
    /// `Some` for `--http`: the URL and the optional bearer token.
    http: Option<(String, Option<String>)>,
}

/// `canonicalize` on Windows returns verbatim paths (`\\?\C:\...`, `\\?\UNC\server\...`),
/// which many MCP clients and shells mishandle; the ordinary spelling names the same file.
fn plain_path(path: std::path::PathBuf) -> std::path::PathBuf {
    let Some(text) = path.to_str() else { return path };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}").into();
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => path,
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-=:,+@".contains(&b)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn toml_string(s: &str) -> String {
    // A JSON string is a valid TOML basic string for everything we emit.
    Value::String(s.to_string()).to_string()
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// One client's configuration: `(file, snippet, command line, what was verified)`.
fn snippet(client: &str, l: &Launch) -> Result<(String, String, Option<String>, &'static str)> {
    let stdio = json!({ "command": l.command, "args": l.args });
    let bearer = |token: &Option<String>| token.as_ref().map(|t| format!("Bearer {t}"));
    let command_line = |l: &Launch| {
        std::iter::once(&l.command).chain(&l.args).map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
    };
    Ok(match client {
        "claude-code" | "claude" => {
            let (entry, cli) = match &l.http {
                None => (stdio, format!("claude mcp add {} -- {}", shell_quote(&l.name), command_line(l))),
                Some((url, token)) => {
                    let mut entry = json!({ "type": "http", "url": url });
                    let mut cli = format!("claude mcp add --transport http {} {url}", shell_quote(&l.name));
                    if let Some(auth) = bearer(token) {
                        entry["headers"] = json!({ "Authorization": auth });
                        cli.push_str(&format!(
                            " --header {}",
                            shell_quote(&format!("Authorization: {auth}"))
                        ));
                    }
                    (entry, cli)
                }
            };
            (
                ".mcp.json in the project root (shared), or run the command to add it to ~/.claude.json"
                    .into(),
                pretty(&json!({ "mcpServers": { &l.name: entry } })),
                Some(cli),
                "verified against code.claude.com/docs/en/mcp: `claude mcp add <name> -- <command> [args]`, \
                 `--transport http <name> <url> --header`, and the .mcp.json `mcpServers` shape (an http \
                 entry must carry \"type\": \"http\")",
            )
        }
        "claude-desktop" | "desktop" => {
            if l.http.is_some() {
                return Err(Error::Unsupported(
                    "Claude Desktop's config file takes local (stdio) servers only; remote servers are added \
                     in Settings > Connectors. Drop --http to print the stdio configuration"
                        .into(),
                ));
            }
            (
                "~/Library/Application Support/Claude/claude_desktop_config.json (Settings > Developer > Edit Config), then restart Claude".into(),
                pretty(&json!({ "mcpServers": { &l.name: stdio } })),
                None,
                "verified against modelcontextprotocol.io/docs/develop/connect-local-servers: file path and \
                 the `mcpServers` → command/args/env shape",
            )
        }
        "codex" => {
            let table = l.name.replace(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'), "_");
            match &l.http {
                None => {
                    let args = l.args.iter().map(|a| toml_string(a)).collect::<Vec<_>>().join(", ");
                    (
                        "~/.codex/config.toml".into(),
                        format!(
                            "[mcp_servers.{table}]\ncommand = {}\nargs = [{args}]",
                            toml_string(&l.command)
                        ),
                        Some(format!("codex mcp add {} -- {}", shell_quote(&l.name), command_line(l))),
                        "verified against the Codex MCP documentation (developers.openai.com/codex/mcp, which \
                         redirects to the current page): \
                         `[mcp_servers.<name>]` with command/args, and `codex mcp add <name> -- <command>`",
                    )
                }
                Some((url, token)) => {
                    let mut text = format!("[mcp_servers.{table}]\nurl = {}", toml_string(url));
                    if token.is_some() {
                        // The token itself stays out of the file: Codex reads it from the environment.
                        text.push_str("\nbearer_token_env_var = \"CU_MCP_TOKEN\"");
                    }
                    (
                        "~/.codex/config.toml (export CU_MCP_TOKEN for Codex when a token is set)".into(),
                        text,
                        None,
                        "verified against the Codex MCP documentation: `url` and `bearer_token_env_var` keys; \
                         a `codex mcp add --url` form with a bearer token is NOT documented, so only the \
                         TOML is printed",
                    )
                }
            }
        }
        "cursor" => {
            let entry = match &l.http {
                None => stdio,
                Some((url, token)) => {
                    let mut entry = json!({ "url": url });
                    if let Some(auth) = bearer(token) {
                        entry["headers"] = json!({ "Authorization": auth });
                    }
                    entry
                }
            };
            (
                "~/.cursor/mcp.json (all projects) or .cursor/mcp.json (this project)".into(),
                pretty(&json!({ "mcpServers": { &l.name: entry } })),
                None,
                "verified against cursor.com/docs/context/mcp: file locations and the `mcpServers` shape \
                 (command/args for stdio, url/headers for remote). Their field table lists \
                 \"type\": \"stdio\" as required while their own example omits it; it is omitted here",
            )
        }
        "vscode" | "vs-code" | "code" => {
            let entry = match &l.http {
                None => json!({ "type": "stdio", "command": l.command, "args": l.args }),
                Some((url, token)) => {
                    let mut entry = json!({ "type": "http", "url": url });
                    if let Some(auth) = bearer(token) {
                        entry["headers"] = json!({ "Authorization": auth });
                    }
                    entry
                }
            };
            let mut add = entry.clone();
            add["name"] = json!(l.name);
            (
                ".vscode/mcp.json in the workspace, or the user file opened by \"MCP: Open User Configuration\"".into(),
                pretty(&json!({ "servers": { &l.name: entry } })),
                Some(format!("code --add-mcp {}", shell_quote(&add.to_string()))),
                "verified against code.visualstudio.com/docs (MCP configuration reference): top-level \
                 `servers`, \"type\": \"stdio\" | \"http\", and `code --add-mcp '<json>'` for stdio. Not \
                 verified: `--add-mcp` with an http entry, and the on-disk path of the user-level file",
            )
        }
        other => {
            return Err(Error::InvalidArgument(format!(
                "unknown client {other:?} (claude-code, claude-desktop, codex, cursor, vscode)"
            )))
        }
    })
}

/// `mcp config CLIENT`: print the snippet that registers this binary with an MCP client.
fn client_config(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let Some(client) = p.pos.get(1) else {
        return Err(Error::InvalidArgument(
            "usage: cu mcp config claude-code|claude-desktop|codex|cursor|vscode".into(),
        ));
    };
    validate(p)?;
    // The absolute path of the running binary: clients start servers without the user's PATH.
    let exe = std::env::current_exe()?;
    let exe = std::fs::canonicalize(&exe).map(plain_path).unwrap_or(exe);
    let mut args = vec!["mcp".to_string()];
    for (flag, _, is_switch) in FLAG_VARS {
        if *is_switch && p.has(flag) {
            args.push(format!("--{flag}"));
        } else if let Some(v) = p.get(flag) {
            args.extend([format!("--{flag}"), v.to_string()]);
        }
    }
    // Global choices the server should start with as well.
    if ctx.g.mock {
        args.push("--mock".into());
    }
    if let Some(url) = &ctx.g.osworld_url {
        args.extend(["--osworld".into(), url.clone()]);
    }
    if let Some(addr) = &ctx.g.osworld_vnc {
        args.extend(["--vnc".into(), addr.clone()]);
    }
    if let Some(policy) = &ctx.g.policy {
        let policy = if crate::cmd::policy::is_preset(policy) {
            policy.clone()
        } else {
            plain_path(std::fs::canonicalize(policy)?)
        };
        args.extend(["--policy".into(), policy.display().to_string()]);
    }
    let http = if p.has("http") || p.get("addr").is_some() {
        let http = http_config(p)?;
        Some((format!("http://{}{}", http.addr, http.path), http.bearer_token))
    } else {
        None
    };
    let launch = Launch {
        name: p.get("name").unwrap_or("computer").to_string(),
        command: exe.display().to_string(),
        args,
        http,
    };
    let (file, text, cli, verified) = snippet(client, &launch)?;
    let mut lines = vec![format!("# {client}: {file}"), text.clone()];
    if let Some(cli) = &cli {
        lines.push(format!("\n# or, from a shell:\n{cli}"));
    }
    if launch.http.is_some() {
        let mut server_args = launch.args.clone();
        server_args.push("--http".into());
        if let Some(addr) = p.get("addr") {
            server_args.extend(["--addr".into(), addr.to_string()]);
        }
        lines.push(format!(
            "\n# start the server first: {} {}",
            shell_quote(&launch.command),
            server_args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ")
        ));
    }
    lines.push(format!("\n# {verified}"));
    let value = json!({
        "client": client,
        "name": launch.name,
        "command": launch.command,
        "args": launch.args,
        "url": launch.http.as_ref().map(|(url, _)| url),
        "file": file,
        "snippet": text,
        "cli": cli,
        "verified": verified,
    });
    Ok(Out::new(value, lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(http: Option<(String, Option<String>)>) -> Launch {
        Launch { name: "computer".into(), command: "/opt/cu/bin/cu".into(), args: vec!["mcp".into()], http }
    }

    #[test]
    fn verbatim_paths_are_shown_plainly() {
        let plain = |s: &str| plain_path(s.into()).to_str().unwrap().to_string();
        assert_eq!(plain(r"\\?\D:\a\cu.exe"), r"D:\a\cu.exe");
        assert_eq!(plain(r"\\?\UNC\server\share\cu.exe"), r"\\server\share\cu.exe");
        assert_eq!(plain(r"\\?\GLOBALROOT\x"), r"\\?\GLOBALROOT\x");
        assert_eq!(plain("/opt/cu/bin/cu"), "/opt/cu/bin/cu");
    }

    #[test]
    fn stdio_snippets_parse_and_point_at_the_binary() {
        for client in ["claude-code", "claude-desktop", "cursor"] {
            let (_, text, _, _) = snippet(client, &launch(None)).unwrap();
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["mcpServers"]["computer"]["command"], "/opt/cu/bin/cu", "{client}");
            assert_eq!(v["mcpServers"]["computer"]["args"], json!(["mcp"]));
        }
        let (_, text, cli, _) = snippet("vscode", &launch(None)).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["servers"]["computer"]["type"], "stdio");
        assert!(cli.unwrap().starts_with("code --add-mcp '{"));
        let (_, text, cli, _) = snippet("codex", &launch(None)).unwrap();
        assert_eq!(text, "[mcp_servers.computer]\ncommand = \"/opt/cu/bin/cu\"\nargs = [\"mcp\"]");
        assert_eq!(cli.unwrap(), "codex mcp add computer -- /opt/cu/bin/cu mcp");
        let (_, _, cli, _) = snippet("claude-code", &launch(None)).unwrap();
        assert_eq!(cli.unwrap(), "claude mcp add computer -- /opt/cu/bin/cu mcp");
        assert!(snippet("emacs", &launch(None)).is_err());
    }

    #[test]
    fn http_snippets() {
        let http =
            Some(("http://127.0.0.1:8765/mcp".to_string(), Some("s3cret-token-0123456789".to_string())));
        let (_, text, cli, _) = snippet("claude-code", &launch(http.clone())).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["mcpServers"]["computer"]["type"], "http");
        assert_eq!(v["mcpServers"]["computer"]["headers"]["Authorization"], "Bearer s3cret-token-0123456789");
        assert!(cli.unwrap().contains("--transport http computer http://127.0.0.1:8765/mcp --header"));
        let (_, text, _, _) = snippet("codex", &launch(http.clone())).unwrap();
        assert!(text.contains("url = \"http://127.0.0.1:8765/mcp\"") && !text.contains("s3cret"), "{text}");
        let (_, text, _, _) = snippet("vscode", &launch(http.clone())).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["servers"]["computer"]["type"], "http");
        assert!(matches!(snippet("claude-desktop", &launch(http)), Err(Error::Unsupported(_))));
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
