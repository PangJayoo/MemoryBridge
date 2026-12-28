//! Optional Chinese-English dictionary. Only a confirmed local term can add evidence.
use crate::config::Agent;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default)]
pub(crate) struct Glosses {
    entries: BTreeMap<String, Vec<Definition>>,
    common: BTreeSet<String>,
}
struct Definition {
    groups: Vec<Vec<String>>,
    technical: bool,
}

fn variants(word: &str) -> Vec<String> {
    let mut forms = vec![
        word.into(),
        format!("{word}s"),
        format!("{word}ed"),
        format!("{word}ing"),
    ];
    if word.len() >= 4 {
        forms.extend([
            format!("{word}al"),
            format!("{word}ly"),
            format!("{word}ion"),
            format!("{word}or"),
            format!("{word}y"),
        ]);
    }
    if let Some(stem) = word.strip_suffix('e') {
        forms.extend([
            format!("{word}d"),
            format!("{stem}ing"),
            format!("{stem}ion"),
        ]);
    }
    if let Some(stem) = word.strip_suffix('y') {
        forms.extend([format!("{stem}ies"), format!("{stem}ied")]);
    }
    if let Some(stem) = word.strip_suffix("ing").filter(|s| s.len() >= 4) {
        forms.extend([stem.into(), format!("{stem}e")]);
    }
    if word.len() >= 5 {
        forms.extend([format!("{word}ize"), format!("{word}ized")]);
    }
    forms.retain(|s| !matches!(s.as_str(), "including" | "using" | "related" | "being"));
    forms
}

pub(crate) fn compatible(query: &str, body: &str) -> bool {
    for n in query.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
            && !crate::search::contains_label(body, n)
        {
            return false;
        }
    }
    if !crate::text::missing_subjects(query).is_empty()
        && crate::text::status_codes(query).is_empty()
        && crate::text::missing_subjects(body).is_empty()
        && !["查不到", "找不到", "看不见", "不存在", "没有了", "丢失"]
            .iter()
            .any(|w| body.contains(w))
        && ![
            "missing",
            "absent",
            "gone",
            "does not exist",
            "no longer",
            "removed",
            "lost",
            "not found",
        ]
        .iter()
        .any(|w| crate::search::contains_label(body, w))
    {
        return false;
    }
    true
}

pub(crate) fn chunks(text: &str) -> BTreeSet<String> {
    let mut query = BTreeSet::new();
    for phrase in text.split(|c| !matches!(c, '\u{3400}'..='\u{9fff}')) {
        let chars = phrase.chars().collect::<Vec<_>>();
        for n in 2..=6 {
            for span in chars.windows(n) {
                query.insert(span.iter().collect());
                if query.len() >= 256 {
                    return query;
                }
            }
        }
    }
    query
}
/// Resolve competing segmentations before using translations. Prefer
/// larger spans and domain entries. UTF-8 byte ranges never overlap.
fn segment(text: &str, known: &BTreeMap<String, bool>) -> BTreeSet<String> {
    if known.is_empty() {
        return BTreeSet::new();
    }
    let mut offsets = text.char_indices().map(|(i, _)| i).collect::<Vec<_>>();
    offsets.push(text.len());
    let mut route = vec![(0usize, 0usize); offsets.len()];
    for i in (0..offsets.len() - 1).rev() {
        route[i] = (route[i + 1].0, i + 1);
        for j in i + 2..(i + 7).min(offsets.len()) {
            let key = &text[offsets[i]..offsets[j]];
            if let Some(&technical) = known.get(key) {
                let score = route[j].0 + (j - i).pow(2) + 2 * usize::from(technical);
                if score > route[i].0 {
                    route[i] = (score, j);
                }
            }
        }
    }
    let mut result = BTreeSet::new();
    let mut i = 0;
    while i + 1 < offsets.len() {
        let j = route[i].1;
        if j > i + 1 {
            result.insert(text[offsets[i]..offsets[j]].to_owned());
        }
        i = j;
    }
    result
}

impl Glosses {
    pub fn read(
        db: &Connection,
        project: &str,
        agent: Agent,
        text: &str,
        scopes: &[String],
    ) -> Result<Self> {
        let Some(home) = db.path().and_then(|s| Path::new(s).parent()) else {
            return Ok(Self::default());
        };
        let path = home.join("language.sqlite");
        if !path.is_file() {
            return Ok(Self::default());
        }
        ensure!(
            !path.is_symlink() && path.metadata()?.len() <= 32 * 1024 * 1024,
            "invalid lexicon file"
        );
        let query = chunks(&crate::lexicon::content(text));
        if query.is_empty() {
            return Ok(Self::default());
        }
        let lang = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        lang.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
        ensure!(lang.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='dictionary')",[],|r|r.get::<_,bool>(0))?,"missing dictionary");
        let mut lookup=lang.prepare("SELECT zh,en,technical FROM dictionary WHERE zh IN (SELECT value FROM json_each(?)) ORDER BY technical DESC,length(zh) DESC LIMIT 96")?;
        let mut known = BTreeMap::<String, bool>::new();
        let mut rows = vec![];
        let mut options = BTreeSet::new();
        for row in lookup.query_map([serde_json::to_string(&query)?], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })? {
            let (zh, en, technical) = row?;
            if !query.contains(&zh) || en.len() > 74 {
                continue;
            }
            let parts = en.split(' ').collect::<Vec<_>>();
            if parts.len() > if technical { 3 } else { 1 }
                || parts.iter().any(|s| {
                    !(3..=24).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_lowercase())
                })
            {
                continue;
            }
            let groups = parts.into_iter().map(variants).collect::<Vec<_>>();
            options.extend(groups.iter().flatten().cloned());
            *known.entry(zh.clone()).or_default() |= technical;
            rows.push((zh, groups, technical));
        }
        if options.is_empty() {
            return Ok(Self::default());
        }
        let available = crate::lexicon::frequencies(db, project, agent, scopes, options)?;
        let mut result = Self::default();
        result.common.extend(
            available
                .iter()
                .filter(|(_, n)| **n > 8)
                .map(|(k, _)| k.clone()),
        );
        let selected = segment(text, &known);
        for (zh, mut groups, technical) in rows {
            if !selected.contains(&zh) {
                continue;
            }
            for part in &mut groups {
                part.retain(|w| available.contains_key(w));
            }
            if groups.iter().all(|x| !x.is_empty()) {
                result
                    .entries
                    .entry(zh)
                    .or_default()
                    .push(Definition { groups, technical });
            }
        }
        Ok(result)
    }
    pub fn expansions(&self) -> impl Iterator<Item = String> + '_ {
        self.entries
            .values()
            .flatten()
            .flat_map(|d| d.groups.iter().flatten())
            .cloned()
    }
    pub fn supports(&self, condition: &BTreeSet<String>, body: &BTreeSet<String>) -> bool {
        self.entries.iter().any(|(zh, options)| {
            !crate::text::terms(zh).is_disjoint(condition)
                && options.iter().any(|d| {
                    d.groups.iter().all(|part| {
                        part.iter()
                            .any(|w| body.contains(w) && !self.common.contains(w))
                    })
                })
        })
    }
    /// A multi-word gloss consumes one concept. Each byte range of the
    /// question and each target word can contribute to at most one concept.
    pub fn score(&self, text: &str, body: &BTreeSet<String>, lower: &str) -> (usize, usize) {
        let mut occupied = vec![false; text.len()];
        let mut used = BTreeSet::<&String>::new();
        let mut matched = Vec::new();
        let mut required = Vec::new();
        let mut subjects = 0;
        for (key, entries) in &self.entries {
            if lower.contains(key) {
                continue;
            }
            if !self.entries.keys().any(|k| k != key && k.contains(key)) {
                subjects += 1;
                if entries.iter().any(|e| e.technical) {
                    required.push(key);
                }
            }
            for entry in entries {
                let Some(words) = entry
                    .groups
                    .iter()
                    .map(|alts| alts.iter().find(|w| body.contains(*w)))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let points = if entry.technical { 10 } else { 5 }
                    + usize::from(key.chars().count() >= 3) * 2
                    + 3 * (words.len() - 1);
                let common = words.iter().all(|w| self.common.contains(*w));
                matched.push((points, key, words, common));
            }
        }
        matched.sort_by_key(|(n, _, _, _)| std::cmp::Reverse(*n));
        let mut score = 0;
        let mut concepts: usize = 0;
        let mut specific = false;
        for (points, key, words, common) in matched {
            if words.iter().any(|w| used.contains(*w)) {
                continue;
            }
            let Some((i, _)) = text
                .match_indices(key)
                .find(|(i, _)| !occupied[*i..*i + key.len()].contains(&true))
            else {
                continue;
            };
            occupied[i..i + key.len()].fill(true);
            specific |= !common;
            used.extend(words);
            concepts += 1;
            score += points;
        }
        if !specific || concepts == 0 {
            return (0, 0);
        }
        if concepts < 3
            && crate::text::status_codes(text).is_empty()
            && (subjects > concepts * 2
                || required.iter().any(|key| {
                    text.match_indices(key.as_str())
                        .all(|(i, _)| !occupied[i..i + key.len()].contains(&true))
                }))
        {
            return (0, 0);
        }
        // Two co-located glosses are stronger than incidental document-wide overlap.
        if concepts >= 2
            && lower
                .split_whitespace()
                .zip(lower.split_whitespace().skip(1))
                .any(|(a, b)| {
                    let clean = |c: char| !c.is_ascii_alphabetic();
                    let (a, b) = (a.trim_matches(clean), b.trim_matches(clean));
                    a != b
                        && used.iter().any(|w| w.as_str() == a)
                        && used.iter().any(|w| w.as_str() == b)
                })
        {
            score += 4;
        }
        (concepts, score + concepts.saturating_sub(2) * 4)
    }
}

/// Adjust ties only when a question names the same identifier in multiple
/// notes. Never let a translation override better literal coverage.
pub(crate) fn ambiguous(
    glossary: &Glosses,
    query: &str,
    hits: &mut Vec<crate::search::Hit>,
) -> bool {
    if hits.len() < 2 || hits[0].external {
        return false;
    }
    let symbols = crate::text::symbols(query);
    let original = crate::text::query_terms(query);
    let lower = query.to_lowercase();
    let mut alternatives = Vec::new();
    let mut heads = vec![];
    let mut literal_topic = false;
    for (i, h) in hits.iter().take(6).enumerate() {
        if h.external {
            continue;
        }
        let body = crate::text::codex_content(&h.body);
        let lc = crate::text::search_form(body).to_lowercase();
        if symbols
            .iter()
            .any(|s| !crate::search::contains_label(&lc, s))
            || !compatible(&lower, &lc)
        {
            continue;
        }
        let words = crate::text::terms(body);
        let exact = original.intersection(&words).count();
        let (concepts, points) = glossary.score(&lower, &words, &lc);
        literal_topic |= original.intersection(&words).any(|t| !t.is_ascii());
        if symbols
            .iter()
            .any(|s| crate::search::starts_with_word(lc.trim_start_matches(['\x60', '*']), s))
        {
            heads.push(i);
        }
        alternatives.push((i, exact, concepts, points));
    }
    let Some(&(0, exact, _, prior)) = alternatives.first() else {
        return false;
    };
    alternatives.retain(|&(_, count, _, _)| count >= exact);
    alternatives.sort_by_key(|r| std::cmp::Reverse(r.3));
    if let Some(&(index, _, n, points)) = alternatives.first()
        && n >= 2
        && (index == 0 || points >= prior + 5)
        && alternatives.get(1).is_none_or(|r| points >= r.3 + 3)
    {
        hits[..=index].rotate_right(1);
        hits.truncate(1);
        return false;
    }
    if !literal_topic
        && alternatives.len() >= 2
        && original.iter().filter(|w| !w.is_ascii()).count() >= 2
        && symbols.len() == 1
        && alternatives.iter().all(|r| r.2 < 2 && r.1 == exact)
    {
        if let [i] = heads.as_slice() {
            hits[..=*i].rotate_right(1);
            hits.truncate(1);
        } else {
            return true;
        }
    }
    false
}
