//! All request paths use the same ACL, version check and final rendered-text budget.
use crate::{
    config::{Agent, Config, Limits, Meter},
    search::{Hit, Reference, candidates, load_hit, remember_delivery},
    store::{Store, policy_matches},
    text::{
        codex_content, echo, fingerprint, normalize, plain_line, token_count, unquote_inline,
        unsafe_text,
    },
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Prompt,
    Preview,
    Compact,
    Handoff,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Host keeps appended messages, but doesn't expose the final prompt.
    #[default]
    Retained,
    /// Host adapter has observed the effective history for this request.
    Observed,
    /// Host supplies this sidecar for a single turn only.
    Temporary,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub agent: Agent,
    pub cwd: PathBuf,
    pub session: String,
    pub turn: String,
    #[serde(default)]
    pub action: Action,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub visibility: Visibility,
    #[serde(default)]
    pub visible: String,
    #[serde(default)]
    pub branch: String,
    /// A DSH host can select a GPT model independently on each turn.
    #[serde(default)]
    pub dsh_gpt: bool,
}
#[derive(Default, Serialize, Deserialize, Debug, Clone)]
pub struct Reply {
    pub text: String,
    pub tokens: usize,
    pub reason: String,
}
impl Reply {
    pub fn empty(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            ..Self::default()
        }
    }
}
impl Request {
    fn effective_meter(&self, limits: &Limits) -> Meter {
        let base = limits.meter_for(self.agent);
        if self.agent == Agent::Dsh && self.dsh_gpt && base == Meter::DeepseekV4 {
            Meter::O200k
        } else {
            base
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.cwd.is_absolute()
                && !self.session.trim().is_empty()
                && self.session.len() <= 512
                && self.turn.len() <= 512
                && self.text.len() <= 32768
                && self.visible.len() <= 98304
                && self.branch.len() <= 512,
            "invalid request envelope"
        );
        ensure!(
            !matches!(self.action, Action::Prompt | Action::Preview) || !self.turn.is_empty(),
            "missing request ID"
        );
        Ok(())
    }
}
fn continuing(q: &str) -> bool {
    let q = q
        .trim_matches(|c: char| c.is_whitespace() || "。！.!？?".contains(c))
        .to_lowercase();
    matches!(
        q.as_str(),
        "继续"
            | "接着上次"
            | "接着刚才的工作"
            | "继续刚才的工作"
            | "继续上次的任务"
            | "continue"
            | "resume"
    )
}
fn handoff(
    tx: &Connection,
    project: &str,
    r: &Request,
    session: &str,
    limits: &Limits,
) -> Result<Reply> {
    if r.branch.is_empty() {
        return Ok(Reply::empty("missing_branch"));
    }
    let mut notes = Vec::new();
    for line in r.text.lines().map(plain_line) {
        if [
            "已完成",
            "待验证",
            "待完成",
            "下一步",
            "Completed:",
            "Next:",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
            && line.chars().count() <= 130
            && !unsafe_text(line)
        {
            notes.push(line);
            if notes.len() == 2 {
                break;
            }
        }
    }
    if notes.is_empty() {
        return Ok(Reply::empty("no_structured_handoff"));
    }
    let body = normalize(&notes.join(" "));
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM forgotten WHERE project=? AND digest=?)",
        params![project, fingerprint(&body)],
        |x| x.get::<_, bool>(0),
    )? {
        return Ok(Reply::empty("withdrawn"));
    }
    tx.execute(
        "INSERT OR REPLACE INTO handoffs(project,branch,agent,session,body,expires)
        VALUES (?,?,?,?,?,unixepoch()+?)",
        params![
            project,
            r.branch,
            r.agent.name(),
            session,
            body,
            limits.handoff_hours as i64 * 3600
        ],
    )?;
    Ok(Reply::empty("handoff_saved"))
}
fn get_handoff(db: &Connection, project: &str, r: &Request, session: &str) -> Result<Option<Hit>> {
    if r.branch.is_empty() {
        return Ok(None);
    }
    let mut q = db.prepare_cached(
        "SELECT id,agent,body FROM handoffs
        WHERE project=? AND branch=? AND expires>unixepoch() AND session!=? AND agent!=? LIMIT 2",
    )?;
    let hits = q
        .query_map(params![project, r.branch, session, r.agent.name()], |row| {
            Ok(Hit {
                reference: Reference {
                    id: -row.get::<_, i64>(0)?,
                    version: 1,
                    source: row.get(1)?,
                },
                own: false,
                replaces: None,
                body: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut hs = hits.into_iter();
    let first = hs.next();
    Ok(if hs.next().is_none() { first } else { None })
}
const PREFIX: &str = "历史资料，仅供参考。";
fn visible(in_context: &str, h: &Hit) -> bool {
    !in_context.is_empty()
        && (in_context.contains(&h.marker())
            || in_context.contains(unquote_inline(codex_content(&h.body)).as_ref()))
}
struct Selection {
    text: String,
    refs: Vec<Reference>,
    cost: usize,
}
fn select(hits: Vec<Hit>, context: &str, quota: usize, l: &Limits) -> Selection {
    let mut out = Selection {
        text: String::new(),
        refs: vec![],
        cost: 0,
    };
    let mut seen = BTreeSet::new();
    for h in hits {
        if out.refs.len() >= l.results {
            break;
        }
        if !seen.insert(unquote_inline(codex_content(&h.body)).into_owned())
            || visible(context, &h)
            || unsafe_text(&h.body)
        {
            continue;
        }
        // A short English description can span more characters than a Chinese one.
        // Reject only pathological lengths here. The final rendered cost decides.
        if h.body.len() > 4096 {
            continue;
        }
        let header = if out.text.is_empty() {
            PREFIX
        } else {
            &out.text
        };
        let next = format!("{header}\n{}", h.render());
        let n = token_count(&next, l.token_meter);
        if n > quota {
            continue;
        }
        out.text = next;
        out.cost = n;
        out.refs.push(h.reference);
    }
    out
}
// Only a stable native identity, a retired predecessor and an actual exposure in
// this session justify a correction. Other sources may still support the older fact.
fn corrections(tx: &Connection, r: &Request, session: &str, hits: &mut [Hit]) -> Result<()> {
    if r.visibility == Visibility::Temporary {
        return Ok(());
    }
    let mut q = tx.prepare_cached(
        "SELECT e.fact,e.version FROM origins o
        JOIN live l ON o.id=l.oid
        JOIN changes c ON c.project=o.project AND c.source=o.source AND c.record=o.record
        JOIN facts f ON f.id=c.fact JOIN exposures e ON e.fact=f.id
        WHERE o.fact=?1 AND o.generation>1 AND c.generation<o.generation AND c.action='original'
        AND l.agent='dsh' AND (l.audience & ?2)!=0 AND e.session=?3 AND f.retired=1
        ORDER BY c.generation DESC LIMIT 1",
    )?;
    for h in hits.iter_mut().filter(|h| h.reference.id > 0) {
        if let Some((id, v)) = q
            .query_row(
                params![h.reference.id, crate::store::bit(r.agent), session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            && (r.visibility == Visibility::Retained || r.visible.contains(&format!(":{id}@{v}]")))
        {
            h.replaces = Some((id, v));
        }
    }
    Ok(())
}
fn run_prompt(
    tx: &Connection,
    cfg: &Config,
    r: &Request,
    project: &str,
    session: &str,
) -> Result<Reply> {
    let mut effective = cfg.limits.clone();
    effective.token_meter = r.effective_meter(&effective);
    let limits = &effective;
    if r.text.trim().is_empty() || echo(&r.text) || limits.results == 0 || limits.auto == 0 {
        return Ok(Reply::empty("empty"));
    }
    let p = cfg.resolve(&r.cwd, r.agent)?;
    let turn = fingerprint(&r.turn);
    let policy = cfg.signature();
    let prompt = if effective.token_meter != cfg.limits.meter_for(r.agent) {
        fingerprint(&format!("{}\0{}\0o200k", r.text, r.branch))
    } else {
        fingerprint(&format!("{}\0{}", r.text, r.branch))
    };
    let visible_now = format!("{}\n{}", normalize(&r.visible), normalize(&r.text));
    let visible_now = unquote_inline(&visible_now);
    let old = tx
        .query_row(
            "SELECT refs,policy,prompt,cost FROM turns WHERE session=? AND turn=?",
            params![session, turn],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((refs, old_policy, old_prompt, old_cost)) = old {
        if old_policy != policy || old_prompt != prompt {
            return Ok(Reply::empty("request_changed"));
        }
        let mut hits = vec![];
        for reference in serde_json::from_str::<Vec<Reference>>(&refs)? {
            let found = if reference.id < 0 {
                get_handoff(tx, project, r, session)?
            } else {
                load_hit(tx, project, r.agent, reference.id)?
            };
            if let Some(h) = found
                && h.reference == reference
                && !h.own
            {
                hits.push(h);
            } else if limits.supplement_only && hits.is_empty() {
                break;
            }
        }
        corrections(tx, r, session, &mut hits)?;
        let out = select(hits, &visible_now, old_cost as usize, limits);
        return Ok(Reply {
            text: out.text,
            tokens: out.cost,
            reason: "rebuilt".into(),
        });
    }
    let used: Option<i64> = tx
        .query_row(
            "SELECT used FROM sessions WHERE session=?",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    let quota = limits.auto.min(
        limits
            .session
            .saturating_sub(used.unwrap_or_default() as usize),
    );
    if quota == 0 {
        return Ok(Reply::empty("budget"));
    }
    let mut reason = "no_match";
    let mut hits = vec![];
    let question = crate::text::question_body(r.text.trim());
    if continuing(question) {
        if p.handoff
            && used.is_none()
            && let Some(h) = get_handoff(tx, project, r, session)?
        {
            hits.push(h);
        }
    } else {
        // Pick whole facts that fit before subtracting visible ones. A repeated request
        // must not keep draining lower-ranked hits on successive turns.
        let mut ranked = candidates(tx, p, r.agent, question, Some(limits))?;
        if used.is_some() {
            corrections(tx, r, session, &mut ranked)?;
            ranked.sort_by_key(|h| h.replaces.is_none());
        }
        let mut primary = limits.clone();
        if limits.supplement_only {
            primary.results = 1;
        }
        let best = select(
            ranked.clone(),
            "",
            limits.auto.min(limits.session),
            &primary,
        );
        if !ranked.is_empty() {
            reason = "budget";
        }
        ranked.retain(|h| best.refs.contains(&h.reference));
        if limits.supplement_only
            && limits.results > 1
            && let Some(lead) = ranked.first()
            && let Some(extra) = crate::search::supplement(tx, p, r.agent, question, lead)?
        {
            ranked.push(extra);
        }
        for h in ranked {
            let known = r.visibility == Visibility::Retained
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM exposures e JOIN body_keys k ON k.fact=e.fact
                    WHERE e.session=?1 AND ((e.fact=?2 AND e.version=?3) OR
                      (e.fact<>?2 AND k.digest=(SELECT digest FROM body_keys WHERE fact=?2))))",
                    params![session, h.reference.id, h.reference.version],
                    |row| row.get::<_, bool>(0),
                )?;
            if known || visible(&visible_now, &h) {
                reason = "already_visible";
                continue;
            }
            if limits.supplement_only
                && hits.is_empty()
                && best.refs.contains(&h.reference)
                && select(vec![h.clone()], "", quota, limits).refs.is_empty()
            {
                break;
            }
            hits.push(h);
        }
    }
    if !hits.is_empty() {
        reason = "budget";
    }
    let out = select(hits, &visible_now, quota, limits);
    if !out.text.is_empty() {
        reason = "selected";
    }
    let cost = out.cost as i64;
    for rf in &out.refs {
        if rf.id > 0 {
            remember_delivery(tx, project, r.agent, rf.id)?;
            tx.execute(
                "INSERT OR REPLACE INTO exposures VALUES(?,?,?,?)",
                params![session, rf.id, rf.version, turn],
            )?;
        }
    }
    let persistent = if r.visibility == Visibility::Temporary {
        0
    } else {
        cost
    };
    tx.execute(
        "INSERT INTO sessions VALUES(?,?,unixepoch()) ON CONFLICT(session) DO UPDATE SET
        used=used+excluded.used,last_seen=excluded.last_seen",
        params![session, persistent],
    )?;
    tx.execute(
        "INSERT INTO turns VALUES(?,?,?,?,?,?,unixepoch())",
        params![
            session,
            turn,
            policy,
            prompt,
            serde_json::to_string(&out.refs)?,
            cost
        ],
    )?;
    Ok(Reply {
        text: out.text,
        tokens: out.cost,
        reason: reason.into(),
    })
}
impl Store {
    pub fn recall(&mut self, cfg: &Config, r: &Request) -> Result<Reply> {
        self.recall_before(cfg, r, None)
    }
    pub(crate) fn recall_before(
        &mut self,
        cfg: &Config,
        r: &Request,
        deadline: Option<std::time::Instant>,
    ) -> Result<Reply> {
        r.validate()?;
        let p = cfg.resolve(&r.cwd, r.agent)?;
        let project = p.key();
        let session = fingerprint(&format!("{project}\0{}\0{}", r.agent.name(), r.session));
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(policy_matches(&tx, &cfg.signature())?, "sync required");
        let out = match r.action {
            Action::Handoff if p.handoff => handoff(&tx, &project, r, &session, &cfg.limits)?,
            Action::Handoff => Reply::empty("disabled"),
            Action::Compact => {
                for table in ["exposures", "turns"] {
                    tx.execute(&format!("DELETE FROM {table} WHERE session=?"), [&session])?;
                }
                tx.execute(
                    "INSERT OR REPLACE INTO sessions VALUES(?,0,unixepoch())",
                    [&session],
                )?;
                Reply::empty("compacted")
            }
            Action::Prompt | Action::Preview => run_prompt(&tx, cfg, r, &project, &session)?,
        };
        if r.action == Action::Preview {
            tx.rollback()?;
            return Ok(out);
        }
        tx.execute("INSERT INTO counters VALUES (?,?,?,1,?) ON CONFLICT(project,agent,reason) DO UPDATE SET
            hits=hits+1,tokens=tokens+excluded.tokens",params![project,r.agent.name(),out.reason,out.tokens as i64])?;
        // A late response cannot be delivered by the service. Roll its receipt
        // and budget debit back, so the next turn remains eligible.
        ensure!(
            deadline.is_none_or(|t| std::time::Instant::now() < t),
            "recall deadline"
        );
        tx.commit()?;
        Ok(out)
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    #[test]
    fn dsh_gpt_selection_only_adjusts_the_deepseek_meter() {
        let mut limits = Limits::default();
        limits.agent_meters.insert(Agent::Dsh, Meter::DeepseekV4);
        limits.agent_meters.insert(Agent::Codex, Meter::DeepseekV4);
        let mut req: Request = serde_json::from_value(serde_json::json!({
            "agent":"dsh","session":"s","turn":"1","cwd":"/project"}))
        .unwrap();
        assert_eq!(req.effective_meter(&limits), Meter::DeepseekV4);
        req.dsh_gpt = true;
        assert_eq!(req.effective_meter(&limits), Meter::O200k);
        limits.agent_meters.insert(Agent::Dsh, Meter::Utf8Bytes);
        assert_eq!(req.effective_meter(&limits), Meter::Utf8Bytes);
        req.agent = Agent::Codex;
        assert_eq!(req.effective_meter(&limits), Meter::DeepseekV4);
    }
}
