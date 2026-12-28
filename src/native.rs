//! Read-only adapters. Watch events invalidate a snapshot, never carry authoritative data.
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use crate::{
    config::{Agent, Project, Source, canonical},
    library::Namespace,
    text::{fingerprint, labelled_topic, normalize, plain_line, safe_label, unsafe_text},
};
const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_TOTAL: usize = 64 * 1024 * 1024;
const MAX_FILES: usize = 16384;

#[derive(Clone, Debug)]
pub struct Record {
    pub(crate) scope: Namespace,
    pub doc: String,
    pub key: String,
    pub body: String,
    pub topic: Option<String>,
    pub labels: String,
    pub expires: Option<i64>,
    pub section: Option<(String, &'static str)>,
    pub component_hashes: Vec<String>,
}
#[derive(Clone, Default)]
pub struct Snapshot {
    pub(crate) scope: Namespace,
    pub files: FileCache,
    pub dirty: BTreeSet<String>,
    pub full: bool,
    pub current: String,
    pub records: BTreeMap<String, Record>,
    pub skipped: usize,
    pub digest: String,
}
impl Snapshot {
    pub(crate) fn add(
        &mut self,
        key: &str,
        body: &str,
        labels: &str,
        topic: Option<&str>,
        expires: Option<i64>,
    ) -> Result<()> {
        let (inline, body) = labelled_topic(plain_line(body));
        let body = normalize(body);
        let labels = normalize(labels);
        if body.chars().count() < 3
            || body.len() > 8192
            || unsafe_text(&body)
            || unsafe_text(&labels)
        {
            self.skipped += 1;
            return Ok(());
        }
        let topic = inline
            .or_else(|| topic.filter(|x| safe_label(x)).map(|v| v.to_owned()))
            .or_else(|| crate::text::inferred_topic(&body));
        let key = self.scope.identity(key);
        let r = Record {
            scope: self.scope.clone(),
            doc: self.current.clone(),
            key: key.clone(),
            body,
            topic,
            labels,
            expires,
            section: None,
            component_hashes: vec![],
        };
        if let Some(prev) = self.records.insert(key, r.clone()) {
            ensure!(
                prev.body == r.body && prev.topic == r.topic,
                "duplicated native ID with different content"
            );
        }
        Ok(())
    }
    fn anonymous(&mut self, file: &str, body: &str, expires: Option<i64>) -> Result<()> {
        let body = normalize(plain_line(body));
        self.add(&format!("{file}\0{body}"), &body, "", None, expires)
    }
}

/// Missing optional directories are fine. Symlinks and directory-read failures
/// are not evidence of a complete empty source.
fn list(dir: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    ensure!(!dir.is_symlink() && dir.is_dir(), "expected real directory");
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let n = name.to_str().context("non UTF-8 file name")?;
        if n.starts_with('.') || !n.ends_with(".md") || n.starts_with("memorybridge-") {
            continue;
        }
        ensure!(
            item.file_type()?.is_file(),
            "unexpected entry in memory directory"
        );
        ensure!(paths.len() < MAX_FILES, "too many notes");
        paths.push(item.path());
    }
    Ok(())
}
fn add_if(root: &Path, rel: &str, paths: &mut Vec<PathBuf>) -> Result<()> {
    let p = root.join(rel);
    ensure!(!p.is_symlink(), "unexpected symlink");
    if p.try_exists()? {
        paths.push(p);
    }
    Ok(())
}

fn stable(root: &Path, path: &Path) -> Result<String> {
    ensure!(
        !path.is_symlink() && canonical(path)? == path && path.starts_with(root),
        "note outside authorized source"
    );
    let before = fs::symlink_metadata(path)?;
    ensure!(before.is_file() && before.len() <= MAX_FILE, "invalid note");
    let mut buf = String::new();
    fs::File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_string(&mut buf)?;
    let after = fs::symlink_metadata(path)?;
    ensure!(
        after.is_file()
            && before.len() == buf.len() as u64
            && before.len() == after.len()
            && before.modified()? == after.modified()?
            && canonical(path)? == path,
        "unstable source"
    );
    Ok(buf.trim_start_matches('\u{feff}').replace("\r\n", "\n"))
}

fn source_scope(p: &Project, s: &Source) -> Result<Namespace> {
    if p.library.is_none() {
        return Ok(Namespace::default());
    }
    if s.agent == Agent::Dsh {
        let origin = stable(&s.path, &s.path.join(".workspace"))?;
        return Namespace::workspace(Path::new(origin.trim())).context("invalid workspace marker");
    }
    Ok(Namespace::default())
}

fn manifest(p: &Project, s: &Source) -> Result<Vec<PathBuf>> {
    let root = &s.path;
    ensure!(
        root.is_dir() && !root.is_symlink() && canonical(root)? == *root,
        "unavailable or indirect source"
    );
    let mut paths = vec![];
    match s.agent {
        Agent::Dsh => {
            let workspace = root.join(".workspace");
            if workspace.try_exists()? {
                let named = stable(root, &workspace)?;
                ensure!(
                    p.library.is_some() || named.trim() == p.root.to_string_lossy(),
                    "DSH workspace mismatch"
                );
            } else {
                ensure!(s.allow_unscoped, "DSH workspace marker missing")
            }
            list(root, &mut paths)?;
            paths.retain(|f| f.file_name().is_some_and(|x| x != "MEMORY.md"));
        }
        Agent::Codex => {
            add_if(root, "MEMORY.md", &mut paths)?;
            if p.library.is_some() {
                add_if(root, "memory_summary.md", &mut paths)?;
            }
            list(&root.join("extensions/ad_hoc/notes"), &mut paths)?;
            if s.include_rollouts {
                list(&root.join("rollout_summaries"), &mut paths)?;
            }
        }
        Agent::Openclaw => {
            add_if(root, "MEMORY.md", &mut paths)?;
            list(&root.join("memory"), &mut paths)?;
        }
        Agent::Hermes => {
            add_if(root, "MEMORY.md", &mut paths)?;
            if s.include_user {
                add_if(root, "USER.md", &mut paths)?;
            }
        }
    }
    paths.sort();
    Ok(paths)
}

/// Only stat authorized entries between full scans when OS notifications are missing.
pub fn stamp(p: &Project, s: &Source) -> Result<String> {
    if legacy(s) {
        if s.live_core && s.path.with_file_name("memory-core.db-wal").try_exists()? {
            return crate::core_view::stamp(&s.path);
        }
        return legacy_stamp(&s.path);
    }
    let mut h = blake3::Hasher::new();
    let paths = manifest(p, s)?;
    h.update(source_scope(p, s)?.key.as_bytes());
    for path in paths {
        let m = fs::symlink_metadata(&path)?;
        h.update(path.as_os_str().as_encoded_bytes());
        h.update(&m.len().to_le_bytes());
        h.update(
            &m.modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_le_bytes(),
        );
    }
    Ok(h.finalize().to_hex().to_string())
}
pub type FileCache = BTreeMap<String, (String, usize)>;
pub fn snapshot(p: &Project, s: &Source, known: Option<&str>) -> Result<Option<Snapshot>> {
    incremental(p, s, known, FileCache::new())
}
pub fn incremental(
    p: &Project,
    s: &Source,
    known: Option<&str>,
    mut previous: FileCache,
) -> Result<Option<Snapshot>> {
    if legacy(s) {
        return legacy_snapshot(p, s, known);
    }
    let paths = manifest(p, s)?;
    let scope = source_scope(p, s)?;
    let mut notes = vec![];
    let mut hash = blake3::Hasher::new();
    const FORMAT: &str = "parser-v13";
    hash.update(FORMAT.as_bytes());
    hash.update(scope.key.as_bytes());
    let mut total = 0;
    for path in &paths {
        let rel = path
            .strip_prefix(&s.path)?
            .to_str()
            .context("invalid path")?;
        let raw = stable(&s.path, path)?;
        total += raw.len();
        ensure!(total <= MAX_TOTAL, "source too large");
        hash.update(rel.as_bytes());
        hash.update(&[0]);
        hash.update(blake3::hash(raw.as_bytes()).as_bytes());
        notes.push((rel, raw));
    }
    ensure!(
        paths == manifest(p, s)? && scope == source_scope(p, s)?,
        "source changed during scan"
    );
    let digest = hash.finalize().to_hex().to_string();
    if known == Some(&digest) {
        return Ok(None);
    }
    let mut snap = Snapshot {
        full: previous.is_empty(),
        digest,
        ..Default::default()
    };
    let mut ids = BTreeSet::new();
    for (rel, raw) in notes {
        let doc = fingerprint(rel);
        let digest = scope.identity(&format!("{FORMAT}\\0{raw}"));
        if let Some((old, skipped)) = previous.remove(&doc)
            && old == digest
        {
            // DSH identity is a native ID, not a pathname. A new file can reuse an
            // unchanged file's ID. Check the header even when reusing body rows.
            if s.agent == Agent::Dsh && !raw.contains("memorybridge:generated") {
                let meta = front(&raw)?.0.context("missing DSH metadata")?;
                ensure!(ids.insert(meta.id), "repeated DSH ID across documents");
            }
            snap.skipped += skipped;
            continue;
        }
        snap.dirty.insert(doc.clone());
        snap.current = doc.clone();
        snap.scope = scope.clone();
        let before = snap.skipped;
        ensure!(
            !raw.trim().is_empty(),
            "empty file awaiting a complete snapshot"
        );
        if raw.contains("memorybridge:generated") {
            snap.skipped += 1;
        } else {
            match s.agent {
                Agent::Dsh => plastic(&mut snap, p, &raw, &mut ids)?,
                Agent::Codex => codex(&mut snap, p, s, rel, &raw)?,
                Agent::Openclaw => openclaw(&mut snap, p, s, rel, &raw)?,
                Agent::Hermes => hermes(&mut snap, p, s, rel, &raw)?,
            }
        }
        snap.files.insert(doc, (digest, snap.skipped - before));
    }
    snap.dirty.extend(previous.into_keys());
    Ok(Some(snap))
}

pub fn legacy(s: &Source) -> bool {
    s.agent == Agent::Dsh && s.path.file_name().is_some_and(|n| n == "memory-core.db")
}
fn legacy_stamp(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && canonical(path)? == path && meta.len() <= MAX_TOTAL as u64,
        "legacy source must be a small regular file"
    );
    for name in ["memory-core.db-wal", "memory-core.db-journal"] {
        ensure!(
            !path.with_file_name(name).try_exists()?,
            "legacy snapshot is not quiescent"
        );
    }
    Ok(format!("{}:{:?}", meta.len(), meta.modified()?))
}
fn legacy_snapshot(p: &Project, s: &Source, known: Option<&str>) -> Result<Option<Snapshot>> {
    use rusqlite::{Connection, OpenFlags};
    let before = legacy_stamp(&s.path)?;
    // Immutable mode is only used on a quiescent snapshot. Never create WAL/SHM next
    // to a host-owned database and never read the host's vector or session tables.
    let path = s
        .path
        .to_str()
        .context("invalid path")?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let url = format!("file:{path}?immutable=1&mode=ro");
    let db = Connection::open_with_flags(
        url,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    let has_author = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('core_facts') WHERE name='source')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    ensure!(
        has_author || !s.live_core,
        "live core requires the author column"
    );
    let mut stmt = db.prepare(if has_author {
        "SELECT fact_id,content,workspace FROM core_facts WHERE (?1 OR workspace=?2) AND pinned=0 AND source='model' ORDER BY fact_id"
    } else {
        "SELECT fact_id,content,workspace FROM core_facts WHERE (?1 OR workspace=?2) AND pinned=0 ORDER BY fact_id"
    })?;
    let mut h = blake3::Hasher::new();
    h.update(b"core-model-v1");
    let mut snap = Snapshot {
        full: true,
        current: "legacy".into(),
        ..Default::default()
    };
    for row in stmt.query_map(
        rusqlite::params![p.library.is_some(), p.root.to_string_lossy()],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )? {
        let (key, text, workspace) = row?;
        if p.library.is_some() {
            let Some(scope) = workspace
                .as_deref()
                .and_then(|w| Namespace::workspace(Path::new(w)))
            else {
                snap.skipped += 1;
                continue;
            };
            h.update(scope.key.as_bytes());
            snap.scope = scope;
        }
        h.update(blake3::hash(key.as_bytes()).as_bytes());
        h.update(blake3::hash(text.as_bytes()).as_bytes());
        snap.add(&key, &text, "", None, None)?;
    }
    ensure!(
        before == legacy_stamp(&s.path)?,
        "legacy source changed during scan"
    );
    snap.digest = h.finalize().to_hex().to_string();
    Ok((known != Some(&snap.digest)).then_some(snap))
}

#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Front {
    id: String,
    status: String,
    name: String,
    tags: Vec<String>,
    summary: String,
    topic: Option<String>,
    project: Option<String>,
    cwd: Option<String>,
    private: bool,
}
fn front(raw: &str) -> Result<(Option<Front>, &str)> {
    let Some(rest) = raw.strip_prefix("---\n") else {
        return Ok((None, raw));
    };
    let Some((yaml, body)) = rest.split_once("\n---\n") else {
        bail!("incomplete header")
    };
    ensure!(yaml.len() <= 32 * 1024, "oversized header");
    let f = serde_yaml_ng::from_str(yaml).map_err(|_| anyhow::anyhow!("invalid header"))?;
    Ok((Some(f), body))
}

/// A repository path can resemble a long opaque token. In this case admit
/// only the independently checked native summary and keep the body excluded.
fn resource_summary_only(body: &str) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static RESOURCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"\bsrc/(?:main|test)/resources/(?:[a-z][a-z_-]{1,24}/){1,6}[a-z][a-z_-]{1,24}\.(?:jar|xml|json|properties|yml|yaml)\b"
    ).unwrap()
    });
    if !body.contains("/resources/") || !unsafe_text(body) {
        return false;
    }
    let rest = RESOURCE.replace_all(body, "repository-resource");
    rest != body && !unsafe_text(&rest)
}

fn plastic(snap: &mut Snapshot, p: &Project, raw: &str, ids: &mut BTreeSet<String>) -> Result<()> {
    let (f, body) = front(raw)?;
    let f = f.context("DSH entry requires metadata")?;
    ensure!(
        safe_label(&f.id) && ids.insert(f.id.clone()),
        "invalid or repeated DSH ID"
    );
    if !allowed(&f, p, true) || f.status != "active" {
        snap.skipped += 1;
        return Ok(());
    }
    if p.library.is_some()
        && f.cwd
            .as_ref()
            .is_some_and(|cwd| Namespace::workspace(Path::new(cwd)).as_ref() != Some(&snap.scope))
    {
        snap.skipped += 1;
        return Ok(());
    }
    let label = format!("{} {}", f.name, f.tags.join(" "));
    if unsafe_text(&label) || unsafe_text(&f.summary) {
        snap.skipped += 1;
        return Ok(());
    }
    let text = body.trim();
    if text.chars().count() <= 320
        && !text.contains("\n\n")
        && !text.contains("\n- ")
        && !text.contains("\n#")
        && !text.contains("~~~")
        && !text.contains("\u{60}\u{60}\u{60}")
    {
        return snap.add(
            &f.id,
            if text.is_empty() || (!f.summary.is_empty() && resource_summary_only(text)) {
                &f.summary
            } else {
                text
            },
            &label,
            f.topic.as_deref(),
            None,
        );
    }
    // Large records use complete semantic lines. Never truncate a condition to meet a budget.
    if !f.summary.is_empty() {
        snap.add(&f.id, &f.summary, &label, f.topic.as_deref(), None)?;
    }
    let lines = prose(body);
    let mut cursor = 0;
    while cursor < lines.len() {
        let line = &lines[cursor];
        cursor += 1;
        if let Some(pair) = opposite_cases(line, &lines[cursor..])
            && body
                .lines()
                .skip_while(|s| s.trim() != line)
                .skip(1)
                .filter(|s| !s.trim().is_empty())
                .take(2)
                .zip(pair)
                .filter(|(s, case)| s.trim() != plain_line(s) && plain_line(s) == case.as_str())
                .count()
                == 2
        {
            // Retain a short definition and both opposite outcomes as one unit.
            // Keep all original component fingerprints for withdrawal checks.
            let parts = [line.as_str(), pair[0].as_str(), pair[1].as_str()];
            let text = parts.join(" ");
            let k = format!("{}\0{}", f.id, text);
            snap.add(&k, &text, &label, None, None)?;
            if let Some(r) = snap.records.get_mut(&snap.scope.identity(&k)) {
                r.component_hashes = parts.iter().map(|s| fingerprint(&normalize(s))).collect();
            }
            cursor += 2;
            continue;
        }
        if normalize(line) == normalize(&f.summary) {
            continue;
        }
        let k = format!("{}\0{}", f.id, line);
        snap.add(&k, line, &label, None, None)?;
    }
    Ok(())
}

fn opposite_cases<'a>(lead: &str, lines: &'a [String]) -> Option<&'a [String]> {
    if !lead.ends_with([':', '：']) || lead.chars().count() > 180 {
        return None;
    }
    let pair = lines.get(..2)?;
    if pair
        .iter()
        .any(|line| line.starts_with("[topic:") || line.chars().count() > 90 || unsafe_text(line))
    {
        return None;
    }
    let outcome = |s: &str| {
        let clean = s
            .trim_end_matches(['。', '.', ',', '，', ';', '；', ' ', char::from(96)])
            .to_ascii_lowercase();
        if clean
            .strip_suffix("true")
            .is_some_and(|s| !s.ends_with(|c: char| c.is_ascii_alphanumeric()))
        {
            Some(true)
        } else if clean
            .strip_suffix("false")
            .is_some_and(|s| !s.ends_with(|c: char| c.is_ascii_alphanumeric()))
        {
            Some(false)
        } else {
            None
        }
    };
    if outcome(&pair[0])? == outcome(&pair[1])? {
        return None;
    }
    Some(pair)
}

fn allowed(f: &Front, p: &Project, unscoped: bool) -> bool {
    !f.private
        && (f.status.is_empty() || f.status == "active")
        && (p.library.is_some()
            || (f.project.as_ref().is_none_or(|x| x == &p.id)
                && f.cwd.as_ref().is_none_or(|x| Path::new(x) == p.root)
                && (unscoped || f.project.is_some() || f.cwd.is_some())))
}

fn named_scope(p: &Project, f: Option<&Front>) -> Result<Namespace> {
    if p.library.is_some()
        && let Some(meta) = f
    {
        if let Some(cwd) = &meta.cwd {
            return Namespace::workspace(Path::new(cwd)).context("invalid note workspace");
        }
        if let Some(id) = &meta.project {
            return Namespace::named(id).context("invalid project marker");
        }
    }
    Ok(Namespace::default())
}

/// Some technical notes combine operational examples with a storage location.
/// A path projection may expose only the subject, store, path and namespace
/// qualification. Commands, links, free text and arbitrary markup are excluded.
fn storage_location(text: &str) -> Option<String> {
    use regex::Regex;
    use std::sync::LazyLock;
    static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)(?:^|\.\s+)([a-z][a-z0-9_.-]{1,30}\s+(?:stores|persists)\s+)\x60(/[A-Za-z0-9_./*<>\[\]-]{4,280})\x60( \((?:tenant )?namespace omitted\))?(?:[.;]\s+|[.]$)"
    ).unwrap()
    });
    static SLOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/<([a-z][a-z0-9_]{0,23})>").unwrap());
    let (subject, _) = text.split_once(": ")?;
    if subject.len() > 60
        || !subject
            .chars()
            .all(|x| x.is_ascii_alphanumeric() || x == ' ')
    {
        return None;
    }
    let mut locations = LOCATION.captures_iter(text);
    let location = locations.next()?;
    if locations.next().is_some() {
        return None;
    }
    let literal = location.get(2)?.as_str();
    let path = SLOT.replace_all(literal, "/{$1}");
    if literal == path || path.contains(['<', '>']) || path.contains("..") || path.contains("//") {
        return None;
    }
    let checked = text.replacen(literal, &path, 1);
    if unsafe_text(&checked)
        || [
            " unless ",
            " only if ",
            " except ",
            " under the condition ",
            " subject to ",
            " disabled ",
            " deprecated ",
            " obsolete ",
        ]
        .iter()
        .any(|w| checked.to_lowercase().contains(w))
    {
        return None;
    }
    let qualifier = location.get(3).map_or("", |m| m.as_str());
    let refs = &text[crate::text::codex_content(text).len()..];
    Some(format!(
        "{subject}: {}{path}{qualifier}.{refs}",
        &location[1]
    ))
}

fn codex(snap: &mut Snapshot, p: &Project, s: &Source, rel: &str, raw: &str) -> Result<()> {
    let (meta, raw) = front(raw)?;
    if meta.as_ref().is_some_and(|f| !allowed(f, p, true)) {
        snap.skipped += 1;
        return Ok(());
    }
    snap.scope = named_scope(p, meta.as_ref())?;
    let cleaned = markdown_text(raw);
    let raw = cleaned.as_str();
    // The global summary is a routing index. Only its explicit preference bullets are facts.
    if rel == "memory_summary.md" {
        let mut preferences = false;
        for line in raw.lines() {
            if line.starts_with('#') {
                preferences = line.trim().eq_ignore_ascii_case("## User preferences");
            } else if preferences && line.starts_with("- ") {
                let body = normalize(plain_line(line));
                let key = format!("{rel}\0{body}");
                snap.add(&key, &body, "", None, None)?;
                if let Some(r) = snap.records.get_mut(&snap.scope.identity(&key)) {
                    r.section = Some((String::new(), "preference"));
                }
            }
        }
        return Ok(());
    }
    if Path::new(rel).starts_with("rollout_summaries") {
        let mut cwds = raw
            .lines()
            .take(16)
            .filter_map(|l| l.strip_prefix("cwd: "))
            .map(str::trim);
        let first = cwds.next();
        if !s.include_rollouts
            || first.is_none_or(|x| p.library.is_none() && Path::new(x) != p.root)
            || cwds.next().is_some()
        {
            snap.skipped += 1;
            return Ok(());
        }
        if p.library.is_some() {
            snap.scope = Namespace::workspace(Path::new(first.unwrap_or_default()))
                .context("invalid rollout marker")?;
        }
        let mut reusable = false;
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with('#') || (!t.starts_with('-') && t.ends_with(':')) {
                reusable = t
                    .trim_start_matches('#')
                    .trim()
                    .trim_end_matches(':')
                    .eq_ignore_ascii_case("reusable knowledge");
            } else if reusable && t.starts_with("- ") {
                snap.anonymous(rel, t, None)?;
            }
        }
        return Ok(());
    }
    if rel != "MEMORY.md" {
        if !allowed(&meta.unwrap_or_default(), p, s.allow_unscoped) {
            snap.skipped += 1;
            return Ok(());
        }
        for l in prose(raw) {
            snap.anonymous(rel, &l, None)?;
        }
        return Ok(());
    }
    if !raw.lines().any(|l| l.starts_with("# Task Group:")) {
        if p.library.is_some() || meta.is_some_and(|f| allowed(&f, p, s.allow_unscoped)) {
            for l in prose(raw) {
                snap.anonymous(rel, &l, None)?;
            }
        } else {
            snap.skipped += 1;
        }
        return Ok(());
    }
    for group in format!("\n{raw}").split("\n# Task Group:").skip(1) {
        let mut cwds = group
            .lines()
            .filter_map(|l| l.strip_prefix("applies_to: cwd="))
            .filter_map(|v| v.split(';').next());
        let Some(cwd) = cwds.next() else {
            snap.skipped += 1;
            continue;
        };
        if cwds.next().is_some() || (p.library.is_none() && Path::new(cwd.trim()) != p.root) {
            continue;
        }
        if p.library.is_some() {
            let Some(ns) = Namespace::workspace(Path::new(cwd.trim())) else {
                snap.skipped += 1;
                continue;
            };
            snap.scope = ns;
        }
        let title = group.lines().next().unwrap_or("").trim();
        let label = if title.len() <= 256 && !unsafe_text(title) {
            title
        } else {
            ""
        };
        let mut section = None;
        for line in group.lines() {
            if line.starts_with('#') {
                section = match line.trim() {
                    "## Reusable knowledge" => Some("knowledge"),
                    "## Failures and how to do differently" => Some("caution"),
                    "## User preferences" => Some("preference"),
                    _ => None,
                };
            } else if let Some(kind) = section
                && line.starts_with("- ")
            {
                let mut body = normalize(plain_line(line));
                if kind == "knowledge"
                    && unsafe_text(&body)
                    && let Some(path) = storage_location(&body)
                {
                    body = path;
                }
                let key = format!("{rel}\0{body}");
                snap.add(&key, &body, label, None, None)?;
                if let Some(r) = snap.records.get_mut(&snap.scope.identity(&key)) {
                    let refs = body[crate::text::codex_content(&body).len()..].trim();
                    let group = if refs.is_empty() || title.is_empty() {
                        String::new()
                    } else {
                        snap.scope.identity(&format!("{title}\0{refs}"))
                    };
                    r.section = Some((group, kind));
                }
            }
        }
    }
    Ok(())
}

fn hermes(snap: &mut Snapshot, p: &Project, s: &Source, rel: &str, raw: &str) -> Result<()> {
    for block in raw.split("\n§\n") {
        let (f, body) = front(block.trim_start())?;
        if allowed(&f.clone().unwrap_or_default(), p, s.allow_unscoped) {
            snap.scope = named_scope(p, f.as_ref())?;
            snap.anonymous(rel, body, None)?;
        } else {
            snap.skipped += 1;
        }
    }
    Ok(())
}

fn openclaw(snap: &mut Snapshot, p: &Project, s: &Source, rel: &str, raw: &str) -> Result<()> {
    let (f, body) = front(raw)?;
    if f.as_ref().is_some_and(|f| !allowed(f, p, true)) {
        snap.skipped += 1;
        return Ok(());
    }
    snap.scope = named_scope(p, f.as_ref())?;
    let stem = Path::new(rel)
        .file_stem()
        .and_then(|x| x.to_str())
        .unwrap_or("");
    let mut expires = None;
    if let Some(date) = stem
        .get(..10)
        .and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok())
    {
        if !s.include_daily {
            snap.skipped += 1;
            return Ok(());
        }
        expires = Some(date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() + 2 * 86400);
    }
    for l in prose(body) {
        snap.anonymous(rel, &l, expires)?;
    }
    Ok(())
}

// Strip fenced examples and comments before interpreting project metadata.
// An incomplete block stays hidden through end of file.
fn markdown_text(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut fence: Option<&str> = None;
    let mut comment = false;
    for line in raw.lines() {
        let t = line.trim();
        if let Some(marker) = fence {
            if t.strip_prefix(marker).is_some_and(|v| v.trim().is_empty()) {
                fence = None;
            }
        } else if comment || t.contains("<!--") {
            comment = !t.contains("-->");
        } else if t.starts_with("~~~") || t.starts_with("\u{60}\u{60}\u{60}") {
            let n = t.bytes().take_while(|&b| b == t.as_bytes()[0]).count();
            fence = Some(&t[..n]);
        } else {
            result.push_str(line);
        }
        result.push('\n');
    }
    result
}

fn prose(raw: &str) -> Vec<String> {
    let raw = markdown_text(raw);
    let mut result = vec![];
    let mut block = String::new();
    let mut archived: Option<usize> = None;
    for line in raw.lines().chain([""]) {
        let t = line.trim();
        let heading = t.starts_with('#');
        let skip = t.is_empty()
            || heading
            || t.starts_with('|')
            || t.starts_with('>')
            || t.starts_with("<!--");
        if skip || t != plain_line(t) {
            if !block.is_empty() {
                result.push(std::mem::take(&mut block));
            }
            if heading {
                let h = t.to_lowercase();
                let depth = t.bytes().take_while(|&b| b == b'#').count();
                if archived.is_some_and(|level| depth <= level) {
                    archived = None;
                }
                if archived.is_none()
                    && [
                        "archived",
                        "superseded",
                        "obsolete",
                        "已失效",
                        "已废弃",
                        "已归档",
                        "已取代",
                    ]
                    .iter()
                    .any(|x| h.contains(x))
                {
                    archived = Some(depth);
                }
            }
            if skip {
                continue;
            }
        }
        if archived.is_some() {
            continue;
        }
        if !block.is_empty() {
            block.push(' ');
        }
        block.push_str(plain_line(t));
    }
    result
}
