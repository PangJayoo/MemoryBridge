//! Minimal, read-only MCP stdio. Agent and workspace are fixed at process start.
use crate::{
    config::{Agent, Config},
    store::Store,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::Path,
};

fn tools() -> Value {
    json!({"tools":[
        {"name":"memory_search","description":"Search authorized project memory. Returns short excerpts with IDs.",
         "inputSchema":{"type":"object","properties":{"query":{"type":"string","maxLength":1024}},"required":["query"],"additionalProperties":false},
         "annotations":{"readOnlyHint":true}},
        {"name":"memory_get","description":"Read one page of an authorized memory.",
         "inputSchema":{"type":"object","properties":{"id":{"type":"integer","minimum":1},"page":{"type":"integer","minimum":1}},"required":["id"],"additionalProperties":false},
         "annotations":{"readOnlyHint":true}}
    ]})
}
fn response(
    store: &mut Store,
    home: &Path,
    agent: Agent,
    cwd: &Path,
    input: Value,
) -> Option<Value> {
    let id = input.get("id")?;
    let method = input.get("method").and_then(Value::as_str)?;
    let p = &input["params"];
    let result = match method {
        "initialize" => {
            let supported = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
            let protocol = p["protocolVersion"]
                .as_str()
                .filter(|v| supported.contains(v))
                .unwrap_or("2025-11-25");
            json!({"protocolVersion":protocol,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"memorybridge","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let args = &p["arguments"];
            let name = p["name"].as_str().unwrap_or("");
            let res = Config::load(home).and_then(|cfg| {
                let keys = args
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("invalid arguments"))?;
                match name {
                    "memory_search" if keys.len() == 1 => {
                        let query = args["query"]
                            .as_str()
                            .filter(|x| !x.trim().is_empty() && x.chars().count() <= 1024)
                            .ok_or_else(|| anyhow::anyhow!("missing query"))?;
                        store.lookup(&cfg, cwd, agent, query, None, 1)
                    }
                    "memory_get" if keys.keys().all(|x| x == "id" || x == "page") => {
                        let key = args["id"]
                            .as_i64()
                            .filter(|n| *n > 0)
                            .ok_or_else(|| anyhow::anyhow!("bad id"))?;
                        let page = args
                            .get("page")
                            .map_or(Some(1), Value::as_u64)
                            .filter(|x| *x > 0 && *x <= 8192)
                            .ok_or_else(|| anyhow::anyhow!("bad page"))?;
                        store.lookup(&cfg, cwd, agent, "", Some(key), page as usize)
                    }
                    _ => anyhow::bail!("unsupported tool"),
                }
            });
            match res {
                Ok(text) if !text.is_empty() => json!({"content":[{"type":"text","text":text}]}),
                Ok(_) => json!({"content":[]}),
                Err(_) => {
                    json!({"isError":true,"content":[{"type":"text","text":"Unavailable or invalid request."}]})
                }
            }
        }
        _ => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub fn serve(home: &Path, agent: Agent, cwd: &Path) -> Result<()> {
    let cfg = Config::load(home)?;
    cfg.resolve(cwd, agent)?;
    let mut store = Store::open(home)?;
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(v) if line.len() < 1024 * 1024 => response(&mut store, home, agent, cwd, v),
            _ => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid JSON"}}),
            ),
        };
        if let Some(v) = answer {
            writeln!(out, "{v}")?;
            out.flush()?;
        }
    }
    Ok(())
}
