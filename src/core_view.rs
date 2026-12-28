//! During a WAL session only the host's existing connection can supply records.
//! A view is valid for a single project, authorized source and exact file generation.
use crate::{
    config::{Agent, Config, Project, Source, canonical},
    native::{self, Snapshot},
    text::safe_label,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    cwd: PathBuf,
    path: PathBuf,
    stamp: String,
    facts: Vec<Fact>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    fact_id: String,
    content: String,
    pinned: i64,
    source: String,
}

fn generation(path: &Path) -> Result<String> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && canonical(path)? == path && m.len() <= 64 * 1024 * 1024,
        "unexpected core path"
    );
    let ns = m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(unix)]
    let id = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let id = 0;
    Ok(format!("{id}:{}:{ns}", m.len()))
}
pub(crate) fn stamp(path: &Path) -> Result<String> {
    ensure!(
        !path.with_file_name("memory-core.db-journal").try_exists()?,
        "journal present"
    );
    Ok(format!(
        "{}|{}",
        generation(path)?,
        generation(&path.with_file_name("memory-core.db-wal"))?
    ))
}
type Views = BTreeMap<(String, String), (String, Snapshot)>;
#[derive(Default, Clone)]
pub(crate) struct Inbox(Arc<Mutex<Views>>);
impl Inbox {
    pub(crate) fn offer(&self, cfg: &Config, view: View) -> Result<()> {
        let project = cfg.resolve(&view.cwd, Agent::Dsh)?;
        ensure!(
            view.cwd == project.root && view.facts.len() <= 1024,
            "invalid core view"
        );
        let source = project
            .sources
            .iter()
            .find(|s| s.live_core && native::legacy(s) && s.path == view.path)
            .context("unauthorized core source")?;
        ensure!(stamp(&source.path)? == view.stamp, "stale core view");
        let mut rows = BTreeMap::new();
        for r in view.facts {
            ensure!(
                r.pinned == 0 && r.source == "model" && safe_label(&r.fact_id),
                "unexpected core row"
            );
            ensure!(
                rows.insert(r.fact_id, r.content).is_none(),
                "duplicate fact id"
            );
        }
        let mut snap = Snapshot {
            full: true,
            current: "legacy".to_string(),
            ..Default::default()
        };
        let mut h = blake3::Hasher::new();
        h.update(b"core-model-v1");
        for (k, v) in rows {
            h.update(blake3::hash(k.as_bytes()).as_bytes());
            h.update(blake3::hash(v.as_bytes()).as_bytes());
            snap.add(&k, &v, "", None, None)?;
        }
        snap.digest = h.finalize().to_hex().to_string();
        let mut views = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("core state unavailable"))?;
        ensure!(stamp(&source.path)? == view.stamp, "changed core view");
        views.insert((project.key(), source.signature()), (view.stamp, snap));
        Ok(())
    }
    pub(crate) fn read(
        &self,
        project: &Project,
        s: &Source,
        known: Option<&str>,
    ) -> Result<Option<Snapshot>> {
        let key = (project.key(), s.signature());
        let mut cache = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("core state unavailable"))?;
        if !s.path.with_file_name("memory-core.db-wal").try_exists()? {
            cache.remove(&key);
            drop(cache);
            return native::snapshot(project, s, known);
        }
        let generation = stamp(&s.path)?;
        if cache.get(&key).is_some_and(|(when, _)| when != &generation) {
            cache.remove(&key);
        }
        let (_, snap) = cache.get(&key).context("waiting for a current DSH view")?;
        Ok((known != Some(snap.digest.as_str())).then(|| snap.clone()))
    }
}
