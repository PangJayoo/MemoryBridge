//! Explicit per-workspace access lists. Never infer authorization from a path's basename.
use crate::text::{fingerprint, safe_label};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(
    Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Dsh,
    Codex,
    Openclaw,
    Hermes,
}

impl Agent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Dsh => "dsh",
            Self::Codex => "codex",
            Self::Openclaw => "openclaw",
            Self::Hermes => "hermes",
        }
    }
}
impl FromStr for Agent {
    type Err = anyhow::Error;
    fn from_str(v: &str) -> Result<Self> {
        serde_json::from_value(serde_json::Value::String(v.into())).context("unknown agent")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub agent: Agent,
    pub path: PathBuf,
    /// An explicit opt-in for a dedicated profile whose notes have no project marker.
    #[serde(default)]
    pub allow_unscoped: bool,
    #[serde(default)]
    pub include_user: bool,
    #[serde(default)]
    pub include_daily: bool,
    /// Opt-in to explicitly marked reusable bullets in project-bound Codex rollout summaries.
    #[serde(default)]
    pub include_rollouts: bool,
    /// Accept a project-filtered view from the native memoryCore plugin during WAL writes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live_core: bool,
    /// Optional, narrower list of destinations than the parent project's list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<Agent>>,
}
impl Source {
    pub fn permits(&self, a: Agent) -> bool {
        self.targets.as_ref().is_none_or(|x| x.contains(&a))
    }
    pub fn signature(&self) -> String {
        // Include the lexical projection version so existing sources refresh once.
        let source = serde_json::to_string(self).expect("validated source");
        fingerprint(&format!("lexical-v3\0{source}"))
    }
}

pub type AliasMap = BTreeMap<String, Vec<String>>;

fn validate_aliases(aliases: &AliasMap) -> Result<()> {
    ensure!(
        aliases.len() <= 256
            && aliases.iter().all(|(k, v)| !k.trim().is_empty()
                && k.len() <= 128
                && v.len() <= 12
                && v.iter().all(|x| !x.trim().is_empty() && x.len() <= 128)),
        "invalid aliases"
    );
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    /// Keys are absolute workspace roots. Short project names are never used here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_aliases: BTreeMap<PathBuf, AliasMap>,
    /// Retain the opaque session partition when upgrading a single-project store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_catalog: Option<PathBuf>,
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retrieval {
    Classic,
    Lexicon,
    #[default]
    Adaptive,
}

impl Retrieval {
    fn adaptive(&self) -> bool {
        *self == Self::Adaptive
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// Shared library. Known workspaces are collected without individual enrollment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<Library>,
    #[serde(default, skip_serializing_if = "Retrieval::adaptive")]
    pub retrieval: Retrieval,
    pub id: String,
    pub root: PathBuf,
    pub targets: Vec<Agent>,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub handoff: bool,
    #[serde(default)]
    pub aliases: AliasMap,
}
impl Project {
    pub fn key(&self) -> String {
        let key = format!("{}\0{}", self.id, self.root.display());
        if self.library.is_some() {
            fingerprint(&format!("library\0{key}"))
        } else {
            fingerprint(&key)
        }
    }
    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub auto: usize,
    /// Optional soft target. A less relevant candidate must not displace the best one.
    pub preferred_auto: usize,
    pub session: usize,
    pub manual: usize,
    pub results: usize,
    /// Reserve the second slot for complementary evidence from the same native task.
    pub supplement_only: bool,
    pub reconcile_secs: u64,
    pub handoff_hours: u64,
    pub token_meter: Meter,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_meters: BTreeMap<Agent, Meter>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Meter {
    #[default]
    O200k,
    Utf8Bytes,
    DeepseekV4,
}
impl Limits {
    pub fn meter_for(&self, agent: Agent) -> Meter {
        self.agent_meters
            .get(&agent)
            .copied()
            .unwrap_or(self.token_meter)
    }
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            auto: 256,
            preferred_auto: 0,
            session: 1024,
            manual: 512,
            results: 2,
            supplement_only: false,
            reconcile_secs: 300,
            handoff_hours: 24,
            token_meter: Meter::O200k,
            agent_meters: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub projects: Vec<Project>,
    #[serde(default)]
    pub limits: Limits,
}
impl Config {
    pub(crate) fn read_policy(home: &Path) -> Result<Self> {
        let path = home.join("config.json");
        ensure!(!path.is_symlink(), "config must be a regular file");
        let mut cfg: Self = serde_json::from_slice(
            &fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?,
        )?;
        cfg.expand(home)?;
        Ok(cfg)
    }
    pub fn expand(&mut self, home: &Path) -> Result<()> {
        for p in &mut self.projects {
            if let Some(library) = &p.library {
                for s in &library.profiles {
                    if !p.sources.iter().any(|bound| bound.id == s.id)
                        && s.path.try_exists()?
                        && canonical(&s.path)? == s.path
                    {
                        p.sources.push(s.clone());
                    }
                }
            }
            if let Some(catalog) = p.library.as_ref().and_then(|l| l.dsh_catalog.as_ref()) {
                ensure!(
                    catalog.is_absolute()
                        && !catalog.starts_with(home)
                        && !home.starts_with(catalog),
                    "invalid DSH catalog"
                );
                crate::setup::expand_dsh(catalog, &mut p.sources)?;
            }
        }
        self.validate(home)
    }
    pub fn load(home: &Path) -> Result<Self> {
        let cfg = Self::read_policy(home)?;
        if cfg.limits.token_meter == Meter::DeepseekV4
            || cfg
                .limits
                .agent_meters
                .values()
                .any(|m| *m == Meter::DeepseekV4)
        {
            crate::text::prepare_deepseek(home)?;
        }
        Ok(cfg)
    }
    pub fn signature(&self) -> String {
        fingerprint(&serde_json::to_string(self).expect("validated config"))
    }
    pub fn validate(&self, home: &Path) -> Result<()> {
        ensure!(self.version == 1, "unsupported config version");
        let l = &self.limits;
        ensure!(
            l.auto <= 256
                && l.preferred_auto <= 256
                && l.manual <= 512
                && l.session <= 1024
                && l.results <= 2,
            "budget exceeds safety ceiling (256 auto / 512 manual / 1024 session / 2 facts)"
        );
        ensure!(
            (1..=3600).contains(&l.reconcile_secs) && (1..=168).contains(&l.handoff_hours),
            "invalid interval"
        );
        let mut ids = BTreeSet::new();
        let mut roots = BTreeSet::new();
        for p in &self.projects {
            if let Some(lib) = &p.library {
                ensure!(
                    !p.handoff && self.projects.len() == 1,
                    "a shared library uses one collection without handoffs"
                );
                ensure!(
                    lib.session_namespace
                        .as_ref()
                        .is_none_or(|s| s.len() == 64 && s.bytes().all(|v| v.is_ascii_hexdigit())),
                    "invalid session namespace"
                );
                for (path, groups) in &lib.workspace_aliases {
                    ensure!(
                        path.starts_with(&p.root)
                            && crate::library::Namespace::workspace(path).is_some()
                            && (!path.exists() || canonical(path)? == *path),
                        "invalid workspace alias root"
                    );
                    validate_aliases(groups)?;
                }
            }
            ensure!(
                safe_label(&p.id) && ids.insert(&p.id),
                "invalid or repeated project ID"
            );
            ensure!(
                p.root.is_absolute()
                    && p.root.is_dir()
                    && canonical(&p.root)? == p.root
                    && roots.insert(&p.root),
                "workspace must be an existing unique canonical path: {}",
                p.root.display()
            );
            let mut srcs = BTreeSet::new();
            for s in &p.sources {
                ensure!(
                    safe_label(&s.id) && srcs.insert(&s.id),
                    "invalid or repeated source ID in {}",
                    p.id
                );
                ensure!(
                    s.path.is_absolute()
                        && !s
                            .path
                            .components()
                            .any(|c| c == std::path::Component::ParentDir),
                    "source requires absolute normalized path"
                );
                ensure!(
                    !s.path.starts_with(home) && !home.starts_with(&s.path),
                    "source and bridge state must not overlap"
                );
                ensure!(
                    !s.include_user || s.agent == Agent::Hermes,
                    "include_user only applies to Hermes"
                );
                ensure!(
                    !s.include_daily || s.agent == Agent::Openclaw,
                    "include_daily only applies to OpenClaw"
                );
                ensure!(
                    !s.include_rollouts || s.agent == Agent::Codex,
                    "include_rollouts only applies to Codex"
                );
                ensure!(
                    !s.live_core || (p.library.is_none() && crate::native::legacy(s)),
                    "live_core requires a single-workspace DSH memory-core.db source"
                );
                if let Some(t) = &s.targets {
                    ensure!(
                        t.iter().all(|x| p.targets.contains(x)),
                        "source cannot grant new destinations"
                    );
                }
            }
            validate_aliases(&p.aliases)?;
        }
        Ok(())
    }
    pub fn resolve(&self, cwd: &Path, agent: Agent) -> Result<&Project> {
        let root = canonical(cwd)?;
        let p = self
            .projects
            .iter()
            .filter(|p| root.starts_with(&p.root))
            .max_by_key(|p| p.root.components().count())
            .context("no authorized workspace")?;
        ensure!(
            p.targets.contains(&agent),
            "destination disabled for workspace"
        );
        Ok(p)
    }
}

pub fn canonical(p: &Path) -> Result<PathBuf> {
    p.canonicalize()
        .with_context(|| format!("cannot resolve {}", p.display()))
}

pub fn private_dir(p: &Path) -> Result<()> {
    ensure!(!p.is_symlink(), "state directory cannot be a symlink");
    let mut d = fs::DirBuilder::new();
    d.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        d.mode(0o700);
    }
    d.create(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            fs::metadata(p)?.permissions().mode() & 0o077 == 0,
            "choose a dedicated private state directory (mode 0700)"
        );
    }
    Ok(())
}
pub fn private_file(p: &Path) -> Result<File> {
    ensure!(!p.is_symlink(), "state file cannot be a symlink");
    let mut o = OpenOptions::new();
    o.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.open(p)?)
}
pub fn init(home: &Path, config: &Config) -> Result<PathBuf> {
    config.validate(home)?;
    private_dir(home)?;
    let path = home.join("config.json");
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o
        .open(&path)
        .context("refusing to overwrite existing configuration")?;
    writeln!(f, "{}", serde_json::to_string_pretty(&config)?)?;
    Ok(path)
}
pub fn default_home() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return Ok(PathBuf::from(p).join(".memorybridge"));
    }
    bail!("set MEMORYBRIDGE_HOME")
}
