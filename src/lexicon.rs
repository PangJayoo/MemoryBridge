//! Derived, reversible vocabulary. The original note remains the only deliverable.
use crate::{
    config::Agent,
    native::Record,
    store::bit,
    text::{codex_content, search_form, terms, unsafe_text},
};
use anyhow::Result;
use regex::Regex;
use rusqlite::{Connection, Transaction, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

pub(crate) fn index(tx: &Transaction, oid: i64, r: &Record, original: bool) -> Result<()> {
    tx.prepare_cached("INSERT OR REPLACE INTO provenance VALUES(?,?,?)")?
        .execute(params![oid, r.scope.key, r.scope.label])?;
    if original && !matches!(r.section, Some((_, "preference"))) {
        derive(tx, oid, &r.body)?;
    }
    Ok(())
}

fn compact_label(s: &str) -> String {
    s.trim()
        .trim_matches(['"', '\x60', '“', '”', '「', '」'])
        .trim()
        .to_lowercase()
}

fn pairs(body: &str) -> BTreeSet<(String, String, &'static str)> {
    static EXPLICIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ix)
        ([a-z][a-z0-9_.-]{1,63}|[\p{Han}]{2,12}?)
        [\s\x60"”」]*(?:又称|也叫|又叫|又名|别名(?:为|是)?|简称(?:为)?|缩写(?:为|是)?|英文名(?:为|是)?|英文叫|aka\b|also\s+called\b|short\s+for\b|stands\s+for\b)
        [\s:\x60"“「]*([a-z][a-z0-9_.-]{1,63}|[\p{Han}]{2,12})
    "#).unwrap()
    });
    static PARENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)([a-z][a-z0-9_.-]{1,63}|[\p{Han}]{2,10})[\x60\s]*\([\x60\s]*([a-z][a-z0-9_.-]{1,63}(?: [a-z][a-z0-9-]{1,24}){0,3}|[\p{Han}]{2,10})[\x60\s]*\)").unwrap()
    });
    static SYMBOL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?-u:\b)[A-Za-z][a-zA-Z0-9_]{3,78}(?-u:\b)").unwrap());
    let mut out = BTreeSet::new();
    let folded = search_form(codex_content(body));
    let add = |out: &mut BTreeSet<_>, a: &str, b: &str, k: &'static str| {
        let a = compact_label(a);
        let b = compact_label(b);
        if a == b
            || a.len() < 2
            || b.len() < 2
            || unsafe_text(&a)
            || unsafe_text(&b)
            || [&a, &b].iter().any(|s| {
                [
                    "不是",
                    "不要",
                    "不叫",
                    "取消",
                    "旧称",
                    "并非",
                    "不再",
                    "不能",
                    "并不",
                    "不应",
                    "误称",
                    "不宜",
                    "例如",
                    "包括",
                    "仅供",
                    "如果",
                    "默认",
                    "已废弃",
                ]
                .iter()
                .any(|x| s.contains(x))
            })
        {
            return;
        }
        if terms(&a).is_empty() || terms(&b).is_empty() {
            return;
        }
        out.insert((a.clone(), b.clone(), k));
        out.insert((b, a, k));
    };
    for found in EXPLICIT.captures_iter(&folded).take(12) {
        let prefix = folded[..found.get(0).unwrap().start()]
            .trim_end()
            .to_lowercase();
        if ["并非", "不能", "不是", "不要", "不再", "not", "never"]
            .iter()
            .any(|x| prefix.ends_with(x))
        {
            continue;
        }
        add(&mut out, &found[1], found[2].trim_end_matches('.'), "alias");
    }
    for found in PARENS.captures_iter(&folded).take(12) {
        let (a, b) = (&found[1], &found[2]);
        if a.is_ascii() != b.is_ascii() {
            let (latin, han) = if a.is_ascii() { (a, b) } else { (b, a) };
            if !han.starts_with([
                '先', '当', '在', '有', '可', '已', '只', '由', '未', '不', '如', '按', '将', '若',
                '第',
            ]) && !han.contains(['则', '时', '后'])
                && !latin.contains(' ')
                && latin.len() >= 3
                && !han.starts_with(['一', '两', '三'])
                && (latin.chars().any(|c| c.is_ascii_uppercase()) || latin.contains('_'))
            {
                add(&mut out, a, b, "gloss");
            }
        } else if a.is_ascii()
            && (initials(a).as_deref() == Some(&b.to_ascii_lowercase())
                || initials(b).as_deref() == Some(&a.to_ascii_lowercase()))
        {
            add(&mut out, a, b, "alias");
        }
    }
    for symbol in SYMBOL.find_iter(&folded).take(80) {
        let s = symbol.as_str();
        if let Some(short) = initials(s)
            && short.len() >= 2
            && short.len() <= 6
            && !s.contains('_')
        {
            out.insert((short, s.to_ascii_lowercase(), "short"));
        }
        if s.contains('_') && !s.starts_with('_') && !s.ends_with('_') {
            let joined = s.replace('_', "");
            if joined.len() >= 6 {
                add(&mut out, &joined, s, "spelling");
            }
        }
    }
    out
}

fn initials(s: &str) -> Option<String> {
    if s.contains(' ') {
        return Some(
            s.split_whitespace()
                .filter_map(|x| x.chars().next())
                .collect::<String>()
                .to_ascii_lowercase(),
        );
    }
    let caps = s
        .chars()
        .zip(std::iter::once(' ').chain(s.chars()))
        .filter(|(c, prev)| c.is_ascii_uppercase() && !prev.is_ascii_uppercase())
        .map(|(c, _)| c)
        .collect::<String>();
    (caps.len() >= 2
        && caps.len() < s.len()
        && s.as_bytes()[0].is_ascii_uppercase()
        && s.chars().any(|c| c.is_ascii_lowercase()))
    .then(|| caps.to_ascii_lowercase())
}

/// Index complete native phrases and symbols, separate from the FTS bigrams.
/// A phrase may contribute context without claiming two labels are synonyms.
fn lexemes(body: &str) -> BTreeMap<String, &'static str> {
    static RUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Han}]+|[a-zA-Z_][a-zA-Z0-9_]{1,79}").unwrap());
    static JOIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"之前|之后|通过|执行时|同时|已经|如果|可以|默认|仅当|表示|相关|需要|使用|存在|可能|以及|没有|进行|实际|(?:的|是|与|和|在|为|用|按|由|有|或|也|以|则|不|需|及|到|对|时|且|后|等|将|可|先|再|上|才|已|了|要|把|但|使|仍|会|仅|应|于|被|如|给|去|让|这|里|该|就|并|从|比|若)").unwrap()
    });
    let input = search_form(codex_content(body));
    let mut result = BTreeMap::new();
    for run in RUN.find_iter(&input) {
        let term = run.as_str();
        if term.is_ascii() {
            let code = term.contains('_')
                || term.bytes().any(|b| b.is_ascii_digit())
                || term.bytes().filter(|c| c.is_ascii_uppercase()).count() >= 2
                || term
                    .as_bytes()
                    .windows(2)
                    .any(|v| v[0].is_ascii_lowercase() && v[1].is_ascii_uppercase());
            if code && term.len() >= 2 && term.len() < 72 {
                result.insert(term.to_ascii_lowercase(), "symbol");
            }
        } else {
            for phrase in JOIN.split(term) {
                if (2..=8).contains(&phrase.chars().count()) {
                    result.insert(phrase.to_string(), "phrase");
                }
            }
        }
        if result.len() >= 96 {
            break;
        }
    }
    result
}

pub(crate) fn inventory(db: &Connection, key: &str) -> Result<serde_json::Value> {
    let (symbols,phrases,recurring)=db.query_row("SELECT coalesce(sum(category='symbol'),0), coalesce(sum(category='phrase'),0),
      coalesce(sum(category='phrase' AND n>=2),0) FROM (
      SELECT e.word,e.category,count(DISTINCT l.fact) n FROM live l JOIN lexemes e ON e.origin=l.oid WHERE l.project=? GROUP BY e.word,e.category)",[key],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
    let (pairs,variants)=db.query_row("SELECT count(DISTINCT CASE WHEN a.kind IN ('alias','gloss') AND a.term<a.expansion THEN a.term||char(0)||a.expansion END),
         count(DISTINCT CASE WHEN a.kind='spelling' AND a.term<a.expansion THEN a.term||char(0)||a.expansion END)
         FROM aliases a JOIN live l ON l.oid=a.origin WHERE l.project=?",[key],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?;
    let scopes=db.query_row("SELECT count(DISTINCT n.scope) FROM provenance n JOIN live l ON l.oid=n.origin WHERE l.project=? AND n.scope<>''",[key],|r|r.get::<_,i64>(0))?;
    Ok(
        serde_json::json!({"workspaces":scopes,"symbols":symbols,"phrases":phrases,"recurring_phrases":recurring,"alias_pairs":pairs,"spelling_pairs":variants}),
    )
}

pub(crate) fn derive(tx: &Transaction, oid: i64, body: &str) -> Result<()> {
    let mut put = tx.prepare_cached("INSERT OR IGNORE INTO lexemes VALUES(?,?,?)")?;
    for (term, kind) in lexemes(body) {
        put.execute(params![oid, term, kind])?;
    }
    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO aliases(origin,term,expansion,kind,anchor) VALUES(?,?,?,?,?)",
    )?;
    for (a, b, k) in pairs(body) {
        if let Some(anchor) = terms(&a).into_iter().max_by_key(String::len) {
            insert.execute(params![oid, a, b, k, anchor])?;
        }
    }
    Ok(())
}

pub(crate) struct Link {
    pub trigger: String,
    pub expansion: String,
    pub strong: bool,
}

/// Only one-hop, unambiguous mappings. Audit the contributing origin on each read.
pub(crate) fn learned(
    db: &Connection,
    project: &str,
    agent: Agent,
    scopes: &[String],
    q: &str,
    original: &BTreeSet<String>,
) -> Result<Vec<Link>> {
    let selected = serde_json::to_string(&original.iter().take(96).collect::<Vec<_>>())?;
    let mut stmt=db.prepare_cached(
        "SELECT a.term,a.expansion,max(CASE WHEN a.kind='short' THEN 0 ELSE 1 END),
         max(CASE WHEN p.scope='' THEN 0 ELSE 1 END)
         FROM aliases a CROSS JOIN live l ON l.oid=a.origin JOIN provenance p ON p.origin=l.oid
         WHERE a.anchor IN (SELECT value FROM json_each(?1)) AND l.project=?2
           AND (l.audience & ?3)!=0 AND (p.scope='' OR p.scope IN (SELECT value FROM json_each(?4)))
           AND (a.kind<>'short' OR EXISTS (SELECT 1 FROM lexemes e JOIN live w ON w.oid=e.origin
              JOIN provenance n ON n.origin=w.oid WHERE e.word=a.term AND e.category='symbol' AND n.scope=p.scope
              AND w.project=l.project AND w.fact<>l.fact AND (w.audience & ?3)!=0))
           AND (l.topic='' OR NOT EXISTS(SELECT 1 FROM facts c JOIN live x ON x.fact=c.id
                 WHERE c.project=l.project AND c.topic=l.topic AND c.id!=l.fact AND (x.audience & ?3)!=0))
         GROUP BY a.term,a.expansion ORDER BY 4 DESC,3 DESC,1,2 LIMIT 257")?;
    let mut matches = BTreeMap::new();
    let mut n = 0;
    for row in stmt.query_map(
        params![
            selected,
            project,
            bit(agent),
            serde_json::to_string(scopes)?
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i32>(2)?,
                r.get::<_, i32>(3)?,
            ))
        },
    )? {
        n += 1;
        if n > 256 {
            return Ok(vec![]);
        }
        let (key, other, strong, local) = row?;
        if !crate::search::contains_label(q, &key) {
            continue;
        }
        let entry = matches
            .entry(key)
            .or_insert_with(|| ((local, strong), BTreeSet::new()));
        if entry.0 == (local, strong) {
            entry.1.insert(other);
        }
    }
    Ok(matches
        .into_iter()
        .filter_map(|(trigger, ((_, strong), mut values))| {
            if values.len() == 1 {
                Some(Link {
                    trigger,
                    expansion: values.pop_first()?,
                    strong: strong != 0,
                })
            } else {
                None
            }
        })
        .take(12)
        .collect())
}

pub(crate) fn content(text: &str) -> std::borrow::Cow<'_, str> {
    static FRAMING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"是不是|有没有|会不会|能不能|行不行|为啥|怎么回事|怎么|是否|是啥|到底|还会|一个|几个|那边|这边|以后|后来|这个|那个|什么|就是|继续|时候|为什么|判断|应该|别的|之前|哪一|可不可以|可以|通常|哪个|简单|查下|分别|直接|能否|的话|处理|拿来|上次|麻烦|大概|一般|才算|还是|在哪|咋办|立马|让我|那种|我们|常用|这儿|不同|多少|确认|所有|只是|前面|后面|第[一二三四五六七八九十两0-9]+(?:次|回)|一次|没有|的|和").unwrap()
    });
    FRAMING.replace_all(text, " ")
}

pub(crate) fn frequencies(
    db: &Connection,
    project: &str,
    agent: Agent,
    scopes: &[String],
    relevant: impl IntoIterator<Item = String>,
) -> Result<BTreeMap<String, usize>> {
    let mut stmt = db.prepare_cached(
        "SELECT count(*) FROM (SELECT DISTINCT l.fact
        FROM vocabulary v CROSS JOIN live l ON l.oid=v.doc JOIN provenance p ON p.origin=l.oid
        WHERE v.term=?1 AND v.col='body'
        AND l.project=?2 AND (l.audience & ?3)!=0 AND l.agent<>?4
        AND (?5='[]' OR p.scope IN (SELECT value FROM json_each(?5)))
        AND (l.topic='' OR NOT EXISTS(SELECT 1 FROM facts c JOIN live x ON x.fact=c.id
           WHERE c.project=l.project AND c.topic=l.topic AND c.id!=l.fact AND (x.audience & ?3)!=0))
        LIMIT 9)",
    )?;
    let serialized = serde_json::to_string(scopes)?;
    let mut frequency = BTreeMap::new();
    for term in relevant {
        let n: i64 = stmt.query_row(
            params![term, project, bit(agent), agent.name(), serialized],
            |r| r.get(0),
        )?;
        if n > 0 {
            frequency.insert(term, n as usize);
        }
    }
    Ok(frequency)
}

/// Only count postings from visible native text. FTS supplies new words on every sync.
#[derive(Default)]
pub(crate) struct Signals {
    frequency: BTreeMap<String, usize>,
}
impl Signals {
    pub fn read(
        db: &Connection,
        project: &str,
        agent: Agent,
        text: &str,
        scopes: &[String],
    ) -> Result<Self> {
        let mut visible = scopes.to_vec();
        if !visible.is_empty() {
            visible.push(String::new());
        }
        let relevant = terms(&content(text))
            .into_iter()
            .take(48)
            .collect::<Vec<_>>();
        Ok(Self {
            frequency: frequencies(db, project, agent, &visible, relevant)?,
        })
    }
    fn weight(&self, t: &str) -> usize {
        match self.frequency.get(t) {
            Some(1) => 7,
            Some(2..=3) => 6,
            Some(4..=8) => 4,
            Some(_) => 2,
            None => 0,
        }
    }
    pub fn rescue(
        &self,
        text: &str,
        original: &BTreeSet<String>,
        body: &BTreeSet<String>,
        surface: &BTreeSet<&str>,
        lower: &str,
        translated: (usize, usize),
    ) -> Option<usize> {
        if !text.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c)) {
            return None;
        }
        if surface
            .iter()
            .any(|w| w.len() >= 3 && self.weight(w) > 0 && !body.contains(*w))
        {
            return None;
        }
        let mut ids = 0;
        let mut rare = 0;
        let mut points = 0;
        let head = lower.trim_start_matches(|c: char| !c.is_alphanumeric());
        for word in surface
            .iter()
            .copied()
            .filter(|w| w.len() >= 2 && crate::search::contains_label(lower, w))
        {
            let w = self.weight(word);
            if w == 0 {
                continue;
            }
            ids += 1;
            points += 4 + w + usize::from(crate::search::starts_with_word(head, word)) * 6;
            rare += usize::from(w >= 6);
        }
        let mut prior = None;
        let mut seen = BTreeSet::new();
        let mut spans = 0;
        let mut span = 0;
        let mut longest = 0;
        for c in text.chars() {
            if c.is_ascii() {
                prior = None;
                span = 0;
                continue;
            }
            if let Some(x) = prior {
                let pair = format!("{x}{c}");
                let w = self.weight(&pair);
                if w > 0 && original.contains(&pair) && body.contains(&pair) && seen.insert(pair) {
                    if span == 0 {
                        spans += 1;
                        points += w;
                    } else {
                        points += w.div_ceil(2);
                    }
                    span += 1;
                    longest = longest.max(span);
                    rare += usize::from(w >= 6);
                } else {
                    span = 0;
                }
            }
            prior = Some(c)
        }
        let (matches, score) = translated;
        // Unrelated clauses in a long note cannot jointly explain a weak query.
        if ids == 0
            && matches == 0
            && spans >= 2
            && lower.chars().count() > 100
            && !lower.split(['。', '！', '？', ';', '；']).any(|part| {
                seen.iter()
                    .filter(|w| part.contains(w.as_str()))
                    .take(2)
                    .count()
                    >= 2
            })
        {
            return None;
        }
        if longest >= 2 {
            points += longest * 3;
        }
        let prefix = head.chars().take(3).collect::<String>();
        let lead = longest >= 2
            && rare > 0
            && prefix.chars().count() == 3
            && prefix
                .chars()
                .all(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
            && text.contains(&prefix);
        if matches == 1 && (ids == 0 || spans == 0 && surface.iter().all(|w| self.weight(w) < 4)) {
            return None;
        }
        points += score;
        if spans + ids >= 2 {
            let mut chars = BTreeSet::new();
            let support=text.chars().filter(|&c|('\u{3400}'..='\u{9fff}').contains(&c)
            && !"的问题要了是直接个谁会还在有么能哪到也为用怎么一下当就是不吗呢和后才过把给只上来时得没这那以每让着再出就".contains(c)
            && lower.contains(c) && chars.insert(c)).count();
            points += support.min(10);
        }
        let mut words = lower
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| !w.is_empty());
        let exact_pair = ids == 2
            && surface.len() == 2
            && words.next().zip(words.next()).is_some_and(|(a, b)| {
                a.len() >= 3
                    && b.len() >= 3
                    && a != b
                    && surface.contains(a)
                    && surface.contains(b)
                    && text.to_ascii_lowercase().contains(&format!("{a} {b}"))
            });
        if lead
            || exact_pair
            || matches > 0
            || (spans >= 2 && points >= 14)
            || (spans + ids >= 2
                && (rare > 0
                    || seen.len() + ids >= 3
                    || !seen.is_empty() && ids >= 1 && surface.iter().any(|w| w.len() >= 5)))
            || (longest >= 3 && rare > 0)
            || (ids == 1
                && rare > 0
                && surface.len() == 1
                && original.iter().all(|w| w.is_ascii())
                && text.chars().count() <= 15
                && surface
                    .iter()
                    .any(|s| s.len() >= 4 || text.contains(&s.to_uppercase())))
        {
            return Some(points);
        }
        None
    }
}

/// A shared identifier can connect two native explanations of the same concept.
/// It never grants an additional scope or becomes a reusable synonym edge.
#[derive(Default)]
pub(crate) struct Context {
    pub hits: BTreeMap<i64, usize>,
    pub bridges: BTreeSet<String>,
}
impl Context {
    pub fn read(
        db: &Connection,
        project: &str,
        a: Agent,
        text: &str,
        scopes: &[String],
    ) -> Result<Self> {
        let query = crate::language::chunks(text);
        if query.is_empty() {
            return Ok(Self::default());
        }
        let mut stmt=db.prepare_cached("SELECT l.fact,l.agent,l.oid,e.word,n.scope FROM lexemes e
           CROSS JOIN live l ON l.oid=e.origin JOIN provenance n ON n.origin=l.oid
           WHERE e.word IN (SELECT value FROM json_each(?1)) AND e.category='phrase'
           AND l.project=?2 AND (l.audience & ?3)!=0 AND (n.scope='' OR n.scope IN (SELECT value FROM json_each(?4)))
           AND (l.topic='' OR NOT EXISTS(SELECT 1 FROM facts c JOIN live x ON x.fact=c.id
             WHERE c.project=l.project AND c.topic=l.topic AND c.id!=l.fact AND (x.audience & ?3)!=0))
           ORDER BY length(e.word) DESC,l.oid LIMIT 192")?;
        let mut ctx = Self::default();
        let mut by_origin = BTreeMap::<(i64, String, i64, String), Vec<String>>::new();
        let mut df = BTreeMap::<String, usize>::new();
        for row in stmt.query_map(
            params![
                serde_json::to_string(&query)?,
                project,
                bit(a),
                serde_json::to_string(scopes)?
            ],
            |r| {
                Ok((
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?),
                    r.get::<_, String>(3)?,
                ))
            },
        )? {
            let (key, word) = row?;
            let list = by_origin.entry(key).or_default();
            if !list.iter().any(|v| v.contains(&word)) {
                *df.entry(word.clone()).or_default() += 1;
                list.push(word);
            }
        }
        let mut origins = vec![];
        for ((fact, agent, oid, _), phrases) in by_origin {
            let points = phrases
                .iter()
                .filter(|w| df[*w] <= 8)
                .map(|w| w.chars().count())
                .sum::<usize>();
            if agent != a.name() {
                ctx.hits
                    .entry(fact)
                    .and_modify(|v| *v = (*v).max(points))
                    .or_insert(points);
            } else if points >= 4 {
                origins.push((points, oid));
            }
        }
        origins.sort_unstable_by(|a, b| b.cmp(a));
        if origins.is_empty() || origins.get(1).is_some_and(|r| r.0 == origins[0].0) {
            return Ok(ctx);
        }
        let mut related = db.prepare_cached(
            "SELECT x.word FROM lexemes x
           JOIN lexemes y ON x.word=y.word AND y.category='symbol'
           JOIN live l ON l.oid=y.origin JOIN provenance n ON n.origin=l.oid
           WHERE x.origin=?1 AND x.category='symbol' AND length(x.word)>=6
           AND l.project=?2 AND (l.audience & ?3)!=0 AND l.agent<>?4
           AND n.scope=(SELECT scope FROM provenance WHERE origin=x.origin)
           GROUP BY x.word HAVING count(DISTINCT l.fact)<=2 ORDER BY length(x.word) DESC LIMIT 6",
        )?;
        for row in related.query_map(params![origins[0].1, project, bit(a), a.name()], |r| {
            r.get::<_, String>(0)
        })? {
            let word = row?;
            if !text.to_lowercase().contains(&word) {
                ctx.bridges.insert(word);
            }
        }
        Ok(ctx)
    }
}

/// A fallback needs a subject; generic authoring or live-operation requests do not supply one.
pub(crate) fn grounded_question(text: &str) -> bool {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?ix)^(?:请|麻烦)?(?:帮我|给我)?(?:打开|跳到|启动|播放|尽量|做[个份]|写[一封个份]|生成|演示)
            |(?:提示词|翻译成|译成|写一首|用.{1,16}演示)
            |(?:现在|前天|昨天|今天|目前|当前|刚才).{0,64}(?:还在|多少|几[次个条笔张]|成功率|失败率)
            |的[\p{Han}a-z0-9_ ]{2,24}(?:有几种|给我链接|是哪一个)\s*[?？。!！]?$").unwrap()
    });
    !OTHER.is_match(text.trim())
}

/// A question comparing two or more enum values needs evidence for every value.
pub fn enumeration(query: &str, lower: &str) -> bool {
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)[0-9](?-u:\b)").unwrap());

    if !["含义", "代表", "表示", "什么意思", "区别", "状态"]
        .iter()
        .any(|s| query.contains(s))
    {
        return false;
    }
    let values = NUM
        .find_iter(query)
        .map(|v| v.as_str())
        .collect::<BTreeSet<_>>();
    values.len() >= 2 && enumerated(lower, &values)
}
pub(crate) fn enumerated(lower: &str, values: &BTreeSet<&str>) -> bool {
    static MAP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s,、:：])([0-9])(?:\s+[\p{Han}a-z]|[=:：]|表示|对应)").unwrap()
    });
    let codes = MAP
        .captures_iter(lower)
        .filter_map(|m| m.get(1).map(|v| v.as_str()))
        .collect::<BTreeSet<_>>();
    !values.is_empty() && codes.len() >= 2 && values.is_subset(&codes)
}

/// A path question is supported by a concrete location. Require an
/// exact subject in a path, or separate evidence outside it.
pub(crate) fn requested_location(query: &str) -> bool {
    [
        "存储路径",
        "存放路径",
        "文件路径",
        "配置路径",
        "所在目录",
        "存储目录",
    ]
    .iter()
    .any(|k| query.contains(k))
}
pub(crate) fn location_evidence(body: &str, subjects: &BTreeSet<&str>) -> (bool, bool) {
    static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?:^|[\x60\s（(])((?:[a-z]:\\|~/|/|\.{1,2}/)[a-z0-9_{}.-]+[/\\][^\x60\s),，。；]+)",
        )
        .unwrap()
    });
    let mut any = false;
    for m in LOCATION.captures_iter(body) {
        any = true;
        if subjects
            .iter()
            .any(|s| s.len() >= 3 && crate::search::contains_label(&m[1], s))
        {
            return (true, true);
        }
    }
    (any, false)
}

pub(crate) fn condition(text: &str) -> BTreeSet<String> {
    let Some((first, _)) = text.split_once(['，', ',', '。', '；']) else {
        return BTreeSet::new();
    };
    if let Some(part) = [
        "如果", "当", "碰到", "遇到", "要是", "假如", "假设", "面对", "一旦", "若是",
    ]
    .iter()
    .find_map(|cue| first.trim().strip_prefix(cue))
    {
        return crate::text::query_terms(&content(part));
    }
    BTreeSet::new()
}

/// A two-part public type name can occur as the suffix of a longer native symbol.
/// Only use a CamelCase boundary and another independent subject as evidence.
pub(crate) fn compound_suffix(text: &str, body: &str) -> Option<String> {
    let mut pieces = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|v| {
            v.len() >= 6
                && v.as_bytes()[0].is_ascii_uppercase()
                && v.as_bytes()
                    .windows(2)
                    .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
        });
    let suffix = pieces.next()?;
    if pieces.next().is_some() {
        return None;
    }
    body.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|v| {
            v.strip_suffix(suffix).is_some_and(|prefix| {
                !prefix.is_empty() && prefix.as_bytes()[0].is_ascii_uppercase()
            })
        })
        .then(|| suffix.to_lowercase())
}

/// Spoken ordinal + verb (第一次登录) can be abbreviated in notes (首次登录, 首登).
/// A shared ordinal on its own is never an independent subject.
pub(crate) fn first_action(text: &str) -> Option<String> {
    static FIRST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:第一次|第1次|首次)([\p{Han}]{1,2}?)(?:[的了过时后，。？！\s]|$)").unwrap()
    });
    let c = FIRST.captures(text)?;
    Some(c[1].to_owned())
}

pub(crate) fn matches_first(action: &str, body: &str) -> bool {
    ["首", "首次", "第一次", "第1次"]
        .iter()
        .any(|prefix| body.contains(&format!("{prefix}{action}")))
}

pub(crate) fn negated_action(text: &str) -> Option<String> {
    static NEGATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([\p{Han}]{2})(?:不了|不出|不到|不成)|(?:无法|不能|未能)([\p{Han}]{2})")
            .unwrap()
    });
    let c = NEGATED.captures(text)?;
    c.get(1).or_else(|| c.get(2)).map(|m| m.as_str().to_owned())
}

pub(crate) fn positive_only(verb: &str, body: &str) -> bool {
    body.contains(verb)
        && !["无法", "不", "不能", "没法", "未", "未能", "难以", "没有"]
            .iter()
            .any(|p| body.contains(&format!("{p}{verb}")))
        && !["不了", "不出", "不到", "不成", "失败", "异常"]
            .iter()
            .any(|p| body.contains(&format!("{verb}{p}")))
}
