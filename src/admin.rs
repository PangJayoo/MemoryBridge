//! Owner-only diagnostics and explicit review. Never exposed through MCP.
use crate::{
    config::{Config, Project},
    store::Store,
    text::{lexical, prefix_chars, unsafe_text},
};
use anyhow::{Result, ensure};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};
impl Store {
    pub fn status(&self, cfg: &Config) -> Result<Value> {
        let synced = crate::store::policy_matches(&self.db, &cfg.signature())?;
        let mut projects = vec![];
        for p in &cfg.projects {
            let k = p.key();
            let count = |sql| self.db.query_row(sql, [&k], |r| r.get::<_, i64>(0));
            let mut sources = vec![];
            for s in &p.sources {
                let mut rows=self.db.prepare("SELECT healthy,skipped,checked FROM sources WHERE project=? AND source=? AND signature=?")?;
                let data=rows.query_map(params![k,s.id,s.signature()],|r|{
                    Ok(json!({"healthy":r.get::<_,bool>(0)?,"skipped":r.get::<_,i64>(1)?,"checked":r.get::<_,i64>(2)?}))
                })?.next().transpose()?;
                sources.push(json!({"id":s.id,"agent":s.agent,"scan":data}));
            }
            let counters=self.db.prepare("SELECT agent,reason,hits,tokens FROM counters WHERE project=? ORDER BY agent,reason")?
                .query_map([&k],|r|Ok(json!({"agent":r.get::<_,String>(0)?,"reason":r.get::<_,String>(1)?,
                "requests":r.get::<_,i64>(2)?,"output_tokens":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            projects.push(json!({
                "id":p.id,"sources":sources,"targets":p.targets, "library":p.library.is_some(),
                "lexicon":crate::lexicon::inventory(&self.db,&k)?,
                "live_facts":count("SELECT count(DISTINCT fact) FROM live WHERE project=?")?,
                "origins":count("SELECT count(*) FROM live WHERE project=?")?,
                "suspect":count("SELECT count(*) FROM origins WHERE active AND role='suspect' AND project=?")?,
                "echoes":count("SELECT count(*) FROM origins WHERE active AND role='echo' AND project=?")?,
                "conflicting_topics":count("SELECT count(*) FROM (SELECT topic FROM live WHERE project=? AND topic<>'' GROUP BY topic HAVING count(DISTINCT fact)>1)")?,
                "handoffs":count("SELECT count(*) FROM handoffs WHERE project=? AND expires>unixepoch()")?,
                "changes":count("SELECT count(*) FROM changes WHERE project=?")?,
                "counters":counters
            }));
        }
        Ok(json!({"synced":synced,"projects":projects,"limits":cfg.limits}))
    }
    pub fn review(&self, p: &Project) -> Result<Vec<Value>> {
        let mut q=self.db.prepare("SELECT DISTINCT f.id,f.body,f.topic,o.source,o.role,o.parent
            FROM origins o JOIN facts f ON f.id=o.fact JOIN sources s ON s.project=o.project AND s.source=o.source
            WHERE f.project=?1 AND o.active=1 AND f.retired=0 AND s.healthy=1 AND
            (o.role='suspect' OR (o.role='original' AND f.topic IN
                 (SELECT topic FROM live WHERE project=?1 AND topic<>'' GROUP BY topic HAVING count(distinct fact)>1)))
            ORDER BY f.id LIMIT 100")?;
        let rows = q
            .query_map([p.key()], |r| {
                let text = r.get::<_, String>(1)?;
                Ok(
                    json!({"id":r.get::<_,i64>(0)?,"preview":prefix_chars(&text,240),
                "topic":r.get::<_,String>(2)?,"source":r.get::<_,String>(3)?,
                "role":r.get::<_,String>(4)?,"parent":r.get::<_,Option<i64>>(5)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn accept(&mut self, p: &Project, id: i64) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let k = p.key();
        let (body, topic): (String, String) = tx.query_row(
            "SELECT body,topic FROM facts
            WHERE project=? AND id=? AND retired=0",
            params![k, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            !unsafe_text(&body) && !body.is_empty(),
            "invalid review item"
        );
        let oids=tx.prepare("SELECT o.id FROM origins o JOIN sources s ON o.project=s.project AND o.source=s.source
            WHERE o.fact=? AND o.role='suspect' AND o.active=1 AND s.healthy=1")?
            .query_map([id],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for oid in &oids {
            tx.execute(
                "UPDATE origins SET role='original',parent=NULL WHERE id=?",
                [oid],
            )?;
            tx.execute(
                "INSERT INTO words(rowid,body,labels) VALUES(?,?,?)",
                params![
                    oid,
                    lexical(&body),
                    crate::library::labels(
                        "",
                        &tx.query_row("SELECT scope FROM provenance WHERE origin=?", [oid], |r| r
                            .get::<_, String>(0))?
                    )
                ],
            )?;
            crate::lexicon::derive(&tx, *oid, &body)?;
        }
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM live WHERE fact=?)",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
            "fact not available"
        );
        let mut count = 0;
        if !topic.is_empty() {
            count=tx.execute("UPDATE origins SET role='superseded' WHERE project=? AND active=1
                AND role='original' AND fact IN (SELECT id FROM facts WHERE project=? AND topic=? AND id!=?)",
                params![k,k,topic,id])?;
            tx.execute("DELETE FROM words WHERE rowid IN (SELECT id FROM origins WHERE project=? AND role='superseded')",[&k])?;
        }
        ensure!(
            !oids.is_empty() || count > 0,
            "no conflict or suspect item to approve"
        );
        tx.execute(
            "INSERT INTO changes(project,source,record,generation,fact,action,at)
            SELECT project,'owner','',version,id,'accept',unixepoch() FROM facts WHERE id=?",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }
}
