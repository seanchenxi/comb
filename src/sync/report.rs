//! Human-readable (French) rendering of the reports.

use super::info::{ChangeKind, EntryDiff, InitReport, LinkReport, ProjectLine, StatusReport};
use super::{SyncOp, SyncReport};

fn warn(w: &[String]) {
    for line in w {
        eprintln!("comb : avertissement : {line}");
    }
}

pub fn sync(op: &SyncOp, r: &SyncReport, quiet: bool, dry_run: bool) {
    if r.hook_skipped {
        return;
    }
    warn(&r.warnings);
    if !r.conflicts.is_empty() {
        eprintln!(
            "comb : conflit sur {} — résolvez les marqueurs <<<<<<< / >>>>>>> puis relancez `comb push`",
            r.conflicts.join(", ")
        );
    }
    if quiet {
        return;
    }
    let prefix = if dry_run { "(simulation) " } else { "" };
    if r.nothing_to_do {
        println!("{prefix}rien à faire");
        return;
    }
    if !matches!(op, SyncOp::Pull) {
        match &r.committed {
            Some(c) => println!(
                "{prefix}commit {} ({} entrées)",
                &c[..c.len().min(8)],
                r.changed
            ),
            None if dry_run && r.changed > 0 => {
                println!("{prefix}{} entrées à envoyer au coffre", r.changed)
            }
            None => {}
        }
        if r.pushed {
            println!("{prefix}coffre à jour (poussé)");
        } else if r.pending {
            println!("{prefix}hors ligne : commit en attente de push");
        }
    }
    if !r.rendered.is_empty() {
        println!("{prefix}{} fichiers rendus :", r.rendered.len());
        for p in &r.rendered {
            println!("  {}", p.display());
        }
    }
    if r.committed.is_none() && !r.pushed && r.rendered.is_empty() && r.conflicts.is_empty() {
        println!("{prefix}à jour");
    }
}

pub fn init(r: &InitReport) {
    warn(&r.warnings);
    println!(
        "coffre {} prêt (clone : {}, config : {})",
        r.vault,
        r.clone.display(),
        r.config.display()
    );
}

pub fn link(r: &LinkReport) {
    println!(
        "{} lié au projet {} ({})",
        r.path.display(),
        r.name,
        &r.id[..r.id.len().min(8)]
    );
}

pub fn ls(projects: &[ProjectLine]) {
    if projects.is_empty() {
        println!("aucun projet dans le coffre");
    }
    for p in projects {
        println!("{}  {}", &p.id[..p.id.len().min(8)], p.name);
    }
}

fn kind(k: ChangeKind) -> &'static str {
    match k {
        ChangeKind::Added => "ajouté",
        ChangeKind::Modified => "modifié",
        ChangeKind::Deleted => "supprimé",
    }
}

pub fn status(r: &StatusReport) {
    warn(&r.warnings);
    println!(
        "projet {} ({})",
        r.name,
        &r.project[..r.project.len().min(8)]
    );
    if r.local.is_empty() && r.remote.is_empty() && r.conflicts.is_empty() {
        println!("à jour");
    }
    for c in &r.local {
        println!("  {} localement : {}", kind(c.change), c.slug);
    }
    for c in &r.remote {
        println!("  {} dans le coffre : {}", kind(c.change), c.slug);
    }
    for c in &r.conflicts {
        println!("  conflit : {c}");
    }
    if r.pending_commits > 0 {
        println!("  {} commit(s) en attente de push", r.pending_commits);
    }
}

pub fn diff(d: &[EntryDiff]) {
    if d.is_empty() {
        println!("aucune différence");
    }
    for e in d {
        print!("{}", e.patch);
    }
}
