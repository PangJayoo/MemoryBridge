use crate::{
    config::{Agent, Config, Source, private_dir, private_file},
    native::{self, Record, Snapshot},
    text::{fingerprint, lexical, presentation_key, similar},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::{collections::BTreeSet, fs::File, path::Path, time::Duration};

pub struct Store {
    pub(crate) db: Connection,
    pub(crate) core: crate::core_view::Inbox,
    sync_lock: File,
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub changed: usize,
    pub parsed_files: usize,
    pub unchanged: usize,
    pub unavailable: usize,
    pub added: usize,
    pub removed: usize,
    pub skipped: usize,
    pub blocked: usize,
    pub echoes: usize,
    pub suspect: usize,
}
pub fn bit(a: Agent) -> i64 {
    match a {
        Agent::Dsh => 1,
        Agent::Codex => 2,
        Agent::Openclaw => 4,
        Agent::Hermes => 8,
    }
}
fn audience(s: &Source) -> i64 {
    s.targets
        .as_ref()
        .map_or(15, |v| v.iter().fold(0, |m, a| m | bit(*a)))
}
fn sync_key(tx: &Connection, project: &str, s: &Source) -> Result<Option<String>> {
    let key = tx
        .query_row(
            "SELECT digest FROM sources WHERE project=? AND source=? AND signature=? AND healthy=1",
            params![project, s.id, s.signature()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(key)
}

impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        private_dir(home)?;
        let path = home.join("state.sqlite");
        for part in [
            "state.sqlite",
            "state.sqlite-wal",
            "state.sqlite-shm",
            "state.sqlite-journal",
        ] {
            ensure!(
                !home.join(part).is_symlink(),
                "unexpected indirect state file"
            );
        }
        let _file = private_file(&path)?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(2000))?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(version <= 5, "state schema is newer than this executable");
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(include_str!("schema.sql"))?;
        if version < 4 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut read = tx.prepare("SELECT id,body FROM facts WHERE retired=0")?;
                let mut insert = tx.prepare("INSERT OR REPLACE INTO body_keys VALUES(?,?)")?;
                for row in
                    read.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                {
                    let (id, body) = row?;
                    insert.execute(params![id, presentation_key(&body)])?;
                }
            }
            tx.execute(
                "UPDATE origins SET role='echo' WHERE role='suspect'
                AND (SELECT digest FROM body_keys WHERE fact=origins.fact)=
                    (SELECT digest FROM body_keys WHERE fact=origins.parent)",
                [],
            )?;
            tx.commit()?;
        }
        if version < 5 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("UPDATE sources SET signature=''", [])?;
            tx.pragma_update(None, "user_version", 5)?;
            tx.commit()?;
        }
        Ok(Self {
            db,
            core: Default::default(),
            sync_lock: private_file(&home.join("scan.lock"))?,
        })
    }
    pub fn sync(&mut self, cfg: &Config) -> Result<Report> {
        self.sync_lock
            .try_lock()
            .context("another sync is in progress")?;
        let result = self.sync_locked(cfg);
        self.sync_lock.unlock()?;
        result
    }

    // Parse only changed snapshots, outside the short writer transaction. A scan never
    // consumes another scan's cursor. Reads see the previous commit until publication.
    fn sync_locked(&mut self, cfg: &Config) -> Result<Report> {
        let mut report = Report::default();
        let mut changes = Vec::new();
        let mut present = BTreeSet::new();
        for p in &cfg.projects {
            let project = p.key();
            for s in &p.sources {
                present.insert((project.clone(), s.id.clone()));
                let prior = sync_key(&self.db, &project, s)?;
                let cache = if prior.is_some() {
                    self.db.prepare_cached("SELECT doc,digest,skipped FROM file_cache WHERE project=? AND source=?")?
                        .query_map(params![project,s.id],|r|Ok((r.get(0)?,(r.get(1)?,r.get::<_,i64>(2)? as usize))))?
                        .collect::<rusqlite::Result<native::FileCache>>()?
                } else {
                    native::FileCache::new()
                };
                let snapshot = if s.live_core {
                    self.core.read(p, s, prior.as_deref())
                } else {
                    native::incremental(p, s, prior.as_deref(), cache)
                };
                match snapshot {
                    Ok(None) => report.unchanged += 1,
                    Ok(Some(snap)) => {
                        report.changed += 1;
                        report.parsed_files += snap.files.len();
                        report.skipped += snap.skipped;
                        changes.push((project.clone(), s, Some(snap)));
                    }
                    Err(error) => {
                        report.unavailable += 1;
                        eprintln!("memorybridge: source {}/{} suspended: {error}", p.id, s.id);
                        changes.push((project.clone(), s, None));
                    }
                }
            }
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = tx
            .prepare("SELECT project,source FROM sources")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (project, source) in old {
            if !present.contains(&(project.clone(), source.clone())) {
                retire_missing(&tx, &project, &source, &BTreeSet::new(), None, &mut report)?;
                clear_files(&tx, &project, &source)?;
                tx.execute(
                    "DELETE FROM sources WHERE project=? AND source=?",
                    params![project, source],
                )?;
            }
        }
        for (project, s, snapshot) in changes {
            let (healthy, digest, skipped) = snapshot
                .as_ref()
                .map_or((false, "", 0), |b| (true, b.digest.as_str(), b.skipped));
            tx.execute(
                "INSERT OR REPLACE INTO sources VALUES (?,?,?,?,?,?,?,?,unixepoch())",
                params![
                    project,
                    s.id,
                    s.agent.name(),
                    s.signature(),
                    audience(s),
                    digest,
                    healthy,
                    skipped as i64
                ],
            )?;
            if let Some(snap) = snapshot {
                apply_source(&tx, &project, s, snap, &mut report)?;
            }
        }
        // Inactive sources keep their cursors. Removing a source or the last genuine
        // witness retracts derived copies too. Retain hashes, never orphaned previews.
        tx.execute("UPDATE facts SET body='',topic='',retired=1 WHERE id IN (SELECT fact FROM reconsider) AND retired=0 AND
            NOT EXISTS(SELECT 1 FROM origins WHERE fact=facts.id AND active=1 AND role IN ('original','suspect'))",[])?;
        tx.execute("DELETE FROM reconsider", [])?;
        let sig = cfg.signature();
        if !policy_matches(&tx, &sig)? {
            tx.execute("DELETE FROM handoffs", [])?;
            tx.execute("INSERT OR REPLACE INTO meta VALUES ('policy',?)", [sig])?;
        }
        tx.execute_batch(
            "DELETE FROM handoffs WHERE expires<=unixepoch();
            DELETE FROM turns WHERE at<unixepoch()-86400;
            DELETE FROM sessions WHERE last_seen<unixepoch()-2592000;
            DELETE FROM exposures WHERE session NOT IN (SELECT session FROM sessions);",
        )?;
        tx.commit()?;
        Ok(report)
    }

    pub fn require_synced(&self, cfg: &Config) -> Result<()> {
        ensure!(
            policy_matches(&self.db, &cfg.signature())?,
            "sync required after configuration change"
        );
        Ok(())
    }

    pub fn forget(&mut self, project: &str, id: i64) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ids = BTreeSet::from([id]);
        let mut pending = vec![id];
        while let Some(key) = pending.pop() {
            let body: String = tx
                .query_row(
                    "SELECT body FROM facts WHERE project=? AND id=? AND retired=0",
                    params![project, key],
                    |r| r.get(0),
                )
                .context("unknown active fact")?;
            tx.execute(
                "INSERT OR REPLACE INTO forgotten VALUES(?,?,unixepoch())",
                params![project, fingerprint(&body)],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO forgotten VALUES(?,?,unixepoch())",
                params![project, presentation_key(&body)],
            )?;
            tx.execute("INSERT OR IGNORE INTO forgotten SELECT ?,digest,unixepoch() FROM components WHERE fact=?",params![project,key])?;
            // An offline copy may contain an older version of the same host record.
            // Remember the hash of retired ancestors, without restoring their plaintext.
            tx.execute(
                "INSERT OR IGNORE INTO forgotten(project,digest,at)
               SELECT DISTINCT ?1,'revision:'||f.fingerprint,unixepoch() FROM changes cur
               JOIN changes prev USING(project,source,record) JOIN facts f ON prev.fact=f.id
               WHERE cur.project=?1 AND cur.fact=?2 AND cur.record<>'' AND f.retired=1
                 AND prev.generation<cur.generation",
                params![project, key],
            )?;
            let children=tx.prepare("SELECT DISTINCT fact FROM origins JOIN facts ON fact=facts.id
                WHERE parent=? AND origins.project=? AND facts.retired=0 AND role='suspect'
                AND NOT EXISTS(SELECT 1 FROM origins AS other WHERE other.fact=facts.id AND other.active=1 AND other.role='original')")?
                .query_map(params![key,project],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let duplicates = tx
                .prepare(
                    "SELECT id FROM facts WHERE project=? AND retired=0 AND
                     (body=? OR id IN (SELECT fact FROM components WHERE digest=?)
                             OR id IN (SELECT fact FROM body_keys WHERE digest=?))",
                )?
                .query_map(
                    params![project, body, fingerprint(&body), presentation_key(&body)],
                    |r| r.get::<_, i64>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for child in children.into_iter().chain(duplicates) {
                if ids.insert(child) {
                    pending.push(child);
                }
            }
            tx.execute(
                "DELETE FROM words WHERE rowid IN (SELECT id FROM origins WHERE fact=?)",
                [key],
            )?;
            tx.execute("UPDATE origins SET active=0 WHERE fact=?", [key])?;
            tx.execute(
                "UPDATE facts SET retired=1,body='',topic='' WHERE id=?",
                [key],
            )?;
            tx.execute("DELETE FROM deliveries WHERE fact=?", [key])?;
            tx.execute("DELETE FROM exposures WHERE fact=?", [key])?;
        }
        tx.execute("DELETE FROM handoffs WHERE project=?", [project])?;
        tx.commit()?;
        Ok(())
    }
}
pub(crate) fn policy_matches(db: &Connection, sig: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE k='policy' AND value=?) AND NOT EXISTS(SELECT 1 FROM sources WHERE signature='')",
        [sig],
        |r| r.get(0),
    )?)
}

fn clear_files(tx: &Connection, project: &str, source: &str) -> Result<()> {
    for t in ["file_cache", "membership"] {
        tx.execute(
            &format!("DELETE FROM {t} WHERE project=? AND source=?"),
            params![project, source],
        )?;
    }
    Ok(())
}

fn apply_source(
    tx: &Transaction,
    project: &str,
    s: &Source,
    snapshot: Snapshot,
    report: &mut Report,
) -> Result<()> {
    let mut keys = BTreeSet::new();
    let mut members = vec![];
    let mut blocked = tx.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM forgotten WHERE project=? AND digest IN (?,?,?))",
    )?;
    for (_, r) in snapshot.records {
        let mut part_blocked = false;
        for part in &r.component_hashes {
            part_blocked |= blocked.query_row(params![project, part, part, part], |row| {
                row.get::<_, bool>(0)
            })?;
        }
        if part_blocked {
            report.blocked += 1;
            continue;
        }
        let mut r = r;
        if !r.scope.key.is_empty()
            && let Some(topic) = &r.topic
        {
            r.topic = Some(format!("{}:{topic}", r.scope.key));
        }
        let hash = r
            .scope
            .identity(&format!("{}\0{}", r.topic.as_deref().unwrap_or(""), r.body));
        if blocked.query_row(
            params![
                project,
                fingerprint(&r.body),
                format!("revision:{hash}"),
                presentation_key(&r.body)
            ],
            |row| row.get::<_, bool>(0),
        )? {
            report.blocked += 1;
            continue;
        }
        keys.insert(r.key.clone());
        members.push((r.doc.clone(), r.key.clone()));
        upsert(tx, project, s, r, &hash, report)?;
    }
    if snapshot.full {
        retire_missing(tx, project, &s.id, &keys, None, report)?;
        clear_files(tx, project, &s.id)?;
    } else {
        for doc in &snapshot.dirty {
            retire_missing(tx, project, &s.id, &keys, Some(doc), report)?;
            tx.execute(
                "DELETE FROM file_cache WHERE project=? AND source=? AND doc=?",
                params![project, s.id, doc],
            )?;
            tx.execute(
                "DELETE FROM membership WHERE project=? AND source=? AND doc=?",
                params![project, s.id, doc],
            )?;
        }
    }
    for (doc, (digest, skipped)) in snapshot.files {
        tx.execute(
            "INSERT INTO file_cache VALUES (?,?,?,?,?)",
            params![project, s.id, doc, digest, skipped as i64],
        )?;
    }
    let mut add = tx.prepare_cached("INSERT INTO membership VALUES(?,?,?,?)")?;
    for (doc, key) in members {
        add.execute(params![project, s.id, doc, key])?;
    }
    Ok(())
}

fn retire_missing(
    tx: &Transaction,
    project: &str,
    source: &str,
    keys: &BTreeSet<String>,
    doc: Option<&str>,
    report: &mut Report,
) -> Result<()> {
    let sql = if doc.is_some() {
        "SELECT o.id,o.record,o.generation,o.fact FROM membership m JOIN origins o USING(project,source,record)
          WHERE m.project=?1 AND m.source=?2 AND m.doc=?3 AND o.active=1"
    } else {
        "SELECT id,record,generation,fact FROM origins WHERE project=?1 AND source=?2 AND ?3 IS NULL AND active=1"
    };
    let mut q = tx.prepare_cached(sql)?;
    let rows = q.query_map(params![project, source, doc], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for item in rows {
        let (id, key, generation, fact) = item?;
        if keys.contains(&key) {
            continue;
        }
        tx.execute("UPDATE origins SET active=0 WHERE id=?", [id])?;
        tx.execute("DELETE FROM words WHERE rowid=?", [id])?;
        tx.execute("INSERT INTO changes(project,source,record,generation,fact,action,at) VALUES(?,?,?,?,?,'withdraw',unixepoch())",
            params![project,source,key,generation,fact])?;
        report.removed += 1;
    }
    Ok(())
}

fn classify(
    db: &Connection,
    project: &str,
    s: &Source,
    digest: &str,
    body: &str,
) -> Result<(&'static str, Option<i64>)> {
    if let Some(parent) = db
        .prepare_cached(
            "SELECT d.fact FROM body_keys b CROSS JOIN deliveries d ON d.fact=b.fact
        WHERE d.project=? AND d.agent=? AND b.digest=? ORDER BY d.last_seen DESC,d.fact LIMIT 1",
        )?
        .query_row(params![project, s.agent.name(), digest], |r| r.get(0))
        .optional()?
    {
        return Ok(("echo", Some(parent)));
    }
    // Unattributed rewrites can be review candidates but never extra votes for a fact.
    let mut q = db.prepare(
        "SELECT f.id,f.body FROM deliveries d JOIN facts f ON f.id=d.fact
        WHERE d.project=? AND d.agent=? AND f.retired=0 AND d.last_seen>=unixepoch()-604800
        ORDER BY d.last_seen DESC LIMIT 64",
    )?;
    for row in q.query_map(params![project, s.agent.name()], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (parent, prior) = row?;
        if similar(&prior, body) >= 0.64 {
            return Ok(("suspect", Some(parent)));
        }
    }
    Ok(("original", None))
}

fn index_quotes(tx: &Transaction, oid: i64, body: &str) -> Result<()> {
    for key in crate::text::quoted_prompts(body) {
        tx.execute(
            "INSERT OR IGNORE INTO quoted_prompts VALUES(?,?)",
            params![key, oid],
        )?;
    }
    Ok(())
}

fn upsert(
    tx: &Transaction,
    project: &str,
    s: &Source,
    r: Record,
    hash: &str,
    report: &mut Report,
) -> Result<()> {
    let topic = r.topic.as_deref().unwrap_or("");
    let sig = fingerprint(&format!(
        "{}\0{}\0{:?}\0{}",
        hash,
        r.labels,
        r.expires,
        s.agent.name()
    ));
    let sig = if let Some(section) = &r.section {
        fingerprint(&format!("{sig}\0section2\0{section:?}"))
    } else {
        sig
    };
    let old = tx
        .query_row(
            "SELECT generation,signature,active,fact,role,parent,id FROM origins
        WHERE project=? AND source=? AND record=?",
            params![project, s.id, r.key],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()?;
    if let Some((_, prior, true, _, role, _, oid)) = &old
        && *prior == sig
    {
        let rebuild = !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM provenance WHERE origin=?)",
            [oid],
            |row| row.get::<_, bool>(0),
        )?;
        if rebuild {
            crate::lexicon::index(tx, *oid, &r, role == "original")?;
        }
        // Refresh derived terms without advancing revisions or exposure history.
        if role == "original"
            && (rebuild
                || crate::text::has_fullwidth(&r.body)
                || crate::text::has_fullwidth(&r.labels))
        {
            tx.execute(
                "UPDATE words SET body=?, labels=? WHERE rowid=?",
                params![
                    lexical(&r.body),
                    crate::library::labels(&r.labels, &r.scope.key),
                    oid
                ],
            )?;
        }
        if let Some((family, "preference")) = &r.section
            && !family.is_empty()
        {
            tx.execute("DELETE FROM quoted_prompts WHERE origin=?", [oid])?;
            index_quotes(tx, *oid, &r.body)?;
        }
        return Ok(());
    }
    let generation = old.as_ref().map_or(1, |r| r.0 + 1);
    let id: i64 = tx.query_row(
        "INSERT INTO facts(project,fingerprint,body,topic,version,changed)
        VALUES(?,?,?,?,?,unixepoch()) ON CONFLICT(project,fingerprint) DO UPDATE SET
        body=excluded.body,topic=excluded.topic,version=CASE WHEN facts.retired=1
            THEN max(facts.version+1,excluded.version) ELSE facts.version END,retired=0,
        changed=CASE WHEN facts.retired=1 THEN unixepoch() ELSE facts.changed END RETURNING id",
        params![project, hash, r.body, topic, generation],
        |row| row.get(0),
    )?;
    let digest = presentation_key(&r.body);
    tx.prepare_cached("INSERT OR REPLACE INTO body_keys VALUES(?,?)")?
        .execute(params![id, digest])?;
    let (role, parent) = if let Some((_, _, _, prior, role, parent, _)) = &old
        && *prior == id
    {
        (role.as_str(), *parent)
    } else {
        classify(tx, project, s, &digest, &r.body)?
    };
    match role {
        "echo" => report.echoes += 1,
        "suspect" => report.suspect += 1,
        _ => report.added += 1,
    };
    let oid:i64=tx.query_row("INSERT INTO origins(project,source,record,generation,fact,role,parent,active,expires,signature)
        VALUES(?,?,?,?,?,?,?,1,?,?) ON CONFLICT(project,source,record) DO UPDATE SET
        generation=excluded.generation,fact=excluded.fact,role=excluded.role,parent=excluded.parent,active=1,
        expires=excluded.expires,signature=excluded.signature RETURNING id",
        params![project,s.id,r.key,generation,id,role,parent,r.expires,sig],|row|row.get(0))?;
    tx.execute("DELETE FROM words WHERE rowid=?", [oid])?;
    crate::lexicon::index(tx, oid, &r, role == "original")?;
    if let Some((family, kind)) = r.section {
        tx.execute(
            "INSERT OR REPLACE INTO sections VALUES(?,?,?)",
            params![oid, family, kind],
        )?;
        if kind == "preference" && !family.is_empty() {
            index_quotes(tx, oid, &r.body)?;
        }
    } else if old.is_some() {
        tx.execute("DELETE FROM sections WHERE origin=?", [oid])?;
    }
    for part in &r.component_hashes {
        tx.execute(
            "INSERT OR IGNORE INTO components VALUES(?,?)",
            params![id, part],
        )?;
    }
    if role == "original" {
        tx.execute(
            "INSERT INTO words(rowid,body,labels) VALUES(?,?,?)",
            params![
                oid,
                lexical(&r.body),
                crate::library::labels(&r.labels, &r.scope.key)
            ],
        )?;
    }
    tx.execute("INSERT INTO changes(project,source,record,generation,fact,action,at) VALUES(?,?,?,?,?,?,unixepoch())",
        params![project,s.id,r.key,generation,id,role])?;
    Ok(())
}
