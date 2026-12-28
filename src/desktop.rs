//! Scope desktop hook traffic before using IPC. No host profile is edited here.
use crate::{
    config::{Agent, Config, canonical, private_file},
    hooks,
    recall::Action,
    service::{self, Message},
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

const START_LIMIT: Duration = Duration::from_millis(1350);

#[cfg(target_os = "macos")]
pub mod packaged;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    version: u32,
    project: String,
    root: PathBuf,
    enabled: bool,
}
fn binding(home: &Path) -> Result<Binding> {
    let path = home.join("desktop.json");
    let m = fs::symlink_metadata(&path)?;
    ensure!(m.is_file() && m.len() < 8192, "invalid desktop binding");
    let b: Binding = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        matches!(b.version, 1 | 2) && b.enabled && b.root.is_absolute(),
        "inactive"
    );
    Ok(b)
}

fn admitted(home: &Path, cwd: &Path, agent: Agent) -> Result<()> {
    let b = binding(home)?;
    ensure!(cwd.starts_with(&b.root), "outside workspace");
    let cwd = canonical(cwd)?;
    ensure!(
        cwd.is_dir() && cwd.starts_with(&b.root),
        "different workspace"
    );
    for dir in cwd
        .ancestors()
        .take_while(|dir| b.version == 1 && *dir != b.root)
    {
        ensure!(!dir.join(".git").try_exists()?, "nested checkout");
    }
    let cfg = Config::read_policy(home)?;
    let project = cfg.resolve(&cwd, agent)?;
    ensure!(
        project.id == b.project
            && project.root == b.root
            && cfg.projects.len() == 1
            && (b.version == 2) == project.library.is_some(),
        "unbound workspace"
    );
    Ok(())
}

fn ready(home: &Path) -> bool {
    service::call(home, &Message::Ping).is_ok_and(|r| r.reason == "ready")
}

fn wake(home: &Path) -> Result<()> {
    if ready(home) {
        return Ok(());
    }
    let gate = private_file(&home.join("launch.lock"))?;
    let start = Instant::now();
    let mut process = None;
    if gate.try_lock().is_ok() {
        if ready(home) {
            return Ok(());
        }
        binding(home)?;
        let path = home.join("service.log");
        ensure!(!path.is_symlink(), "invalid log");
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let output = options.open(path)?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("--home")
            .arg(home)
            .arg("serve")
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(output)
            .env_clear();
        for key in [
            "HOME",
            "USER",
            "TMPDIR",
            "LANG",
            "PATH",
            "MEMORYBRIDGE_WATCH",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        process = Some(cmd.spawn()?);
    }
    loop {
        if ready(home) {
            return Ok(());
        }
        ensure!(start.elapsed() < START_LIMIT, "service not ready");
        if let Some(child) = &mut process {
            ensure!(child.try_wait()?.is_none(), "startup failed");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn last_meter(home: &Path) -> bool {
    let path = home.join("desktop-dsh.gpt");
    fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 1)
        && fs::read(path).is_ok_and(|data| data == b"1")
}

fn record_meter(home: &Path, gpt: bool) -> Result<()> {
    let path = home.join("desktop-dsh.gpt");
    if path.exists() && last_meter(home) == gpt {
        return Ok(());
    }
    let mut file = private_file(&path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 1, "invalid meter marker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "invalid meter marker");
    }
    file.write_all(if gpt { b"1" } else { b"0" })?;
    Ok(())
}

fn process(home: &Path, agent: Agent, input: impl Read) -> Result<Value> {
    ensure!(matches!(agent, Agent::Codex | Agent::Dsh), "desktop source");
    let mut bytes = vec![];
    input.take(256 * 1024).read_to_end(&mut bytes)?;
    ensure!(bytes.len() < 256 * 1024, "request too large");
    let v: Value = serde_json::from_slice(&bytes)?;
    let cwd = Path::new(v.get("cwd").and_then(Value::as_str).unwrap_or_default());
    #[cfg(target_os = "macos")]
    if packaged::recovering(home) {
        return Ok(json!({}));
    }
    admitted(home, cwd, agent)?;
    let mut request = hooks::decode(agent, &v)?;
    let meter = if agent == Agent::Dsh {
        v.get("dsh_gpt").and_then(Value::as_bool)
    } else {
        None
    };
    if agent == Agent::Dsh && meter.is_none() {
        // Previously loaded adapters have no per-turn selection until reloaded.
        request.dsh_gpt = last_meter(home);
    }
    ensure!(
        !request.session.is_empty()
            && (request.action == Action::Compact
                || (request.action == Action::Prompt
                    && !request.turn.is_empty()
                    && !request.text.trim().is_empty())),
        "not an interactive prompt"
    );
    wake(home)?;
    binding(home)?;
    let prompt = request.action == Action::Prompt;
    let msg = Message::Recall { request };
    let first = service::call(home, &msg);
    let retryable = match &first {
        Ok(reply) => reply.reason == "temporarily_busy",
        Err(_) => true,
    };
    // The same turn can reconstruct a lost reply without charging twice.
    let r = if prompt && retryable {
        thread::sleep(Duration::from_millis(12));
        admitted(home, cwd, agent)?;
        service::call(home, &msg)?
    } else {
        first?
    };
    binding(home)?;
    if !matches!(
        r.reason.as_str(),
        "unavailable_or_denied" | "temporarily_busy"
    ) {
        if let Some(gpt) = meter {
            let _ = record_meter(home, gpt);
        }
        let key = home.join(format!("desktop-{}.seen", agent.name()));
        if let Ok(file) = private_file(&key) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    Ok(hooks::render(agent, r.text))
}

pub fn invoke(home: &Path, agent: Agent, input: impl Read) -> Value {
    process(home, agent, input).unwrap_or_else(|_| json!({}))
}
