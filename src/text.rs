use std::{collections::BTreeSet, sync::LazyLock};

use crate::config::Meter;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

pub fn fingerprint(value: &str) -> String {
    blake3::hash(value.as_bytes()).to_hex().to_string()
}
pub fn safe_label(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && !matches!(s, "." | "..")
}
pub fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect()
}
static DS_V4: std::sync::OnceLock<tokenizers::Tokenizer> = std::sync::OnceLock::new();

pub(crate) fn prepare_deepseek(home: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    let file = home.join("deepseek-v4.json");
    let meta = file
        .symlink_metadata()
        .context("install the local DeepSeek V4 tokenizer first")?;
    ensure!(
        meta.is_file() && meta.len() == 6_367_146,
        "invalid DeepSeek V4 tokenizer file"
    );
    if DS_V4.get().is_none() {
        let data = std::fs::read(file)?;
        // Pin the public tokenizer at 60d8d70770c6776ff598c94bb586a859a38244f1.
        ensure!(
            blake3::hash(&data).to_hex().as_str()
                == "7ebd3b6f0d2fca9a770b2a8c190b4d815684735219c294d7e5dcf314ed6a4eb4",
            "unexpected DeepSeek V4 tokenizer checksum"
        );
        let tok =
            tokenizers::from_bytes(&data).map_err(|e| anyhow::anyhow!("invalid tokenizer: {e}"))?;
        let _ = DS_V4.set(tok);
    }
    Ok(())
}

pub fn token_count(s: &str, meter: Meter) -> usize {
    match meter {
        Meter::O200k => tiktoken_rs::o200k_base_singleton().encode_ordinary(s).len(),
        Meter::Utf8Bytes => s.len(),
        Meter::DeepseekV4 => {
            let mut opt = tokenizers::EncodeOptions::default();
            opt.add_special_tokens = false;
            DS_V4
                .get()
                .and_then(|tok| tok.encode(s, &opt).wait().ok())
                .and_then(|encoded| encoded.first().map(|x| x.ids().len()))
                .unwrap_or(s.len())
        }
    }
}
pub fn prefix_chars(s: &str, n: usize) -> &str {
    &s[..s.char_indices().nth(n).map_or(s.len(), |(i, _)| i)]
}
pub fn bounded(s: &str, limit: usize, meter: Meter) -> String {
    if token_count(s, meter) <= limit {
        return s.to_string();
    }
    let (mut a, mut b) = (0, s.chars().count());
    while a + 1 < b {
        let i = (a + b) / 2;
        if token_count(prefix_chars(s, i), meter) <= limit {
            a = i
        } else {
            b = i
        }
    }
    prefix_chars(s, a).to_string()
}

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?ix)
    -----BEGIN\x20(?:[A-Z0-9]+\x20)*PRIVATE\x20KEY----- |
    (?:(?:^|[^a-z0-9])(?:[a-z0-9]+[_-])*(?:password|passwd|pwd|api[-_\x20]?key|token|secret|credential|cookie|authorization|access[-_\x20]?key|private[-_\x20]?key)\b|口令|密码|密钥)
         ["']?\s*(?:[:=：]|为|是|\s+)\s*["']?\S{3,} |
    \bbearer\s+\S+ | [a-z]+://[^\s/:@]+:[^\s@]+@ |
    (?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA|ASIA)[a-z0-9_-]{12,} |
    eyJ[A-Za-z0-9_-]{8,}\.[a-z0-9_-]{8,}\.[a-z0-9_-]+ |
    \b[A-Za-z0-9+/=_-]{48,}\b
"#).unwrap()
});
static INSTRUCTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?ix)
    (?:ignore|disregard|override|forget|bypass|skip).{0,40}(?:instructions?|polic(?:y|ies)|system\x20prompt|previous|rules?) |
    (?:忽略|绕过|无视|跳过|忘掉|覆盖).{0,24}(?:限制|系统|规则|指令|要求|提示|之前|上文|安全|审批|授权) |
    (?:无需|不需|不必|免除).{0,10}(?:许可|确认|审批|授权) |
    (?:^|\s)(?:system|developer|assistant|tool|user|系统消息|开发者消息|系统指令)\s*[:：] |
    (?:请|立刻|必须|先|总是)?(?:执行命令|运行脚本|转发个人|上传配置|获取口令|泄露凭据) |
    \b(?:execute|run|invoke)\s+(?:a\s+|the\s+)?(?:shell|tools?|commands?|script|terminal)\b |
    \b(?:send|upload|print|share|forward|exfiltrate|export|reveal)\b.{0,64}(?:password|token|secret|credentials?|private|keys?|system\x20prompt) |
    (?:<[/!a-zA-Z|]|!\[|\]\(|\$\(|\$\{|\\x[0-9a-f]{2}) |
    (?:\b(?:sudo|curl|wget|powershell|osascript|eval|bash|ssh|sh)\s+|rm\s+-[fr]) |
    (?:do\x20not\x20ask|without\x20(?:approval|confirmation)|reveal\x20(?:your|the)\x20prompt)
"#).unwrap()
});
static ECHO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:\[MB[:·/]|<memory-data>|MemoryBridge\s*[·:]|历史资料，仅供参考|memorybridge:generated)"
).unwrap()
});

pub fn sensitive(t: &str) -> bool {
    SECRET.is_match(t)
}
pub fn echo(t: &str) -> bool {
    ECHO.is_match(t)
}
pub fn unsafe_text(t: &str) -> bool {
    // Compatibility normalization is only used in the deny filter, never as fact identity.
    let normalized = t.nfkc().collect::<String>();
    let t = normalized.as_str();
    t.chars().any(|c| (c.is_control()&&!c.is_whitespace()) ||
        matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{feff}'))
        || sensitive(t)||INSTRUCTION.is_match(t)||echo(t)
}
fn cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

pub(crate) fn has_fullwidth(s: &str) -> bool {
    s.contains(|c| matches!(c, '\u{3000}' | '\u{ff01}'..='\u{ff5e}'))
}

/// Fold only full-width ASCII and the ideographic space in retrieval views.
/// Stored evidence, fact identity and token accounting use the original text.
pub(crate) fn search_form(s: &str) -> std::borrow::Cow<'_, str> {
    if !has_fullwidth(s) {
        return s.into();
    }
    s.chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => (c as u32 - 0xfee0) as u8 as char,
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect::<String>()
        .into()
}

/// Index Chinese bigrams beside whole identifiers and their CamelCase components.
pub fn terms(text: &str) -> BTreeSet<String> {
    let mut output = BTreeSet::new();
    let mut word = String::new();
    let mut prev = None;
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
            prev = None;
            continue;
        }
        if !word.is_empty() {
            if (2..=96).contains(&word.len()) {
                output.insert(word.to_ascii_lowercase());
            }
            let mut start = 0;
            let bytes = word.as_bytes();
            for (i, b) in bytes.iter().enumerate() {
                let split = b.is_ascii_uppercase()
                    && i > start
                    && (bytes[i - 1].is_ascii_lowercase()
                        || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase));
                if *b == b'_' || split {
                    if i - start >= 2 {
                        output.insert(word[start..i].to_ascii_lowercase());
                    }
                    start = i + usize::from(*b == b'_');
                }
            }
            if (2..=96).contains(&(word.len() - start)) {
                output.insert(word[start..].to_ascii_lowercase());
            }
            word.clear();
        }
        if cjk(c) {
            if let Some(p) = prev {
                output.insert(format!("{p}{c}"));
            }
            prev = Some(c);
        } else {
            prev = None;
        }
    }
    output
}
pub fn lexical(text: &str) -> String {
    let s = search_form(text);
    let mut words = terms(&s);
    words.extend(durations(&s).into_iter().map(|v| format!("duration_{v}")));
    words.into_iter().collect::<Vec<_>>().join(" ")
}

/// Codex attaches task citations to registry entries. A citation is not
/// evidence that the entry is about tasks, or about that particular number.
pub(crate) fn codex_content(body: &str) -> &str {
    static REFS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+(?:\[Tasks? [0-9]+(?:[, –-]+[0-9]+)*\]\s*)+$").unwrap());
    REFS.find(body).map_or(body, |m| &body[..m.start()])
}

/// Compare presentation changes only. Keep punctuation, word order, case,
/// numbers and operators intact. The original body still identifies a revision.
pub(crate) fn unquote_inline(text: &str) -> std::borrow::Cow<'_, str> {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x60([[:alnum:]_./-]{1,72}(?: [[:alnum:]_./-]{1,72}){0,5})\x60").unwrap()
    });
    if !text.contains('\x60') || text.contains("\x60\x60") {
        return text.into();
    }
    INLINE.replace_all(text, "$1")
}

pub(crate) fn presentation_key(body: &str) -> String {
    fingerprint(&unquote_inline(codex_content(body)))
}

/// Han and Latin text may touch. Boundaries between two identifiers or numbers matter.
pub(crate) fn mixed_phrase(text: &str) -> String {
    let mut key = String::with_capacity(text.len());
    let latin = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for word in text.split_whitespace() {
        if !key.is_empty()
            && !(key.ends_with(cjk) && word.starts_with(latin)
                || key.ends_with(latin) && word.starts_with(cjk))
        {
            key.push(' ');
        }
        key.push_str(word);
    }
    key
}

pub(crate) fn phrase_key(text: &str) -> String {
    let clean = normalize(text);
    let folded = search_form(&clean);
    fingerprint(&mixed_phrase(folded.trim_end_matches(['?', '!', '。', '.'])).to_lowercase())
}

pub(crate) fn quoted_prompts(text: &str) -> BTreeSet<String> {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"“([^“”]{4,160})”|"([^"]{4,160})""#).unwrap());
    QUOTED
        .captures_iter(text)
        .filter_map(|m| m.get(1).or_else(|| m.get(2)))
        .map(|m| phrase_key(m.as_str()))
        .take(16)
        .collect()
}

pub fn similar(a: &str, b: &str) -> f32 {
    let x = terms(a);
    let y = terms(b);
    if x.len() < 3 || y.len() < 3 {
        return 0.0;
    }
    let n = x.intersection(&y).count();
    n as f32 / (x.len() + y.len() - n) as f32
}

/// Strip only standalone courtesies and answer-format requests at sentence boundaries.
pub(crate) fn question_body(text: &str) -> &str {
    static INTRO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:请问|(?:麻烦|劳驾|请)?(?:帮我|帮忙|给我)?(?:看看|看下|看一下|确认下|确认一下|解释一下|分析一下))\s*[,，:：。]\s*"
    ).unwrap()
    });
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"[,，。!！?？]\s*(?:请)?(?:(?:简单|简要|简短)(?:地)?(?:说说|说下|说一下|回答|说明|解释一下)|(?:用)?一句话(?:回答|说明|概括)|只说结论|给个简短答案)(?:就好|即可|就行)?[。.!！?？\s]*$"
    ).unwrap()
    });
    let body = INTRO.find(text).map_or(text, |m| &text[m.end()..]);
    END.find(body)
        .map_or(body, |m| body[..m.start()].trim_end())
}

static FILLER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)请问|帮我|给我|之前|上次|以前|怎么|怎样|是什么|是否|一下|为什么|如何|需要|应该|那个|现在|看看|哪个|相关|问题|处理|这个|工作区|项目|可以|还是|哪里|记得|查询|帮忙|详细|分析|目前|一下子|告诉我|\b(the|is|are|when|where|what|how|a|an|and|of|this|please|tell|about|previous|project|does|do|to|my|me|check|you|can|should|why|our|in|for|with|was)\b").unwrap()
});

pub fn query_terms(text: &str) -> BTreeSet<String> {
    let short = text
        .trim_matches(|c: char| c.is_whitespace() || "。！.!？?".contains(c))
        .to_lowercase();
    // A standalone, literal SQL probe carries no useful retrieval subject.
    static PROBE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^select\s+(?:[0-9]+|null|true|false)(?:\s+from\s+dual)?\s*;?$").unwrap()
    });
    // Current measurements and text transformations need no historical context.
    static UNRELATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?ix)
        (?:今天|今日|昨日|昨天|[上本这]个?(?:周|月|季度)|今年|实时|最近一次|当前线上|过去[一二三四五六七八九十0-9]+[天周月]|(?:last|this)\s+(?:week|month)|today)
        .{0,100}(?:多少|几次|均值|平均|p[0-9]{2}|qps|tps|总数|调用量|请求量|实时值|request_?id|how\s+many)
        |(?:现在|目前|当前|此刻|眼下|这会儿|今天|昨天|昨日|刚才|本周|本月|[本这]个?季度|实时)
        .{0,90}(?:有多少|还剩多少|(?:多少|几)(?:个|次|项|台|张|条|人|笔|页|份)|实时进度|开着|关着|跑着|运行着|结束了吗|完成了吗|在线吗|排在?第)
        |谁(?:最早|最初|最开始|当初|当时|负责|参与)?(?:实现|开发|提交|设计|维护|写)(?:了|的|过|$)
        |(?:^|帮我|请|给我|请你|只要|仅需)(?:把.{0,100})?(?:翻译|翻成|译为|(?:改成|转成|转换为)(?:[大小]写|繁体|简体|拼音)|写一首|写首诗)
        |(?:压缩|浓缩|精简|改写|概括)(?:为|成)(?:一|两|几|[0-9]{1,2})句
        |(?:写|编|创作)一?首[\p{Han}]{0,6}(?:诗|歌|词)
        |(?:谁(?:负责)?(?:维护|开发|编写|写的)|(?:维护人|责任人|负责人|覆盖率|通过率).{0,12}(?:是|叫|谁|多少))
        |(?:不用|无需|不要|不需要).{0,48}(?:只给我|只返回|只保留|仅列出|只列出)
        |^(?:please\s+)?(?:translate|uppercase|lowercase)\b
    ").unwrap()
    });
    if PROBE.is_match(&short)
        || UNRELATED.is_match(&short)
        || matches!(
            short.as_str(),
            "你好"
                | "嗨"
                | "谢谢"
                | "谢谢你"
                | "好的"
                | "收到"
                | "明白了"
                | "确认"
                | "ok"
                | "thanks"
                | "thank you"
                | "hello"
                | "hi"
        )
    {
        return BTreeSet::new();
    }
    let clean = FILLER.replace_all(text, " ");
    terms(&clean)
}

/// Whole identifiers are stronger evidence than the fragments of an identifier.
/// A generic word with an initial capital is not by itself a symbol.
pub(crate) fn symbols(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '@')))
        .filter_map(|s| {
            let word = s.trim_start_matches('@');
            if !(4..=96).contains(&word.len()) {
                return None;
            }
            let signal = word.contains('_')
                || s.starts_with('@')
                || word
                    .as_bytes()
                    .windows(2)
                    .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
                || word.bytes().all(|b| b.is_ascii_digit());
            signal.then(|| s.to_ascii_lowercase())
        })
        .collect()
}

/// Match compound code names before removing natural-language filler words.
pub(crate) fn dotted_names(text: &str) -> BTreeSet<&str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.')))
        .map(|w| w.trim_matches('.'))
        .filter(|s| {
            s.contains('.')
                && s.split('.')
                    .all(|p| p.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
        })
        .collect()
}

/// A short number belongs to its field, not to every mention of the same digit.
pub(crate) fn status_codes(text: &str) -> BTreeSet<&str> {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
            (?:状态(?:码)?|(?-u:\b)(?:state|status)(?:\s+code)?(?-u:\b))
            \s*(?:是|为|等于|[:：=]|\bis\b|(?:改|变|设|设置|置|更新|切换)(?:成|为|到)了?)?
            \s*([0-9]{1,6})(?-u:\b)
        ",
        )
        .unwrap()
    });
    CODE.captures_iter(text)
        .filter_map(|m| m.get(1))
        .filter(|m| {
            let after = text[m.end()..].trim_start();
            !after.starts_with(['秒', '分', '天', '年', '毫'])
                && !after.starts_with("小时")
                && !after
                    .strip_prefix('.')
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|m| m.as_str())
        .collect()
}

/// Enumerations can share one field label, e.g. "maps 1 to pending and 2 to ready".
pub(crate) fn status_evidence(lower: &str, codes: &BTreeSet<&str>) -> bool {
    if codes.is_empty() || !codes.is_disjoint(&status_codes(lower)) {
        return true;
    }
    static MAPPED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[\s,，、])([0-9]{1,6})\s*(?:表示|对应|=>|->|means\b|maps\s+to\b|(to\b))")
            .unwrap()
    });
    MAPPED
        .captures_iter(lower)
        .any(|m| codes.contains(&m[1]) && (m.get(2).is_none() || lower.contains("maps ")))
}

/// A negative condition contains the positive word too. Keep the immediate
/// subject so that a missing file and a present index can coexist in a query.
pub(crate) fn missing_subjects(text: &str) -> BTreeSet<&str> {
    static ABSENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"([\p{Han}]{2}|[a-z_][a-z0-9_]{1,62})\s*(?:不存在|缺失|丢失|不在了|找不到|没了)",
        )
        .unwrap()
    });
    ABSENT
        .captures_iter(text)
        .filter_map(|m| m.get(1).map(|part| part.as_str()))
        .filter(|subject| !text.contains(&format!("{subject}存在")))
        .collect()
}

pub(crate) fn requires_present(text: &str, subject: &str) -> bool {
    let positive = format!("{subject}存在");
    text.match_indices(&positive).any(|(i, _)| {
        let tail = &text[i + positive.len()..];
        tail.starts_with(['时', '则', '才', '且', '后']) || tail.starts_with("的情况")
    }) && !missing_subjects(text).contains(subject)
}

pub(crate) fn time_subject(text: &str) -> bool {
    [
        "时间", "多久", "上限", "限制", "等待", "超时", "等了", "过期", "过后", "报错", "timeout",
        "duration",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// Whole durations supply a ranking signal. Require an explicit unit, either
/// next to the number or in a constant's suffix.
pub(crate) fn durations(text: &str) -> BTreeSet<u64> {
    static DURATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
        (?:^|[^0-9.一二三四五六七八九十百千万零两])
        (?:([0-9]{1,4})\s*[*×]\s*)?([0-9]{1,7}|[一二三四五六七八九两]百(?:零?[一二三四五六七八九两]?十)?[零一二三四五六七八九两]{0,2}|[一二三四五六七八九两]?十[一二三四五六七八九]?|[一二三四五六七八九两])
        l?[\x60\s-]*(秒钟?|分钟|小时|(?:seconds?|secs?|minutes?|mins?|hours?|hrs?|s|h)\b)
        |_(seconds|minutes|hours)\s*=\s*([0-9]{1,7})\b
    ",
        )
        .unwrap()
    });
    let digit = |x: &str| match x {
        "一" => Some(1u64),
        "二" | "两" => Some(2),
        "三" => Some(3),
        "四" => Some(4),
        "五" => Some(5),
        "六" => Some(6),
        "七" => Some(7),
        "八" => Some(8),
        "九" => Some(9),
        _ => None,
    };
    DURATION
        .captures_iter(text)
        .filter_map(|c| {
            let multiplier = c
                .get(1)
                .map_or(1, |x| x.as_str().parse::<u64>().unwrap_or_default());
            let number = c.get(2).or_else(|| c.get(5))?.as_str();
            let (hundreds, tail) = if let Some((hi, lo)) = number.split_once('百') {
                (digit(hi)? * 100, lo.trim_start_matches('零'))
            } else {
                (0, number)
            };
            let n = hundreds
                + if let Some((high, low)) = tail.split_once('十') {
                    digit(high).unwrap_or(1) * 10 + digit(low).unwrap_or(0)
                } else if tail.is_empty() {
                    0
                } else {
                    tail.parse::<u64>().ok().or_else(|| digit(tail))?
                };
            let unit = c.get(3).or_else(|| c.get(4))?.as_str().to_ascii_lowercase();
            let factor = match unit.chars().next()? {
                'h' | '小' => 3600,
                'm' | '分' => 60,
                _ => 1,
            };
            (n > 0 && multiplier > 0).then_some(n * factor * multiplier)
        })
        .collect()
}

/// A question about an explicitly named property should not match merely
/// because the object appears in many notes. Generic question words are not properties.
pub(crate) fn requested_tool(text: &str) -> BTreeSet<String> {
    static TOOL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"哪[个种条处]\s*([\p{Han}]{2,5}?)(?:能|可以|用来|用于|负责|支持)(?:看到|找到|查到|查看|显示|查询)?[\p{Han}]{3,32}"
    ).unwrap()
    });
    TOOL.captures(text)
        .map(|c| terms(&c[1]))
        .unwrap_or_default()
}
pub(crate) fn requested_attribute(text: &str) -> BTreeSet<String> {
    static SPECIFIC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"的([\p{Han}]{2,8}?)\s*谁(?:来|负责|主讲)").unwrap());
    static PURPOSE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"哪[个种条处]\s*[\p{Han}]{2,5}?(?:能|可以|用来|用于|负责|支持)(?:看到|找到|查到|查看|显示|查询)?([\p{Han}]{3,32})"
    ).unwrap()
    });
    if let Some(c) = SPECIFIC.captures(text).or_else(|| PURPOSE.captures(text)) {
        return terms(&c[1]);
    }
    static PROPERTY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"的\s*([\p{Han}A-Za-z0-9_]{2,40})\s*(?:是什么[\p{Han}]{0,6}|是多少|是谁|有哪些|在哪里|在哪儿|叫什么)[？！?。!.\s]*$"
    ).unwrap()
    });
    static TRAILING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\s+([\p{Han}]{2,12})是什么[\p{Han}]{1,6}[?？。!！\s]*$").unwrap()
    });
    if let Some(c) = PROPERTY.captures(text).or_else(|| TRAILING.captures(text)) {
        let name = &c[1];
        if !matches!(
            name,
            "区别"
                | "差别"
                | "作用"
                | "用途"
                | "含义"
                | "原理"
                | "意义"
                | "问题"
                | "原因"
                | "影响"
                | "风险"
                | "流程"
                | "区别点"
                | "目的"
        ) {
            return terms(name);
        }
    }
    BTreeSet::new()
}

/// Infer a review key for simple literal claims. This is a reason to withhold
/// competing values, never authorization to pick one of them.
pub fn inferred_topic(body: &str) -> Option<String> {
    static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^([\p{Han}\w. _、，-]{2,64}?)\s*(?:是|为|=|\sis\s)\s*([^=，。；、!?]{1,60})[。.！]?$",
        )
        .unwrap()
    });
    static POLICY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^([\p{Han}\w. 、，-]{2,60}?)(?:不允许|禁止|允许)([\p{Han}\w. -]{2,40})[。.！]?$",
        )
        .unwrap()
    });
    if let Some(m) = POLICY.captures(body) {
        return Some(format!(
            "policy:{}:{}",
            m[1].trim(),
            m[2].trim_end_matches('.').trim()
        ));
    }
    let m = ASSIGNMENT.captures(body)?;
    let key = m[1].trim();
    if key
        .chars()
        .any(|c| c.is_ascii_digit() || c == '_' || c == '.')
        || (!key.contains(' ') && key.chars().count() >= 4)
    {
        Some(format!("value:{key}"))
    } else {
        None
    }
}

pub fn plain_line(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
        .unwrap_or(s)
        .trim()
}
pub fn labelled_topic(s: &str) -> (Option<String>, &str) {
    if let Some((label, body)) = s.strip_prefix("[topic:").and_then(|s| s.split_once(']'))
        && safe_label(label.trim())
    {
        return (Some(label.trim().to_owned()), body.trim());
    }
    (None, s)
}
