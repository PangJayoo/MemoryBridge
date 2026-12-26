//! Build a narrow, reviewable configuration. No modification of existing profiles.
use crate::{
    config::{Agent, Config, Project, Source, canonical, default_home},
    native,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

fn root(key: &str, default: &str) -> Result<PathBuf> {
    Ok(env::var_os(key).map(PathBuf::from).unwrap_or(
        default_home()?
            .parent()
            .context("home unavailable")?
            .join(default),
    ))
}
pub fn discover() -> Result<Vec<(Agent, PathBuf)>> {
    let mut entries = vec![];
    let codex = root("CODEX_HOME", ".codex")?;
    let mut add = |agent, path: PathBuf| {
        if path.is_dir()
            && !path.is_symlink()
            && let Ok(real) = path.canonicalize()
        {
            entries.push((agent, real));
        }
    };
    add(Agent::Codex, codex.join("memories"));
    add(Agent::Codex, codex.join("memories_v2"));
    add(
        Agent::Hermes,
        root("HERMES_HOME", ".hermes")?.join("memories"),
    );
    add(
        Agent::Openclaw,
        root("OPENCLAW_STATE_DIR", ".openclaw")?.join("workspace"),
    );
    let dsh = root("DSH_HOME", ".dsh")?.join("memories");
    if dsh.is_dir() && !dsh.is_symlink() {
        for f in fs::read_dir(dsh)? {
            let f = f?;
            if f.file_type()?.is_dir() && f.path().join(".workspace").is_file() {
                add(Agent::Dsh, f.path());
            }
        }
    }
    entries.sort();
    entries.dedup();
    Ok(entries)
}
fn matches_workspace(path: &Path, project: &Path) -> bool {
    let m = path.join(".workspace");
    !m.is_symlink()
        && m.metadata().is_ok_and(|v| v.len() < 8192)
        && fs::read_to_string(m).is_ok_and(|t| Path::new(t.trim()) == project)
}
pub fn prepare(
    id: String,
    workspace: &Path,
    targets: Vec<Agent>,
    bindings: Vec<String>,
) -> Result<Config> {
    let project = canonical(workspace)?;
    let mut sources = vec![];
    let mut paths = BTreeSet::new();
    if bindings.is_empty() && !targets.is_empty() {
        for (agent, path) in discover()? {
            if !targets.contains(&agent) {
                continue;
            }
            let usable = match agent {
                Agent::Dsh => matches_workspace(&path, &project),
                Agent::Codex => true,
                Agent::Openclaw => path == project,
                Agent::Hermes => false,
            };
            if usable {
                paths.insert((agent, path));
            }
        }
    } else {
        for binding in bindings {
            let (a, path) = binding
                .split_once('=')
                .context("source must be AGENT=PATH")?;
            ensure!(
                !path.is_empty() && !Path::new(path).is_symlink(),
                "require real source path"
            );
            paths.insert((a.parse::<Agent>()?, canonical(Path::new(path))?));
        }
    }
    for (agent, path) in paths {
        let id = format!("{}-{}", agent.name(), sources.len() + 1);
        sources.push(Source {
            id,
            agent,
            path,
            allow_unscoped: false,
            include_user: false,
            include_daily: false,
            include_rollouts: false,
            live_core: false,
            targets: None,
        });
    }
    Ok(Config {
        version: 1,
        limits: Default::default(),
        projects: vec![Project {
            id,
            root: project,
            targets,
            sources,
            handoff: false,
            aliases: Default::default(),
        }],
    })
}

pub fn preview(cfg: &Config) -> Value {
    let mut stats = vec![];
    for p in &cfg.projects {
        for s in &p.sources {
            let entry = match native::snapshot(p, s, None) {
                Ok(Some(result)) => {
                    json!({"id":s.id,"available":true,"records":result.records.len(),"skipped":result.skipped})
                }
                _ => json!({"id":s.id,"available":false}),
            };
            stats.push(entry);
        }
    }
    json!({"proposed":cfg,"preview":stats})
}

pub fn hook_config(home: &Path) -> Result<Value> {
    let exe = env::current_exe()?;
    let home = canonical(home)?;
    let command = if cfg!(windows) {
        format!(
            "\"{}\" --home \"{}\" hook codex",
            exe.display(),
            home.display()
        )
    } else {
        let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
        format!("{} --home {} hook codex", quote(&exe), quote(&home))
    };
    let hook = json!([{"hooks":[{"type":"command","command":command,"timeout":2}]}]);
    let mut result = json!({"hooks":{"UserPromptSubmit":hook,"PostCompact":hook}});
    if Config::load(&home)?
        .projects
        .iter()
        .any(|p| p.handoff && p.targets.contains(&Agent::Codex))
    {
        result["hooks"]["Stop"] = hook;
    }
    Ok(result)
}
