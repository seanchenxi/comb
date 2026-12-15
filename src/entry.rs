use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryType {
    User,
    Feedback,
    Project,
    Reference,
    /// A value comb does not know (e.g. `decision`), kept verbatim so an
    /// agent-written entry stays readable and round-trips unchanged.
    Other(String),
}

impl MemoryType {
    pub fn as_str(&self) -> &str {
        match self {
            MemoryType::User => "user",
            MemoryType::Feedback => "feedback",
            MemoryType::Project => "project",
            MemoryType::Reference => "reference",
            MemoryType::Other(s) => s,
        }
    }

    fn from_raw(s: &str) -> MemoryType {
        match s {
            "user" => MemoryType::User,
            "feedback" => MemoryType::Feedback,
            "project" => MemoryType::Project,
            "reference" => MemoryType::Reference,
            other => MemoryType::Other(other.to_string()),
        }
    }
}

impl Serialize for MemoryType {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for MemoryType {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(MemoryType::from_raw(&String::deserialize(d)?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Project,
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentFilter {
    All,
    Only(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EntryMeta {
    pub name: String,
    pub description: String,
    pub r#type: MemoryType,
    pub source: String,
    pub scope: Scope,
    pub agents: AgentFilter,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_yaml_ng::Value>,
}

impl Serialize for AgentFilter {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            AgentFilter::All => s.serialize_str("all"),
            AgentFilter::Only(v) => v.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for AgentFilter {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Str(String),
            List(Vec<String>),
        }
        match Raw::deserialize(d)? {
            Raw::Str(s) if s == "all" => Ok(AgentFilter::All),
            Raw::Str(s) => Err(serde::de::Error::custom(format!(
                "agents: expected 'all' or a list, got '{s}'"
            ))),
            Raw::List(v) => Ok(AgentFilter::Only(v)),
        }
    }
}

/// A set of entries plus warnings for the files that were skipped.
#[derive(Debug)]
pub struct EntrySet {
    pub entries: BTreeMap<String, Entry>,
    pub warnings: Vec<String>,
    /// False when the agent's store exists but could not be read: an entry
    /// missing from `entries` then says nothing about a deletion (R9).
    pub reliable: bool,
    /// Slugs the adapter saw but could not read (R11a): unknown, never a deletion.
    pub skipped: std::collections::BTreeSet<String>,
}

impl Default for EntrySet {
    fn default() -> Self {
        EntrySet {
            entries: BTreeMap::new(),
            warnings: Vec::new(),
            reliable: true,
            skipped: std::collections::BTreeSet::new(),
        }
    }
}

/// A slug becomes a file stem: restrict it so it can never escape its directory.
pub fn validate_slug(slug: &str) -> Result<()> {
    if slug.is_empty() {
        anyhow::bail!("invalid slug: empty");
    }
    if slug.chars().count() > 120 {
        anyhow::bail!("invalid slug '{slug}': longer than 120 characters");
    }
    if slug.starts_with('.') {
        anyhow::bail!("invalid slug '{slug}': starts with '.'");
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        anyhow::bail!("invalid slug '{slug}': only [A-Za-z0-9._-] allowed");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub slug: String,
    pub meta: EntryMeta,
    pub body: String,
}

/// Frontmatter tel qu'écrit sur disque : tous les champs sont optionnels.
#[derive(Deserialize)]
struct RawMeta {
    name: Option<String>,
    description: Option<String>,
    r#type: Option<MemoryType>,
    source: Option<String>,
    scope: Option<Scope>,
    agents: Option<AgentFilter>,
    updated: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_yaml_ng::Value>,
}

/// Sépare le frontmatter (entre `---\n` et une ligne `---`) du corps.
/// Sans ouverture ou sans fermeture, tout le texte est le corps.
fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches('\n') == "---" {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Frontmatter that is not valid YAML but made of simple `key: value` lines
/// (split on the first `": "`). Text fields keep the raw value; other values
/// are read as YAML when they parse alone, else kept as strings. `None` when
/// a line has another shape (indented, no key): the entry stays unreadable.
fn lenient_meta(front: &str) -> Option<RawMeta> {
    const TEXT: [&str; 6] = ["name", "description", "type", "source", "scope", "updated"];
    let mut map = serde_yaml_ng::Mapping::new();
    for line in front.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once(": ") {
            Some((k, v)) => (k, v.trim()),
            None => (line.strip_suffix(':')?, ""),
        };
        let key_ok = key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        if !key_ok {
            return None;
        }
        let value = if TEXT.contains(&key) {
            serde_yaml_ng::Value::String(value.to_string())
        } else {
            match serde_yaml_ng::from_str(value) {
                Ok(v) if !matches!(v, serde_yaml_ng::Value::Mapping(_)) => v,
                _ => serde_yaml_ng::Value::String(value.to_string()),
            }
        };
        map.insert(serde_yaml_ng::Value::String(key.to_string()), value);
    }
    serde_yaml_ng::from_value(serde_yaml_ng::Value::Mapping(map)).ok()
}

fn normalize_body(body: &str) -> String {
    let mut rest = body;
    while let Some(i) = rest.find('\n') {
        if rest[..i].trim().is_empty() {
            rest = &rest[i + 1..];
        } else {
            break;
        }
    }
    let rest = rest.trim_end_matches('\n');
    if rest.trim().is_empty() {
        String::new()
    } else {
        format!("{rest}\n")
    }
}

impl Entry {
    pub fn parse(slug: &str, text: &str, default_source: &str) -> Result<Entry> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let text = text.replace("\r\n", "\n");
        let (front, body) = split_frontmatter(&text);
        let raw = match front {
            Some(y) if !y.trim().is_empty() => match serde_yaml_ng::from_str::<RawMeta>(y) {
                Ok(raw) => raw,
                // Agents write plain `key: value` lines that are not always
                // valid YAML (`description: Tests: run make`): read those.
                Err(e) => lenient_meta(y).ok_or_else(|| {
                    anyhow::Error::new(e).context(format!("invalid frontmatter in entry '{slug}'"))
                })?,
            },
            _ => RawMeta {
                name: None,
                description: None,
                r#type: None,
                source: None,
                scope: None,
                agents: None,
                updated: None,
                extra: BTreeMap::new(),
            },
        };
        let body = normalize_body(body);
        let description = raw.description.unwrap_or_else(|| {
            body.lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().chars().take(120).collect())
                .unwrap_or_default()
        });
        Ok(Entry {
            slug: slug.to_string(),
            meta: EntryMeta {
                name: raw.name.unwrap_or_else(|| slug.to_string()),
                description,
                r#type: raw.r#type.unwrap_or(MemoryType::Project),
                source: raw.source.unwrap_or_else(|| default_source.to_string()),
                scope: raw.scope.unwrap_or(Scope::Project),
                agents: raw.agents.unwrap_or(AgentFilter::All),
                updated: raw.updated.unwrap_or_default(),
                extra: raw.extra,
            },
            body,
        })
    }

    pub fn to_text(&self) -> String {
        let yaml = serde_yaml_ng::to_string(&self.meta).expect("EntryMeta is serializable");
        format!("---\n{yaml}---\n{}", self.body)
    }

    /// SHA-256 hex du texte canonique, `updated` exclu.
    pub fn fingerprint(&self) -> String {
        let mut c = self.clone();
        c.meta.updated.clear();
        hex::encode(Sha256::digest(c.to_text().as_bytes()))
    }

    pub fn applies_to(&self, agent: &str) -> bool {
        match &self.meta.agents {
            AgentFilter::All => true,
            AgentFilter::Only(v) => v.iter().any(|a| a == agent),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_claude_auto_memory_file() {
        let text = "---\nname: Prefer tabs\ndescription: user prefers tabs\ntype: feedback\n---\n\nUse tabs.\n";
        let e = Entry::parse("prefer-tabs", text, "claude").unwrap();
        assert_eq!(e.slug, "prefer-tabs");
        assert_eq!(e.meta.name, "Prefer tabs");
        assert_eq!(e.meta.description, "user prefers tabs");
        assert_eq!(e.meta.r#type, MemoryType::Feedback);
        assert_eq!(e.meta.source, "claude");
        assert_eq!(e.meta.scope, Scope::Project);
        assert_eq!(e.meta.agents, AgentFilter::All);
        assert_eq!(e.meta.updated, "");
        assert_eq!(e.body, "Use tabs.\n");
    }

    #[test]
    fn parse_without_frontmatter_infers_defaults() {
        let long = "x".repeat(200);
        let text = format!("\n\n{long}\nsecond\n");
        let e = Entry::parse("note", &text, "copilot").unwrap();
        assert_eq!(e.meta.name, "note");
        assert_eq!(e.meta.description.chars().count(), 120);
        assert_eq!(e.meta.r#type, MemoryType::Project);
        assert_eq!(e.meta.source, "copilot");
        assert_eq!(e.meta.scope, Scope::Project);
        assert_eq!(e.meta.agents, AgentFilter::All);
        assert_eq!(e.body, format!("{long}\nsecond\n"));
    }

    #[test]
    fn partial_frontmatter_takes_defaults() {
        let e = Entry::parse("s", "---\ntype: user\n---\nHello world\n", "claude").unwrap();
        assert_eq!(e.meta.name, "s");
        assert_eq!(e.meta.description, "Hello world");
        assert_eq!(e.meta.r#type, MemoryType::User);
    }

    #[test]
    fn agents_yaml_forms() {
        let e = Entry::parse("s", "---\nagents: [claude, copilot]\n---\nb\n", "x").unwrap();
        assert_eq!(
            e.meta.agents,
            AgentFilter::Only(vec!["claude".into(), "copilot".into()])
        );
        assert!(e.applies_to("claude"));
        assert!(!e.applies_to("other"));
        let e = Entry::parse("s", "---\nagents: all\n---\nb\n", "x").unwrap();
        assert!(e.applies_to("anything"));
        assert!(e.to_text().contains("agents: all"));
    }

    #[test]
    fn malformed_frontmatter_is_error_with_slug() {
        let err =
            Entry::parse("bad-one", "---\nname: [oops\n  - nested\n---\nb\n", "x").unwrap_err();
        assert!(format!("{err:#}").contains("bad-one"));
    }

    #[test]
    fn unknown_type_is_kept_verbatim() {
        let text = "---\nname: n\ndescription: d\ntype: decision\n---\nbody\n";
        let e = Entry::parse("n", text, "claude").unwrap();
        assert_eq!(e.meta.r#type, MemoryType::Other("decision".into()));
        let out = e.to_text();
        assert!(out.contains("type: decision\n"), "{out}");
        assert_eq!(out.matches("type:").count(), 1, "{out}");
        assert_eq!(Entry::parse("n", &out, "claude").unwrap(), e);
    }

    #[test]
    fn invalid_yaml_with_simple_lines_is_parsed_leniently() {
        let text = "---\nname: Tests\ndescription: Tests: run make test first\ntype: feedback\nnote: a: b\n---\nbody\n";
        let e = Entry::parse("t", text, "claude").unwrap();
        assert_eq!(e.meta.name, "Tests");
        assert_eq!(e.meta.description, "Tests: run make test first");
        assert_eq!(e.meta.r#type, MemoryType::Feedback);
        assert_eq!(
            e.meta.extra.get("note"),
            Some(&serde_yaml_ng::Value::String("a: b".into()))
        );
        let again = Entry::parse("t", &e.to_text(), "claude").unwrap();
        assert_eq!(again, e);
    }

    #[test]
    fn lenient_parse_keeps_structured_values() {
        let text = "---\ndescription: x: y\nagents: [claude-code]\n---\nb\n";
        let e = Entry::parse("t", text, "claude").unwrap();
        assert_eq!(e.meta.agents, AgentFilter::Only(vec!["claude-code".into()]));
        assert_eq!(e.meta.description, "x: y");
    }

    #[test]
    fn unknown_frontmatter_keys_survive_roundtrip() {
        let text =
            "---\nname: n\ndescription: d\ntype: project\nzeta: 1\nalpha: [a, b]\n---\nbody\n";
        let e = Entry::parse("n", text, "claude").unwrap();
        assert_eq!(e.meta.extra.len(), 2);
        let out = e.to_text();
        assert!(out.find("alpha").unwrap() < out.find("zeta").unwrap());
        let e2 = Entry::parse("n", &out, "claude").unwrap();
        assert_eq!(e2.meta.extra, e.meta.extra);
    }

    #[test]
    fn to_text_key_order_and_updated() {
        let mut e = Entry::parse("n", "plain body\n", "claude").unwrap();
        let t = e.to_text();
        assert!(!t.contains("updated"));
        e.meta.updated = "2026-12-14T10:00:00Z".into();
        let t = e.to_text();
        let pos = |k: &str| {
            t.find(&format!("\n{k}:"))
                .or_else(|| t.find(&format!("---\n{k}:")))
                .unwrap()
        };
        assert!(pos("name") < pos("description"));
        assert!(pos("description") < pos("type"));
        assert!(pos("type") < pos("source"));
        assert!(pos("source") < pos("scope"));
        assert!(pos("scope") < pos("agents"));
        assert!(pos("agents") < pos("updated"));
        assert!(t.starts_with("---\n") && t.ends_with("---\nplain body\n"));
        let e2 = Entry::parse("n", &t, "claude").unwrap();
        assert_eq!(e2.meta.updated, "2026-12-14T10:00:00Z");
    }

    #[test]
    fn fingerprint_is_stable_across_roundtrip() {
        let text = "---\r\nname: A\r\ndescription: d\r\n---\r\n\r\nline1\r\nline2";
        let e1 = Entry::parse("a", text, "claude").unwrap();
        let t1 = e1.to_text();
        let e2 = Entry::parse("a", &t1, "claude").unwrap();
        assert_eq!(e1.fingerprint(), e2.fingerprint());
        assert_eq!(t1, e2.to_text());
        assert_eq!(e1.body, "line1\nline2\n");
        let bare = Entry::parse("b", "no frontmatter\r\nhere", "claude").unwrap();
        let again = Entry::parse("b", &bare.to_text(), "claude").unwrap();
        assert_eq!(bare.fingerprint(), again.fingerprint());
    }

    #[test]
    fn bom_before_frontmatter_is_stripped() {
        let text = "\u{FEFF}---\nname: A\ndescription: keep me\ntype: feedback\n---\n\nUse tabs.\n";
        let e = Entry::parse("a", text, "claude").unwrap();
        assert_eq!(e.meta.r#type, MemoryType::Feedback);
        assert_eq!(e.meta.description, "keep me");
        assert_eq!(e.body, "Use tabs.\n");
        let out = e.to_text();
        assert!(!out.contains('\u{FEFF}'));
        assert_eq!(crate::hidden::find_invisible(&out), None);
    }

    #[test]
    fn slug_validation() {
        for ok in ["a", "_claude-local", "a.b_c-D9", &"x".repeat(120)] {
            assert!(validate_slug(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".hidden", "..", "a/b", "a b", "é", &"x".repeat(121)] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fingerprint_ignores_updated() {
        let mut a = Entry::parse("a", "body\n", "claude").unwrap();
        let fp = a.fingerprint();
        a.meta.updated = "2030-01-01T00:00:00Z".into();
        assert_eq!(a.fingerprint(), fp);
        a.body.push_str("more\n");
        assert_ne!(a.fingerprint(), fp);
    }
}
