//! Stdio contracts for native hosts. An invalid input or unavailable broker always yields {}.
use crate::{
    config::Agent,
    recall::{Action, Request, Visibility},
    service::{self, Message},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn branch(cwd: &Path) -> String {
    for p in cwd.ancestors() {
        let git = p.join(".git");
        if git.is_symlink() || git.is_file() {
            break;
        }
        let head = git.join("HEAD");
        if head.is_symlink() {
            break;
        }
        if let Ok(meta) = head.metadata()
            && meta.is_file()
            && meta.len() < 512
            && let Ok(text) = std::fs::read_to_string(head)
        {
            return text
                .trim()
                .strip_prefix("ref: refs/heads/")
                .unwrap_or("")
                .to_owned();
        }
    }
    String::new()
}

pub fn decode(agent: Agent, v: &Value) -> Result<Request> {
    let mut r = Request {
        agent,
        session: field(v, "session_id").into(),
        turn: field(v, "turn_id").into(),
        action: Action::Prompt,
        cwd: PathBuf::from(field(v, "cwd")),
        text: String::new(),
        visible: String::new(),
        branch: String::new(),
        visibility: Visibility::Retained,
        dsh_gpt: agent == Agent::Dsh && v.get("dsh_gpt").and_then(Value::as_bool) == Some(true),
    };
    ensure!(
        field(v, "parent_session_id").is_empty()
            && field(v, "subagent_id").is_empty()
            && field(v, "agent_id").is_empty(),
        "child activity"
    );
    match agent {
        Agent::Codex => match field(v, "hook_event_name") {
            "UserPromptSubmit" => r.text = field(v, "prompt").into(),
            "Stop" => {
                r.action = Action::Handoff;
                r.text = field(v, "last_assistant_message").into();
            }
            "PostCompact" => r.action = Action::Compact,
            _ => anyhow::bail!("unknown hook"),
        },
        Agent::Hermes => {
            let extra = v.get("extra").filter(|x| x.is_object()).unwrap_or(v);
            let get = |k| {
                let x = field(extra, k);
                if x.is_empty() { field(v, k) } else { x }
            };
            ensure!(
                matches!(get("platform"), "cli" | "tui") && get("parent_session_id").is_empty(),
                "not a local user"
            );
            if !get("cwd").is_empty() {
                r.cwd = get("cwd").into();
            }
            if r.cwd.as_os_str().is_empty() {
                r.cwd = std::env::current_dir()?;
            }
            r.session = get("session_id").into();
            r.turn = get("turn_id").into();
            if field(v, "event") == "handoff" {
                r.action = Action::Handoff;
                r.text = field(v, "text").into();
            } else {
                r.text = get("user_message").into();
            }
            r.visibility = Visibility::Temporary;
        }
        Agent::Dsh | Agent::Openclaw => {
            ensure!(field(v, "audience") == "private", "unknown audience");
            r.text = field(v, "text").into();
            if let Some(visible) = v.get("visible").and_then(Value::as_str) {
                r.visible = visible.to_owned();
                r.visibility = Visibility::Observed;
            }
            if field(v, "event") == "compact" {
                r.action = Action::Compact;
            }
            if field(v, "event") == "handoff" {
                r.action = Action::Handoff;
            }
        }
    }
    ensure!(r.cwd.is_absolute(), "cwd missing");
    if r.action == Action::Handoff || r.text.chars().count() <= 24 {
        r.branch = branch(&r.cwd);
    }
    Ok(r)
}

fn process(home: &Path, agent: Agent, input: impl Read) -> Result<Value> {
    let mut bytes = Vec::new();
    input.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4 * 1024 * 1024, "oversized input");
    let v = serde_json::from_slice::<Value>(&bytes)?;
    if agent == Agent::Dsh && field(&v, "event") == "native_core" {
        ensure!(
            field(&v, "audience") == "private" && field(&v, "parent_session_id").is_empty(),
            "not a private main session"
        );
        let view = serde_json::from_value(v["view"].clone())?;
        let r = service::call(home, &Message::DshCore { view })?;
        return Ok(json!({"observed":r.reason=="core_observed"}));
    }
    let request = decode(agent, &v)?;
    let reply = service::call(home, &Message::Recall { request })?;
    Ok(render(agent, reply.text))
}

pub(crate) fn render(agent: Agent, text: String) -> Value {
    if text.is_empty() {
        return json!({});
    }
    match agent {
        Agent::Codex => {
            json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":text}})
        }
        Agent::Openclaw => json!({"appendContext":text}),
        Agent::Dsh | Agent::Hermes => json!({"context":text}),
    }
}
pub fn invoke(home: &Path, agent: Agent, input: impl Read) -> Value {
    process(home, agent, input).unwrap_or_else(|_| json!({}))
}
