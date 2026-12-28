//! Origin scopes are routing hints. Source ACLs still apply before ranking.
use crate::{
    config::Project,
    text::{fingerprint, safe_label, unsafe_text},
};
use std::path::{Component, Path};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Namespace {
    pub key: String,
    pub label: String,
}
impl Namespace {
    pub fn workspace(path: &Path) -> Option<Self> {
        if !path.is_absolute() || path.components().any(|x| matches!(x, Component::ParentDir)) {
            return None;
        }
        let text = path.to_str()?.trim_end_matches(std::path::MAIN_SEPARATOR);
        if text.is_empty() || text.len() > 4096 {
            return None;
        }
        let label = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let label = if safe_label(label) && !unsafe_text(label) {
            label.to_lowercase()
        } else {
            String::new()
        };
        Some(Self {
            key: fingerprint(&format!("cwd\0{text}")),
            label,
        })
    }
    pub fn named(label: &str) -> Option<Self> {
        (safe_label(label) && !unsafe_text(label)).then(|| Self {
            key: fingerprint(&format!("name\0{label}")),
            label: label.to_lowercase(),
        })
    }
    pub fn identity(&self, key: &str) -> String {
        if self.key.is_empty() {
            fingerprint(key)
        } else {
            fingerprint(&format!("{}\0{key}", self.key))
        }
    }
}

/// Include parent paths inside this checkout, stopping at a nested repository.
pub(crate) fn local_keys(
    db: &rusqlite::Connection,
    p: &Project,
    cwd: &Path,
    agent: crate::config::Agent,
) -> anyhow::Result<Vec<String>> {
    if p.library.is_none() {
        return Ok(vec![]);
    }
    let mut keys = vec![];
    let mut checkout = cwd;
    for path in cwd
        .ancestors()
        .take_while(|x| x.starts_with(&p.root))
        .take(48)
    {
        if let Some(ns) = Namespace::workspace(path) {
            keys.push(ns.key);
        }
        if path.join(".git").try_exists()? {
            checkout = path;
            break;
        }
    }
    // A basename is not an identity if another checkout is known by the same name.
    if let Some(name) = checkout
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(Namespace::named)
    {
        let other = db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM provenance n JOIN live l ON l.oid=n.origin
            WHERE n.label=?1 AND n.scope<>?2 AND l.project=?3 AND (l.audience & ?4)!=0
            AND n.scope NOT IN (SELECT value FROM json_each(?5)))",
            )?
            .query_row(
                rusqlite::params![
                    name.label,
                    name.key,
                    p.key(),
                    crate::store::bit(agent),
                    serde_json::to_string(&keys)?
                ],
                |r| r.get::<_, bool>(0),
            )?;
        if !other {
            keys.push(name.key);
        }
    }
    Ok(keys)
}

/// Resolve the nearest matching full-path ancestor within this checkout.
pub(crate) fn workspace_aliases<'a>(
    p: &'a Project,
    scopes: &[String],
) -> Option<&'a crate::config::AliasMap> {
    p.library
        .as_ref()?
        .workspace_aliases
        .iter()
        .filter_map(|(root, groups)| {
            let ns = Namespace::workspace(root)?;
            let pos = scopes.iter().position(|s| s == &ns.key)?;
            Some((pos, groups))
        })
        .min_by_key(|(pos, _)| *pos)
        .map(|(_, groups)| groups)
}

// These internal FTS labels partition the top-k scan. Visibility is still
// checked against the current live origin and provenance for every result.
const SCOPED: &str = "mbscope_v5_record";
pub(crate) fn labels(raw: &str, key: &str) -> String {
    let labels = crate::text::lexical(raw);
    if key.is_empty() {
        labels
    } else {
        format!("{labels} {SCOPED} mbscope_{key}")
    }
}
pub(crate) fn batches(query: String, local_query: &str, scopes: &[String]) -> Vec<(String, i64)> {
    if scopes.is_empty() {
        return vec![(query, 64)];
    }
    let local = scopes
        .iter()
        .map(|key| format!("mbscope_{key}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    vec![
        (format!("({local_query}) AND labels:({local})"), 64),
        (format!("({query}) NOT labels:{SCOPED}"), 24),
        (
            format!("(({query}) AND labels:{SCOPED}) NOT labels:({local})"),
            24,
        ),
    ]
}
