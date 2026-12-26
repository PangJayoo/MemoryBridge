//! Permission checks apply equally to search, opening a known ID and retry hydration.
use crate::{
    config::{Agent, Config, Limits, Meter, Project},
    store::{Store, bit},
    text::{bounded, prefix_chars, query_terms, search_form, terms, token_count, unsafe_text},
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Reference {
    pub id: i64,
    pub version: i64,
    pub source: String,
}
#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub reference: Reference,
    pub body: String,
    pub own: bool,
    pub replaces: Option<(i64, i64)>,
}
impl Hit {
    pub fn marker(&self) -> String {
        let r = &self.reference;
        if r.id < 0 {
            return format!("[MB:{}:交接]", r.source);
        }
        format!("[MB:{}:{}@{}]", r.source, r.id, r.version)
    }
    pub fn render(&self) -> String {
        let body = if self.reference.source == "codex" {
            crate::text::codex_content(&self.body)
        } else {
            &self.body
        };
        match self.replaces {
            Some((id, v)) => format!("{} 替代 {id}@{v}。{body}", self.marker()),
            None => format!("{} {body}", self.marker()),
        }
    }
}
pub(crate) fn remember_delivery(db: &Connection, project: &str, a: Agent, id: i64) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO deliveries VALUES(?,?,?,unixepoch())",
        params![project, a.name(), id],
    )?;
    Ok(())
}
pub(crate) fn load_hit(db: &Connection, project: &str, a: Agent, id: i64) -> Result<Option<Hit>> {
    let h=db.prepare_cached(
        "SELECT l.fact,l.version,l.agent,l.body,
           EXISTS(SELECT 1 FROM body_keys b CROSS JOIN origins o ON o.fact=b.fact
            JOIN sources s ON s.project=o.project AND s.source=o.source
            WHERE b.digest=(SELECT digest FROM body_keys WHERE fact=l.fact)
            AND o.project=?1 AND o.active=1 AND o.role IN ('original','echo')
            AND (o.expires IS NULL OR o.expires>unixepoch())
            AND s.healthy=1 AND s.agent=?3 AND (s.audience & ?4)!=0)
         FROM live l WHERE l.project=?1 AND l.fact=?2 AND (l.audience & ?4)!=0
           AND (l.topic='' OR NOT EXISTS(
             SELECT 1 FROM facts c JOIN live x ON x.fact=c.id
             WHERE c.project=l.project AND c.topic=l.topic AND c.id!=l.fact AND (x.audience & ?4)!=0))
         ORDER BY l.agent,l.source LIMIT 1")?.query_row(params![project,id,a.name(),bit(a)],
        |r|Ok(Hit{reference:Reference{id:r.get(0)?,version:r.get(1)?,source:r.get(2)?},body:r.get(3)?,own:r.get(4)?,replaces:None})).optional()?;
    Ok(h.filter(|h| !unsafe_text(&h.body)))
}

fn contains_label(text: &str, label: &str) -> bool {
    if !label.is_ascii() {
        return text.contains(label)
            || (label.bytes().any(|b| b.is_ascii_alphanumeric())
                && crate::text::mixed_phrase(text).contains(&crate::text::mixed_phrase(label)));
    }
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    text.match_indices(label).any(|(i, _)| {
        !text.as_bytes()[..i].last().is_some_and(word)
            && !text.as_bytes().get(i + label.len()).is_some_and(word)
    })
}

/// A native quotation may locate a prior task. Only facts from the same live,
/// authorized source can benefit. Ambiguous task matches are not used.
fn quoted_task(db: &Connection, key: &str, a: Agent, text: &str) -> Result<Option<BTreeSet<i64>>> {
    let mut q=db.prepare_cached("SELECT DISTINCT main.source,s.family FROM quoted_prompts q
      JOIN sections s ON s.origin=q.origin JOIN live main ON main.oid=q.origin
      WHERE q.digest=? AND main.project=? AND (main.audience & ?)!=0 AND s.kind='preference' AND s.family<>'' LIMIT 2")?;
    let found = q
        .query_map(params![crate::text::phrase_key(text), key, bit(a)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if found.is_empty() {
        return Ok(None);
    }
    if found.len() != 1 {
        return Ok(Some(BTreeSet::new()));
    }
    let (source, family) = &found[0];
    let mut siblings=db.prepare_cached("SELECT l.fact FROM sections s JOIN live l ON l.oid=s.origin
       WHERE s.family=? AND s.kind<>'preference' AND l.project=? AND l.source=? AND (l.audience & ?)!=0 LIMIT 65")?;
    let ids = siblings
        .query_map(params![family, key, source, bit(a)], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    Ok(Some(ids))
}

pub(crate) fn candidates(
    db: &Connection,
    p: &Project,
    a: Agent,
    text: &str,
    limits: Option<&Limits>,
) -> Result<Vec<Hit>> {
    let auto = limits.is_some();
    let raw = prefix_chars(text.trim(), 1024);
    let folded = search_form(raw);
    let text = folded.as_ref();
    let original = if auto { query_terms(text) } else { terms(text) };
    let states = if auto {
        crate::text::status_codes(text)
    } else {
        BTreeSet::new()
    };
    let symbols = crate::text::symbols(text);
    let attribute = crate::text::requested_attribute(text);
    if original.is_empty() {
        return Ok(Vec::new());
    }
    let mut aliases = BTreeSet::new();
    let mut groups = vec![];
    let lc = text.to_lowercase();
    let qualified = crate::text::dotted_names(&lc);
    let missing = crate::text::missing_subjects(&lc);
    // For conditional yes/no questions favor evidence that also mentions
    // the requested action, not merely the condition at the start.
    let asks_about = lc
        .trim_end_matches(['?', '？', '。'])
        .strip_suffix(['吗', '么'])
        .and_then(|q| q.char_indices().rev().nth(1).map(|(i, _)| &q[i..]))
        .filter(|w| original.contains(*w) && !w.is_ascii());
    let durations = crate::text::durations(&lc);
    let asks_duration = ["多久", "多长时间", "几秒", "多少秒", "how long"]
        .iter()
        .any(|w| lc.contains(w));
    let codes = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| word.len() >= 5 && word.bytes().all(|b| b.is_ascii_uppercase()))
        .map(str::to_ascii_lowercase)
        .collect::<BTreeSet<_>>();
    aliases.extend(durations.iter().map(|n| n.to_string()));
    for (base, others) in &p.aliases {
        let labels = std::iter::once(base)
            .chain(others)
            .map(|s| search_form(s).to_lowercase())
            .collect::<Vec<_>>();
        let triggers = labels
            .iter()
            .filter(|v| contains_label(&lc, v))
            .flat_map(|v| terms(v))
            .collect::<BTreeSet<_>>();
        if !triggers.is_empty() {
            aliases.extend(labels.iter().flat_map(|s| terms(s)));
            groups.push((triggers, labels));
        }
    }
    // A numbered identifier must be present even when thousands of records share
    // the generic terms around it. This also bounds ranking work for common CJK words.
    let ids = original
        .iter()
        .filter(|w| {
            w.is_ascii()
                && w.bytes().any(|c| c.is_ascii_digit())
                && w.bytes().any(|c| c.is_ascii_alphabetic())
                && !aliases.contains(*w)
        })
        .collect::<Vec<_>>();
    let q = if ids.is_empty() {
        original
            .iter()
            .chain(aliases.iter())
            .take(48)
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(" OR ")
    } else {
        ids.iter()
            .take(8)
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let project = p.key();
    // Codex preferences often quote an old question. They are useful for
    // preference queries but do not establish the answer to that question.
    let preferences = !auto
        || [
            "偏好",
            "我之前",
            "我要求",
            "我说过",
            "习惯",
            "格式",
            "称呼",
            "约定",
            "preference",
            "prefer ",
            "style guide",
        ]
        .iter()
        .any(|cue| lc.contains(cue));
    let related = if !preferences && a != Agent::Codex {
        quoted_task(db, &project, a, text)?
    } else {
        None
    };
    let definition = [
        "什么叫",
        "是啥",
        "是什么",
        "含义",
        "什么不同",
        "有什么区别",
        "怎么区分",
        "是什么含义",
        "分别是什么",
        "定义",
        "what is",
        "explain ",
    ]
    .iter()
    .any(|v| lc.contains(v));
    let surface = lc
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| s.len() > 1 && original.contains(*s))
        .collect::<BTreeSet<_>>();
    let names = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| {
            s.len() >= 4
                && s.starts_with(|c: char| c.is_ascii_uppercase())
                && s.bytes().skip(1).all(|b| b.is_ascii_lowercase())
        })
        .map(str::to_ascii_lowercase)
        .filter(|s| original.contains(s))
        .collect::<Vec<_>>();
    let mut stmt = db.prepare_cached(
        "SELECT l.fact,words.rank,words.labels, EXISTS(SELECT 1 FROM sections s WHERE s.origin=l.oid AND s.kind='knowledge') FROM words CROSS JOIN live l ON l.oid=words.rowid
         WHERE words MATCH ?1 AND words.rank MATCH 'bm25(4.0, 1.0)'
           AND l.project=?2 AND (l.audience & ?3)!=0
           AND (?4 OR l.agent<>'codex' OR NOT EXISTS(SELECT 1 FROM sections s WHERE s.origin=l.oid AND s.kind='preference'))
           AND (?5='' OR l.agent<>?5)
         ORDER BY words.rank LIMIT 48",
    )?;
    let mut seen = BTreeSet::new();
    let mut scored = vec![];
    let mut answers_condition = BTreeSet::new();
    for item in stmt.query_map(
        params![
            q,
            project,
            bit(a),
            preferences,
            if auto { a.name() } else { "" }
        ],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
            ))
        },
    )? {
        let (id, bm, title, knowledge) = item?;
        if !seen.insert(id) || related.as_ref().is_some_and(|ids| !ids.contains(&id)) {
            continue;
        }
        let Some(h) = load_hit(db, &project, a, id)? else {
            continue;
        };
        if auto && h.own {
            continue;
        }
        let content = if h.reference.source == "codex" {
            crate::text::codex_content(&h.body)
        } else {
            &h.body
        };
        let folded = search_form(content);
        let content = folded.as_ref();
        let features = terms(content);
        if auto && !ids.is_empty() && !ids.iter().any(|x| features.contains(*x)) {
            continue;
        }
        let lower = content.to_lowercase();
        if !crate::text::status_evidence(&lower, &states)
            || (auto
                && symbols
                    .iter()
                    .any(|s| s.starts_with('@') && !contains_label(&lower, s)))
        {
            continue;
        }
        if auto
            && missing
                .iter()
                .any(|subject| crate::text::requires_present(&lower, subject))
        {
            continue;
        }
        let same_absence =
            !missing.is_empty() && !missing.is_disjoint(&crate::text::missing_subjects(&lower));
        let spans = if asks_duration || !durations.is_empty() {
            crate::text::durations(&lower)
        } else {
            BTreeSet::new()
        };
        let same_duration = durations.intersection(&spans).count();
        let code_anchors = codes.intersection(&features).count();
        let direct = lower.contains(&lc);
        let exact_name =
            !qualified.is_empty() && qualified.iter().all(|name| contains_label(&lower, name));
        if auto && !qualified.is_empty() && !exact_name {
            continue;
        }
        let mut matched = original.intersection(&features).collect::<BTreeSet<_>>();
        let literal = matched.len();
        // Plastic Memory indexes titles together with tags. A strong title match
        // must be corroborated by evidence in the body or native summary.
        let dsh_title = h.reference.source == "dsh"
            && literal >= 2
            && original.len() >= 3
            && original
                .iter()
                .all(|term| title.split_whitespace().any(|v| v == term));
        let literal_words = surface.iter().filter(|s| features.contains(**s)).count();
        let exact_symbols = symbols.iter().filter(|s| contains_label(&lower, s)).count();
        let mut concepts = 0;
        let mut title_match = false;
        let mut bridged = 0;
        // One matching synonym covers just its own phrase in the query. Never count
        // the same term again, or a partial bigram from a different alias group.
        for (triggers, labels) in &groups {
            if labels.iter().any(|v| contains_label(&lower, v)) {
                matched.extend(original.intersection(triggers));
                concepts += 1;
                // A compound retaining an acronym needs a second literal anchor.
                if triggers.is_disjoint(&features)
                    || (literal_words >= 2 && !triggers.is_subset(&features))
                {
                    bridged += 1;
                }
            } else if !title_match
                && h.reference.source == "codex"
                && !title.is_empty()
                && labels.iter().any(|v| contains_label(&title, v))
            {
                title_match = true;
            }
        }
        // A verified single-digit status is absent from the lexical terms.
        let short_status = states.len() == 1 && states.first().is_some_and(|n| n.len() == 1);
        let overlap = matched.len() + usize::from(short_status && matched.len() >= 2);
        // A single CamelCase word and its subwords count as one topic signal.
        let independent = literal_words + matched.iter().filter(|s| !s.is_ascii()).count();
        if related.is_some() && independent < 2 {
            continue;
        }
        if auto && !attribute.is_empty() && !matched.iter().any(|term| attribute.contains(*term)) {
            continue;
        }
        let required = (original.len() * 2).div_ceil(3).min(6);
        let mixed_phrase = literal >= 4
            && literal_words > 0
            && original
                .intersection(&features)
                .filter(|term| !term.is_ascii())
                .count()
                >= 3;
        let numbers = surface
            .iter()
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()) && features.contains(**s))
            .count();
        let identified = exact_symbols > 0
            && exact_symbols == symbols.len()
            && names.iter().all(|x| features.contains(x));
        // Translated terms can establish relevance without literal spelling overlap.
        // A task heading can support a body match, never qualify on its own.
        let bilingual = (bridged > 0 && concepts >= 2 && overlap >= 3 && original.len() >= 5)
            || (knowledge
                && definition
                && bridged > 0
                && independent >= 2
                && surface
                    .iter()
                    .any(|name| name.len() >= 4 && features.contains(*name)))
            || (bridged >= 2 && overlap >= 2 && original.len() >= 4 && attribute.is_empty())
            || (title_match
                && bridged >= 1
                && overlap >= 1
                && original.len() >= 4
                && attribute.is_empty());
        let named = literal >= 2
            && overlap >= 3
            && concepts >= 1
            && names.iter().any(|n| features.contains(n));
        let code_words = original.iter().filter(|s| s.is_ascii()).count();
        let versioned_pair =
            !ids.is_empty() && literal >= 4 && surface.iter().any(|s| s.len() >= 4);
        let code_match = (code_words >= 3 || (code_words >= 2 && versioned_pair))
            && original
                .iter()
                .filter(|s| s.is_ascii())
                .all(|s| features.contains(s));
        let task_evidence =
            related.is_some() && (overlap >= 3 || concepts >= 2 || (overlap >= 2 && literal >= 1));
        if auto
            && !(direct
                || overlap >= required
                || identified
                || exact_name
                || dsh_title
                || (same_absence && literal >= 2)
                || (same_duration > 0 && (same_duration >= 2 || overlap >= 2))
                || (code_anchors > 0 && concepts > 0 && overlap >= 2)
                || mixed_phrase
                || bilingual
                || named
                || code_match
                || task_evidence)
        {
            continue;
        }
        if auto
            && same_absence
            && asks_about.is_some_and(|w| features.contains(w))
            && exact_symbols == symbols.len()
        {
            answers_condition.insert(id);
        }
        let score = overlap * 8
            + literal * 2
            + usize::from(knowledge && definition) * 20
            + usize::from(title_match) * 5
            + usize::from(direct) * 32
            + usize::from(dsh_title) * 20
            + usize::from(same_absence) * 15
            + code_anchors * 20
            + same_duration * 20
            + usize::from(asks_duration && !spans.is_empty()) * 14
            + numbers * 18
            + exact_symbols * 20
            + concepts * 3
            + usize::from(
                exact_symbols > 0 && features.contains("true") && features.contains("false"),
            ) * 18;
        scored.push((score, bm, h, exact_symbols));
    }
    if !answers_condition.is_empty() {
        scored.retain(|row| answers_condition.contains(&row.2.reference.id));
    }
    scored.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| x.1.total_cmp(&y.1))
            .then_with(|| x.2.reference.id.cmp(&y.2.reference.id))
    });
    // A broad query can match an entire project. Abstain instead of selecting two
    // arbitrary rows with the same evidence. Explicit lookup still returns hits.
    if auto
        && scored.len() >= 12
        && scored[0].0 == scored[11].0
        && (scored[0].1 - scored[11].1).abs() <= scored[0].1.abs() * 0.05
    {
        return Ok(vec![]);
    }
    // Keep the full source sentence. When comparable evidence exists, prefer
    // a shorter whole note over a large result containing incidental vocabulary.
    if let Some(l) = limits
        && l.preferred_auto > 0
        && scored.len() > 1
    {
        let target = l.preferred_auto.min(l.auto);
        let best = &scored[0];
        if token_count(&best.2.render(), l.token_meter) > target
            && let Some((i, _)) = scored.iter().enumerate().skip(1).take(7).find(|(_, r)| {
                r.3 >= best.3
                    && r.0 * 2 >= best.0
                    && (r.1 <= best.1
                        || (best.3 > 0 && r.0 * 10 >= best.0 * 7 && r.1 <= best.1 * 0.7))
                    && token_count(&r.2.render(), l.token_meter) <= target
            })
        {
            scored[..=i].rotate_right(1);
        }
    }
    Ok(scored.into_iter().map(|x| x.2).collect())
}

/// Retrieve complementary findings only for distinct questions about the same task.
pub(crate) fn supplement(
    db: &Connection,
    p: &Project,
    a: Agent,
    text: &str,
    first: &Hit,
) -> Result<Option<Hit>> {
    if first.reference.source != "codex" {
        return Ok(None);
    }
    let folded = search_form(text);
    let text = folded.trim_end_matches(['?', '？', '。', '!', '！']);
    let Some((start, end)) = text.rsplit_once(['，', ',', '；', ';', '?', '？']) else {
        return Ok(None);
    };
    if start.trim().is_empty() || end.trim().is_empty() {
        return Ok(None);
    }
    let question = end.to_lowercase();
    let asks = |part: &str| {
        [
            "怎么",
            "什么",
            "多少",
            "是否",
            "哪里",
            "如何",
            "会不会",
            "吗",
            "哪个",
            "哪些",
            "为什么",
            "啥",
            "why ",
            "how ",
            "what ",
            "does ",
            "will ",
        ]
        .iter()
        .any(|cue| part.contains(cue))
    };
    if !asks(&question) || !asks(&start.to_lowercase()) {
        return Ok(None);
    }
    let mut stmt=db.prepare_cached(
        "SELECT DISTINCT other.fact FROM live main
         JOIN sections first ON main.oid=first.origin
         JOIN sections second ON second.family=first.family
         JOIN live other ON other.oid=second.origin AND other.project=main.project AND other.source=main.source
         WHERE main.project=?1 AND main.fact=?2 AND main.agent='codex' AND (main.audience & ?3)!=0
         AND first.family<>'' AND first.kind<>'preference' AND second.kind<>'preference'
         AND other.fact<>main.fact AND (other.audience & ?3)!=0 ORDER BY other.fact LIMIT 17")?;
    let key = p.key();
    let ids = stmt
        .query_map(params![key, first.reference.id, bit(a)], |row| {
            row.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() || ids.len() > 16 {
        return Ok(None);
    }
    let before = search_form(crate::text::codex_content(&first.body)).to_lowercase();
    let states = crate::text::status_codes(end);
    let novel = query_terms(end)
        .difference(&terms(&before))
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut answer = None;
    for id in ids {
        let Some(h) = load_hit(db, &key, a, id)? else {
            continue;
        };
        if h.own || h.reference.source != "codex" {
            continue;
        }
        let content = search_form(crate::text::codex_content(&h.body)).to_lowercase();
        if !crate::text::status_evidence(&content, &states) {
            continue;
        }
        let direct = novel.intersection(&terms(&content)).count();
        let mut additional = false;
        for (word, alts) in &p.aliases {
            let group = std::iter::once(word)
                .chain(alts)
                .map(|s| search_form(s).to_lowercase())
                .collect::<Vec<_>>();
            let present = |s: &str| group.iter().any(|w| contains_label(s, w));
            if present(&question) && present(&content) && !present(&before) {
                additional = true;
                break;
            }
        }
        if direct >= 2 || additional {
            if answer.is_some() {
                return Ok(None);
            }
            answer = Some(h);
        }
    }
    Ok(answer)
}

fn page(hit: &Hit, index: usize, limit: usize, meter: Meter) -> Option<String> {
    let mut tail = hit.body.as_str();
    let mut page = 1;
    let marker = hit.marker();
    if index == 0 || limit == 0 {
        return None;
    }
    loop {
        let header = format!("{marker} p{page} ");
        if token_count(&format!("{header}{tail}"), meter) <= limit {
            return (index == page).then(|| format!("{header}{tail}"));
        }
        let more = format!(" …[p{}]", page + 1);
        let room =
            limit.saturating_sub(token_count(&header, meter) + token_count(&more, meter) + 2);
        let mut fragment = bounded(tail, room, meter);
        while !fragment.is_empty()
            && token_count(&format!("{header}{fragment}{more}"), meter) > limit
        {
            fragment.pop();
        }
        if fragment.is_empty() {
            return None;
        }
        if index == page {
            return Some(format!("{header}{fragment}{more}"));
        }
        page += 1;
        tail = &tail[fragment.len()..];
    }
}

impl Store {
    /// Deliberate user lookup is still constrained by the target's project and budget.
    pub fn lookup(
        &mut self,
        cfg: &Config,
        cwd: &std::path::Path,
        agent: Agent,
        query: &str,
        id: Option<i64>,
        page_no: usize,
    ) -> Result<String> {
        let p = cfg.resolve(cwd, agent)?;
        let project = p.key();
        let limit = cfg.limits.manual;
        let meter = cfg.limits.meter_for(agent);
        let tx = self.db.transaction()?;
        ensure!(
            crate::store::policy_matches(&tx, &cfg.signature())?,
            "sync required"
        );
        let mut output = String::new();
        if let Some(id) = id {
            if let Some(hit) = load_hit(&tx, &project, agent, id)?
                && let Some(s) = page(&hit, page_no, limit, meter)
            {
                remember_delivery(&tx, &project, agent, id)?;
                output = s;
            }
        } else {
            for hit in candidates(&tx, p, agent, query, None)?.into_iter().take(5) {
                let Some(s) = page(&hit, 1, limit.min(150), meter) else {
                    continue;
                };
                let next = if output.is_empty() {
                    s
                } else {
                    format!("{output}\n{s}")
                };
                if token_count(&next, meter) > limit {
                    continue;
                }
                remember_delivery(&tx, &project, agent, hit.reference.id)?;
                output = next;
            }
        }
        tx.commit()?;
        Ok(output)
    }
}
