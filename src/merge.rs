//! Three-way merge of memory sets (`merge_sets`) and composition of the
//! local set from per-agent views (`compose_local`, ruling R9).

use crate::entry::{Entry, EntryMeta, EntrySet};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MergeOutcome {
    pub merged: BTreeMap<String, Entry>,
    pub conflicts: Vec<String>,
    pub local_changed: bool,
    pub remote_changed: bool,
}

fn same(a: Option<&Entry>, b: Option<&Entry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.fingerprint() == b.fingerprint(),
        _ => false,
    }
}

/// Field-wise three-way pick: unchanged on both sides → base; changed on one
/// side → that side; changed on both → local's value.
fn pick<T: Clone + PartialEq>(b: &T, l: &T, r: &T) -> T {
    if l == b && r != b {
        r.clone()
    } else {
        l.clone()
    }
}

/// Structural three-way merge of the frontmatter (R14). `updated` = max.
fn merge_meta(b: &EntryMeta, l: &EntryMeta, r: &EntryMeta) -> EntryMeta {
    let mut extra = BTreeMap::new();
    let keys: BTreeSet<&String> = b
        .extra
        .keys()
        .chain(l.extra.keys())
        .chain(r.extra.keys())
        .collect();
    for k in keys {
        if let Some(v) = pick(&b.extra.get(k), &l.extra.get(k), &r.extra.get(k)) {
            extra.insert(k.clone(), v.clone());
        }
    }
    EntryMeta {
        name: pick(&b.name, &l.name, &r.name),
        description: pick(&b.description, &l.description, &r.description),
        r#type: pick(&b.r#type, &l.r#type, &r.r#type),
        source: pick(&b.source, &l.source, &r.source),
        scope: pick(&b.scope, &l.scope, &r.scope),
        agents: pick(&b.agents, &l.agents, &r.agents),
        updated: std::cmp::max(&l.updated, &r.updated).clone(),
        extra,
    }
}

/// Both sides changed (or both added) the entry differently: frontmatter
/// merged field by field, bodies merged line by line (R14).
/// Returns the entry and whether the body is a conflict.
fn merge_entry(base: Option<&Entry>, l: &Entry, r: &Entry) -> (Entry, bool) {
    let (meta, base_body) = match base {
        Some(b) => (merge_meta(&b.meta, &l.meta, &r.meta), b.body.as_str()),
        // Both added (R14 amended): no common ancestor, local's meta wins.
        None => {
            let mut meta = l.meta.clone();
            meta.updated = std::cmp::max(&l.meta.updated, &r.meta.updated).clone();
            (meta, "")
        }
    };
    let (body, conflict) = match diffy::merge(base_body, &l.body, &r.body) {
        Ok(body) => (body, false),
        Err(text) => (text, true),
    };
    let body = if conflict && !body.ends_with('\n') {
        format!("{body}\n")
    } else {
        body
    };
    (
        Entry {
            slug: l.slug.clone(),
            meta,
            body,
        },
        conflict,
    )
}

pub fn merge_sets(
    base: &BTreeMap<String, Entry>,
    local: &BTreeMap<String, Entry>,
    remote: &BTreeMap<String, Entry>,
) -> MergeOutcome {
    let mut out = MergeOutcome::default();
    let slugs: BTreeSet<&String> = base
        .keys()
        .chain(local.keys())
        .chain(remote.keys())
        .collect();
    for slug in slugs {
        let (b, l, r) = (base.get(slug), local.get(slug), remote.get(slug));
        let l_changed = !same(b, l);
        let r_changed = !same(b, r);
        out.local_changed |= l_changed;
        out.remote_changed |= r_changed;
        let result = if !r_changed || same(l, r) {
            l.cloned()
        } else if !l_changed {
            r.cloned()
        } else {
            match (l, r) {
                // modification beats deletion (both cases need b present)
                (None, r) => r.cloned(),
                (l, None) => l.cloned(),
                (Some(l), Some(r)) => {
                    let (e, conflict) = merge_entry(b, l, r);
                    if conflict {
                        out.conflicts.push(slug.clone());
                    }
                    Some(e)
                }
            }
        };
        if let Some(e) = result {
            out.merged.insert(slug.clone(), e);
        }
    }
    out
}

/// What one agent shows right now.
pub struct AgentView<'a> {
    pub agent: &'a str,
    pub set: &'a EntrySet,
    /// False when the agent's store keeps only the body (frontmatter comes from base).
    pub carries_meta: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Composed {
    pub local: BTreeMap<String, Entry>,
    pub warnings: Vec<String>,
}

pub fn compose_local(
    base: &BTreeMap<String, Entry>,
    views: &[AgentView],
    seen: &BTreeMap<String, BTreeMap<String, String>>,
) -> Composed {
    let mut out = Composed::default();
    // R11c: a reliable view wiping out most of what it showed is not trusted.
    let distrust: Vec<bool> = views
        .iter()
        .map(|v| {
            let Some(sn) = seen.get(v.agent).filter(|m| !m.is_empty()) else {
                return false;
            };
            let gone = sn
                .keys()
                .filter(|s| {
                    base.contains_key(*s)
                        && !v.set.entries.contains_key(*s)
                        && !v.set.skipped.contains(*s)
                })
                .count();
            let bad = v.set.reliable && gone >= 3 && gone * 2 > sn.len();
            if bad {
                out.warnings.push(format!(
                    "{} lost {gone} of {} entries it showed before; ignoring those deletions",
                    v.agent,
                    sn.len()
                ));
            }
            bad
        })
        .collect();
    let slugs: BTreeSet<&String> = base
        .keys()
        .chain(views.iter().flat_map(|v| v.set.entries.keys()))
        .collect();
    for slug in slugs {
        let b = base.get(slug);
        // (agent, proposed version; None = deletion)
        let mut changes: Vec<(&str, Option<Entry>)> = Vec::new();
        for (v, distrusted) in views.iter().zip(&distrust) {
            if v.set.skipped.contains(slug) {
                continue;
            }
            let seen_fp = seen.get(v.agent).and_then(|m| m.get(slug));
            match v.set.entries.get(slug) {
                Some(shown) => {
                    if seen_fp == Some(&shown.fingerprint()) {
                        continue;
                    }
                    let proposed = match b {
                        Some(b) if !v.carries_meta => {
                            let mut meta = b.meta.clone();
                            if !shown.meta.updated.is_empty() {
                                meta.updated = shown.meta.updated.clone();
                            }
                            Entry {
                                slug: slug.clone(),
                                meta,
                                body: shown.body.clone(),
                            }
                        }
                        _ => shown.clone(),
                    };
                    if !same(b, Some(&proposed)) {
                        changes.push((v.agent, Some(proposed)));
                    }
                }
                None => {
                    if seen_fp.is_some() && v.set.reliable && !distrusted && b.is_some() {
                        changes.push((v.agent, None));
                    }
                }
            }
        }
        let chosen = match changes.as_slice() {
            [] => b.cloned(),
            [(_, first), rest @ ..]
                if rest.iter().all(|(_, x)| same(first.as_ref(), x.as_ref())) =>
            {
                first.clone()
            }
            _ => {
                // Disagreement: the newest edit wins; an edit beats a deletion.
                let winner = changes
                    .iter()
                    .filter_map(|(a, x)| x.as_ref().map(|e| (*a, e)))
                    .fold(None::<(&str, &Entry)>, |best, (a, e)| match best {
                        Some((_, be)) if be.meta.updated >= e.meta.updated => best,
                        _ => Some((a, e)),
                    })
                    .expect("a disagreement has at least one edit");
                let agents: Vec<&str> = changes.iter().map(|(a, _)| *a).collect();
                out.warnings.push(format!(
                    "entry '{slug}' changed differently by {}; kept the newest ({})",
                    agents.join(", "),
                    winner.0
                ));
                Some(winner.1.clone())
            }
        };
        if let Some(e) = chosen {
            out.local.insert(slug.clone(), e);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::MemoryType;

    fn e(slug: &str, body: &str) -> Entry {
        Entry::parse(
            slug,
            &format!("---\nname: {slug}\ndescription: d\ntype: feedback\n---\n{body}"),
            "claude-code",
        )
        .unwrap()
    }

    fn at(mut x: Entry, updated: &str) -> Entry {
        x.meta.updated = updated.into();
        x
    }

    fn set(es: &[Entry]) -> BTreeMap<String, Entry> {
        es.iter().map(|x| (x.slug.clone(), x.clone())).collect()
    }

    const B: &str = "one\ntwo\nthree\nfour\nfive\n";

    #[test]
    fn remote_only_change_wins() {
        let b = set(&[e("a", B)]);
        let r = set(&[e("a", "one\nTWO\nthree\nfour\nfive\n")]);
        let o = merge_sets(&b, &b, &r);
        assert_eq!(o.merged, r);
        assert!(o.conflicts.is_empty());
        assert!(!o.local_changed && o.remote_changed);
    }

    #[test]
    fn local_only_change_wins() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\ntwo\nthree\nfour\nFIVE\n")]);
        let o = merge_sets(&b, &l, &b);
        assert_eq!(o.merged, l);
        assert!(o.conflicts.is_empty());
        assert!(o.local_changed && !o.remote_changed);
    }

    #[test]
    fn local_addition_is_kept() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", B), e("new", "x\n")]);
        let o = merge_sets(&b, &l, &b);
        assert_eq!(o.merged, l);
        assert!(o.local_changed && !o.remote_changed);
    }

    #[test]
    fn remote_addition_is_taken() {
        let b = BTreeMap::new();
        let r = set(&[e("new", "x\n")]);
        let o = merge_sets(&b, &b, &r);
        assert_eq!(o.merged, r);
        assert!(!o.local_changed && o.remote_changed);
    }

    #[test]
    fn local_deletion_applies() {
        let b = set(&[e("a", B), e("k", "keep\n")]);
        let l = set(&[e("k", "keep\n")]);
        let o = merge_sets(&b, &l, &b);
        assert_eq!(o.merged, l);
        assert!(o.local_changed && !o.remote_changed);
    }

    #[test]
    fn remote_deletion_applies() {
        let b = set(&[e("a", B)]);
        let o = merge_sets(&b, &b, &BTreeMap::new());
        assert!(o.merged.is_empty());
        assert!(!o.local_changed && o.remote_changed);
    }

    #[test]
    fn remote_modification_beats_local_deletion() {
        let b = set(&[e("a", B)]);
        let r = set(&[e("a", "changed\n")]);
        let o = merge_sets(&b, &BTreeMap::new(), &r);
        assert_eq!(o.merged, r);
        assert!(o.conflicts.is_empty());
        assert!(o.local_changed && o.remote_changed);
    }

    #[test]
    fn local_modification_beats_remote_deletion() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "changed\n")]);
        let o = merge_sets(&b, &l, &BTreeMap::new());
        assert_eq!(o.merged, l);
        assert!(o.conflicts.is_empty());
    }

    #[test]
    fn both_changed_different_lines_merge() {
        let b = set(&[at(e("a", B), "2026-01-01T00:00:00Z")]);
        let l = set(&[at(
            e("a", "ONE\ntwo\nthree\nfour\nfive\n"),
            "2026-02-01T00:00:00Z",
        )]);
        let r = set(&[at(
            e("a", "one\ntwo\nthree\nfour\nFIVE\n"),
            "2026-03-01T00:00:00Z",
        )]);
        let o = merge_sets(&b, &l, &r);
        assert!(o.conflicts.is_empty(), "{:?}", o.merged);
        let m = &o.merged["a"];
        assert_eq!(m.body, "ONE\ntwo\nthree\nfour\nFIVE\n");
        assert_eq!(m.meta.r#type, MemoryType::Feedback);
        assert_eq!(m.meta.source, "claude-code");
        // differing `updated` stamps never conflict: the newest is kept
        assert_eq!(m.meta.updated, "2026-03-01T00:00:00Z");
        assert!(o.local_changed && o.remote_changed);
    }

    #[test]
    fn both_changed_same_line_conflicts() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\nLOCAL\nthree\nfour\nfive\n")]);
        let r = set(&[e("a", "one\nREMOTE\nthree\nfour\nfive\n")]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(o.conflicts, ["a"]);
        let m = &o.merged["a"];
        assert!(m.body.contains("LOCAL") && m.body.contains("REMOTE"));
        assert_eq!(m.meta, l["a"].meta);
    }

    fn with_desc(mut x: Entry, d: &str) -> Entry {
        x.meta.description = d.into();
        x
    }

    #[test]
    fn conflict_body_has_no_nested_frontmatter() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\nLOCAL\nthree\nfour\nfive\n")]);
        let r = set(&[e("a", "one\nREMOTE\nthree\nfour\nfive\n")]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(o.conflicts, ["a"]);
        let m = &o.merged["a"];
        let text = m.to_text();
        assert_eq!(text.matches("---\nname:").count(), 1, "{text}");
        assert!(!m.body.contains("name:"), "{}", m.body);
        assert!(m.body.contains("<<<<<<<") && m.body.contains(">>>>>>>"));
    }

    #[test]
    fn meta_changed_on_one_side_merges_cleanly() {
        let b = set(&[e("a", B)]);
        let l = set(&[with_desc(e("a", B), "new desc")]);
        let r = set(&[e("a", "one\nTWO\nthree\nfour\nfive\n")]);
        let o = merge_sets(&b, &l, &r);
        assert!(o.conflicts.is_empty());
        let m = &o.merged["a"];
        assert_eq!(m.meta.description, "new desc");
        assert_eq!(m.body, "one\nTWO\nthree\nfour\nfive\n");
    }

    #[test]
    fn meta_changed_on_both_sides_takes_local() {
        let b = set(&[e("a", B)]);
        let l = set(&[with_desc(
            e("a", "one\nLOCAL\nthree\nfour\nfive\n"),
            "local d",
        )]);
        let r = set(&[with_desc(
            e("a", "one\ntwo\nthree\nfour\nFIVE\n"),
            "remote d",
        )]);
        let o = merge_sets(&b, &l, &r);
        assert!(o.conflicts.is_empty());
        let m = &o.merged["a"];
        assert_eq!(m.meta.description, "local d");
        assert_eq!(m.body, "one\nLOCAL\nthree\nfour\nFIVE\n");
    }

    fn with_extra(mut x: Entry, k: &str, v: &str) -> Entry {
        x.meta.extra.insert(k.into(), v.into());
        x
    }

    #[test]
    fn both_added_differing_meta_keeps_local_meta() {
        let l = set(&[at(with_desc(e("a", "same\n"), "local d"), "2026-01-01")]);
        let r = set(&[at(with_desc(e("a", "same\n"), "remote d"), "2026-02-01")]);
        let o = merge_sets(&BTreeMap::new(), &l, &r);
        assert!(o.conflicts.is_empty());
        let m = &o.merged["a"];
        assert_eq!(m.meta.description, "local d");
        assert_eq!(m.meta.updated, "2026-02-01");
    }

    #[test]
    fn both_added_differing_meta_with_body_conflict_keeps_local_meta() {
        let l = set(&[with_desc(e("a", "local\n"), "local d")]);
        let r = set(&[with_desc(e("a", "remote\n"), "remote d")]);
        let o = merge_sets(&BTreeMap::new(), &l, &r);
        assert_eq!(o.conflicts, vec!["a"]);
        let m = &o.merged["a"];
        assert_eq!(m.meta.description, "local d");
        assert_eq!(m.body.matches("<<<<<<<").count(), 1, "{}", m.body);
    }

    #[test]
    fn extra_key_added_on_one_side_is_kept() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\nLOCAL\nthree\nfour\nfive\n")]);
        let r = set(&[with_extra(e("a", B), "k", "v")]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(o.merged["a"].meta.extra.get("k"), Some(&"v".into()));
        let o = merge_sets(&b, &r, &l);
        assert_eq!(o.merged["a"].meta.extra.get("k"), Some(&"v".into()));
    }

    #[test]
    fn extra_key_removed_on_one_side_is_removed() {
        let b = set(&[with_extra(e("a", B), "k", "v")]);
        let l = set(&[with_extra(
            e("a", "one\nLOCAL\nthree\nfour\nfive\n"),
            "k",
            "v",
        )]);
        let r = set(&[e("a", B)]);
        let o = merge_sets(&b, &l, &r);
        assert!(o.merged["a"].meta.extra.is_empty());
        let o = merge_sets(&b, &r, &l);
        assert!(o.merged["a"].meta.extra.is_empty());
    }

    #[test]
    fn agents_changed_on_one_side_wins() {
        use crate::entry::AgentFilter;
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\nLOCAL\nthree\nfour\nfive\n")]);
        let mut rr = e("a", B);
        rr.meta.agents = AgentFilter::Only(vec!["copilot".into()]);
        let r = set(&[rr]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(
            o.merged["a"].meta.agents,
            AgentFilter::Only(vec!["copilot".into()])
        );
        assert_eq!(o.merged["a"].body, "one\nLOCAL\nthree\nfour\nfive\n");
    }

    #[test]
    fn meta_both_changed_with_body_conflict_single_frontmatter() {
        let b = set(&[e("a", B)]);
        let l = set(&[with_desc(e("a", "one\nL\nthree\nfour\nfive\n"), "local d")]);
        let r = set(&[with_desc(e("a", "one\nR\nthree\nfour\nfive\n"), "remote d")]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(o.conflicts, vec!["a"]);
        let m = &o.merged["a"];
        assert_eq!(m.meta.description, "local d");
        assert!(!m.body.contains("---"), "{}", m.body);
        assert_eq!(m.to_text().matches("name:").count(), 1);
    }

    #[test]
    fn both_made_same_change_is_clean() {
        let b = set(&[e("a", B)]);
        let x = set(&[e("a", "same\n")]);
        let o = merge_sets(&b, &x, &x);
        assert_eq!(o.merged, x);
        assert!(o.conflicts.is_empty());
    }

    #[test]
    fn both_added_same_slug_different_text_conflicts() {
        let b = BTreeMap::new();
        let l = set(&[e("s", "local idea\n")]);
        let r = set(&[e("s", "remote idea\n")]);
        let o = merge_sets(&b, &l, &r);
        assert_eq!(o.conflicts, ["s"]);
        assert!(o.merged["s"].body.contains("local idea"));
        assert!(o.merged["s"].body.contains("remote idea"));
    }

    #[test]
    fn conflict_markers_are_valid_markdown_entry() {
        let b = set(&[e("a", B)]);
        let l = set(&[e("a", "one\nLOCAL\nthree\nfour\nfive\n")]);
        let r = set(&[e("a", "one\nREMOTE\nthree\nfour\nfive\n")]);
        let o = merge_sets(&b, &l, &r);
        let text = o.merged["a"].to_text();
        let back = Entry::parse("a", &text, "x").unwrap();
        assert!(back.body.contains("<<<<<<<"), "{text}");
        assert!(back.body.contains(">>>>>>>"), "{text}");
        assert_eq!(back.fingerprint(), o.merged["a"].fingerprint());
    }

    #[test]
    fn nothing_changed_reports_no_change() {
        let b = set(&[e("a", B), e("b", "x\n")]);
        let o = merge_sets(&b, &b, &b);
        assert_eq!(o.merged, b);
        assert!(!o.local_changed && !o.remote_changed && o.conflicts.is_empty());
    }

    // ---- compose_local (R9) ----

    fn view_set(es: &[Entry], reliable: bool) -> EntrySet {
        EntrySet {
            entries: set(es),
            reliable,
            ..Default::default()
        }
    }

    fn seen_of(pairs: &[(&str, &[Entry])]) -> BTreeMap<String, BTreeMap<String, String>> {
        pairs
            .iter()
            .map(|(agent, es)| {
                (
                    agent.to_string(),
                    es.iter()
                        .map(|x| (x.slug.clone(), x.fingerprint()))
                        .collect(),
                )
            })
            .collect()
    }

    /// What Copilot shows for an entry: body only, its own meta.
    fn copilot_form(slug: &str, body: &str) -> Entry {
        Entry::parse(slug, body, "copilot").unwrap()
    }

    #[test]
    fn unchanged_views_yield_base() {
        let base = set(&[e("a", "x\n"), e("b", "y\n")]);
        let claude = view_set(&[e("a", "x\n"), e("b", "y\n")], true);
        let cp = [copilot_form("a", "x\n"), copilot_form("b", "y\n")];
        let copilot = view_set(&cp, true);
        let seen = seen_of(&[
            ("claude-code", &[e("a", "x\n"), e("b", "y\n")]),
            ("copilot", &cp),
        ]);
        let views = [
            AgentView {
                agent: "claude-code",
                set: &claude,
                carries_meta: true,
            },
            AgentView {
                agent: "copilot",
                set: &copilot,
                carries_meta: false,
            },
        ];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local, base);
        assert!(c.warnings.is_empty());
        // first run: nothing seen yet, views identical to base → still base, no warning
        let c = compose_local(&base, &views[..1], &BTreeMap::new());
        assert_eq!(c.local, base);
        assert!(c.warnings.is_empty());
    }

    #[test]
    fn single_changer_wins() {
        let base = set(&[e("a", "x\n")]);
        let claude = view_set(&[e("a", "edited\n")], true);
        let cp = [copilot_form("a", "x\n")];
        let copilot = view_set(&cp, true);
        let seen = seen_of(&[("claude-code", &[e("a", "x\n")]), ("copilot", &cp)]);
        let views = [
            AgentView {
                agent: "claude-code",
                set: &claude,
                carries_meta: true,
            },
            AgentView {
                agent: "copilot",
                set: &copilot,
                carries_meta: false,
            },
        ];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local["a"], e("a", "edited\n"));
        assert!(c.warnings.is_empty());
    }

    #[test]
    fn copilot_change_keeps_base_meta() {
        let base = set(&[e("a", "x\n")]);
        let claude = view_set(&[e("a", "x\n")], true);
        let copilot = view_set(&[copilot_form("a", "copilot edit\n")], true);
        let seen = seen_of(&[
            ("claude-code", &[e("a", "x\n")]),
            ("copilot", &[copilot_form("a", "x\n")]),
        ]);
        let views = [
            AgentView {
                agent: "claude-code",
                set: &claude,
                carries_meta: true,
            },
            AgentView {
                agent: "copilot",
                set: &copilot,
                carries_meta: false,
            },
        ];
        let c = compose_local(&base, &views, &seen);
        let got = &c.local["a"];
        assert_eq!(got.body, "copilot edit\n");
        assert_eq!(got.meta.name, "a");
        assert_eq!(got.meta.r#type, MemoryType::Feedback);
        assert_eq!(got.meta.source, "claude-code");
        assert_eq!(got.meta.description, "d");
        assert!(c.warnings.is_empty());
    }

    #[test]
    fn unseen_new_entry_is_added() {
        let base = set(&[e("a", "x\n")]);
        let fresh = copilot_form("copilot-m-9", "new fact\n");
        let copilot = view_set(&[copilot_form("a", "x\n"), fresh.clone()], true);
        let seen = seen_of(&[("copilot", &[copilot_form("a", "x\n")])]);
        let views = [AgentView {
            agent: "copilot",
            set: &copilot,
            carries_meta: false,
        }];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local["a"], base["a"]);
        assert_eq!(c.local["copilot-m-9"], fresh);
        assert_eq!(c.local.len(), 2);
    }

    #[test]
    fn seen_then_absent_is_deletion() {
        let base = set(&[e("a", "x\n"), e("b", "y\n")]);
        let claude = view_set(&[e("b", "y\n")], true);
        let seen = seen_of(&[("claude-code", &[e("a", "x\n"), e("b", "y\n")])]);
        let views = [AgentView {
            agent: "claude-code",
            set: &claude,
            carries_meta: true,
        }];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local, set(&[e("b", "y\n")]));
        // never seen and absent: not a deletion
        let c = compose_local(&base, &views, &BTreeMap::new());
        assert_eq!(c.local, base);
    }

    #[test]
    fn unreliable_view_never_deletes() {
        let base = set(&[e("a", "x\n"), e("b", "y\n")]);
        let cp = [copilot_form("a", "x\n"), copilot_form("b", "y\n")];
        let broken = view_set(&[], false);
        let seen = seen_of(&[("copilot", &cp)]);
        let views = [AgentView {
            agent: "copilot",
            set: &broken,
            carries_meta: false,
        }];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local, base);
    }

    #[test]
    fn two_changers_newest_updated_wins_with_warning() {
        let base = set(&[e("a", "x\n")]);
        let claude = view_set(&[at(e("a", "claude says\n"), "2026-12-14T10:00:00Z")], true);
        let copilot = view_set(
            &[at(
                copilot_form("a", "copilot says\n"),
                "2026-12-14T11:00:00Z",
            )],
            true,
        );
        let seen = seen_of(&[
            ("claude-code", &[e("a", "x\n")]),
            ("copilot", &[copilot_form("a", "x\n")]),
        ]);
        let views = [
            AgentView {
                agent: "claude-code",
                set: &claude,
                carries_meta: true,
            },
            AgentView {
                agent: "copilot",
                set: &copilot,
                carries_meta: false,
            },
        ];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local["a"].body, "copilot says\n");
        assert_eq!(c.local["a"].meta.r#type, MemoryType::Feedback);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(c.warnings[0].contains('a') && c.warnings[0].contains("copilot"));
    }

    #[test]
    fn entry_for_no_active_agent_is_kept() {
        let mut other = e("o", "for another agent\n");
        other.meta.agents = crate::entry::AgentFilter::Only(vec!["cursor".into()]);
        let base = set(&[e("a", "x\n"), other]);
        let claude = view_set(&[e("a", "x\n")], true);
        let seen = seen_of(&[("claude-code", &[e("a", "x\n")])]);
        let views = [AgentView {
            agent: "claude-code",
            set: &claude,
            carries_meta: true,
        }];
        let c = compose_local(&base, &views, &seen);
        assert_eq!(c.local, base);
        assert_eq!(c.local.len(), 2);
    }

    fn claude_view(set: &EntrySet) -> [AgentView<'_>; 1] {
        [AgentView {
            agent: "claude-code",
            set,
            carries_meta: true,
        }]
    }

    #[test]
    fn skipped_claude_file_is_not_a_deletion() {
        let base = set(&[e("a", "x\n"), e("b", "y\n")]);
        let mut shown = view_set(&[e("b", "y\n")], true);
        shown.skipped.insert("a".into());
        let seen = seen_of(&[("claude-code", &[e("a", "x\n"), e("b", "y\n")])]);
        let c = compose_local(&base, &claude_view(&shown), &seen);
        assert_eq!(c.local, base);
    }

    fn many(n: usize) -> Vec<Entry> {
        (0..n).map(|i| e(&format!("s{i}"), "x\n")).collect()
    }

    #[test]
    fn mass_deletion_is_ignored_with_warning() {
        let all = many(4);
        let base = set(&all);
        let shown = view_set(&all[3..], true);
        let seen = seen_of(&[("claude-code", &all)]);
        let c = compose_local(&base, &claude_view(&shown), &seen);
        assert_eq!(c.local, base);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(c.warnings[0].contains("claude-code") && c.warnings[0].contains('3'));
    }

    #[test]
    fn small_deletion_still_propagates() {
        let all = many(5);
        let base = set(&all);
        let shown = view_set(&all[2..], true);
        let seen = seen_of(&[("claude-code", &all)]);
        let c = compose_local(&base, &claude_view(&shown), &seen);
        assert_eq!(c.local, set(&all[2..]));
        assert!(c.warnings.is_empty());
    }
}
