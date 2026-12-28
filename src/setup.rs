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
fn binding(agent: Agent, path: PathBuf) -> Source {
    let key = crate::text::fingerprint(&path.to_string_lossy());
    Source {
        id: format!("{}-{}", agent.name(), &key[..16]),
        agent,
        path,
        allow_unscoped: false,
        include_user: agent == Agent::Hermes,
        include_daily: false,
        include_rollouts: false,
        live_core: false,
        targets: None,
    }
}

/// Scan only a native DSH catalog. A workspace marker is data, never a path to traverse.
pub(crate) fn expand_dsh(catalog: &Path, sources: &mut Vec<Source>) -> Result<()> {
    if !catalog.try_exists()? {
        return Ok(());
    }
    ensure!(
        canonical(catalog)? == catalog && !catalog.is_symlink(),
        "invalid DSH catalog"
    );
    let mut paths = BTreeSet::new();
    for f in fs::read_dir(catalog)? {
        let f = f?;
        if f.file_type()?.is_dir()
            && f.path()
                .join(".workspace")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            ensure!(paths.len() < 4096, "DSH catalog too large");
            paths.insert(f.path());
        }
    }
    for dir in paths {
        if !sources
            .iter()
            .any(|s| s.agent == Agent::Dsh && s.path == dir)
        {
            sources.push(binding(Agent::Dsh, dir));
        }
    }
    Ok(())
}

/// One collection spans the native sources. The root limits where clients may ask.
pub fn library(
    id: String,
    workspace: &Path,
    mut targets: Vec<Agent>,
    bindings: Vec<String>,
) -> Result<Config> {
    if targets.is_empty() {
        targets = vec![Agent::Dsh, Agent::Codex, Agent::Openclaw, Agent::Hermes];
    }
    let mut library = crate::config::Library::default();
    let mut paths = Vec::new();
    if bindings.is_empty() {
        for &agent in &targets {
            match agent {
                Agent::Dsh => {
                    let ds = root("DSH_HOME", ".dsh")?;
                    library.dsh_catalog = Some(ds.join("memories"));
                    paths.push((agent, ds.join("memory-core.db")));
                }
                Agent::Codex => {
                    let cx = root("CODEX_HOME", ".codex")?;
                    for name in ["memories", "memories_v2"] {
                        paths.push((agent, cx.join(name)));
                    }
                }
                Agent::Openclaw => paths.push((
                    agent,
                    root("OPENCLAW_STATE_DIR", ".openclaw")?.join("workspace"),
                )),
                Agent::Hermes => {
                    paths.push((agent, root("HERMES_HOME", ".hermes")?.join("memories")))
                }
            }
        }
        for (a, path) in paths.drain(..) {
            library.profiles.push(binding(a, path));
        }
    } else {
        for binding in bindings {
            let (a, path) = binding
                .split_once('=')
                .context("source must be AGENT=PATH")?;
            ensure!(
                !path.is_empty() && !Path::new(path).is_symlink(),
                "invalid native source"
            );
            let agent = a.parse::<Agent>()?;
            let path = canonical(Path::new(path))?;
            if agent == Agent::Dsh && path.is_dir() && !path.join(".workspace").try_exists()? {
                ensure!(
                    library.dsh_catalog.replace(path).is_none(),
                    "only one DSH catalog is supported"
                );
            } else {
                paths.push((agent, path));
            }
        }
    }
    let mut cfg = prepare(id, workspace, Vec::new(), Vec::new())?;
    let p = &mut cfg.projects[0];
    p.sources = paths.into_iter().map(|(a, p)| binding(a, p)).collect();
    p.library = Some(library);
    p.targets = targets;
    cfg.limits.auto = 216;
    cfg.limits.session = 512;
    cfg.limits.preferred_auto = 144;
    cfg.limits.supplement_only = true;
    Ok(cfg)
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
            library: None,
            retrieval: Default::default(),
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
