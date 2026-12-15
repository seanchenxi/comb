use crate::dirs::Dirs;
use crate::fsutil::write_atomic;
use crate::git::Git;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Normalise une URL de remote en `host/owner/repo` (hôte en minuscules, chemin tel quel).
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        let (host, path) = rest.split_once('/')?;
        // Port éventuel : ne fait pas partie de l'identité.
        (host.split(':').next()?, path)
    } else {
        // Forme scp : [user@]host:path
        let rest = url.rsplit_once('@').map_or(url, |(_, r)| r);
        rest.split_once(':')?
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).trim_matches('/');
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{}", host.to_lowercase(), path))
}

/// Identité stable d'un projet : 16 hex de SHA-256, ou `_global`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    fn hashed(input: &str) -> ProjectId {
        let digest = Sha256::digest(input.as_bytes());
        ProjectId(hex::encode(digest)[..16].to_string())
    }

    /// Depuis une URL de remote ; `None` si elle n'est pas reconnue.
    pub fn from_remote(url: &str) -> Option<ProjectId> {
        normalize_remote(url).map(|n| Self::hashed(&format!("remote:{n}")))
    }

    pub fn from_name(name: &str) -> ProjectId {
        Self::hashed(&format!("name:{name}"))
    }

    /// An id read back from the vault layout (`p/<id>/`); `None` if malformed.
    pub fn parse(s: &str) -> Option<ProjectId> {
        let hashed = s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        (hashed || s == "_global").then(|| ProjectId(s.to_string()))
    }

    pub fn global() -> ProjectId {
        ProjectId("_global".into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 8 premiers caractères (messages de commit).
    pub fn short(&self) -> &str {
        &self.0[..self.0.len().min(8)]
    }
}

impl std::fmt::Display for ProjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Racine du dépôt git contenant `start` (canonicalisée).
pub fn find_repo_root(start: &Path) -> Result<PathBuf> {
    let out = Git::open(start)
        .run(&["rev-parse", "--show-toplevel"])
        .with_context(|| format!("{} is not inside a git repository", start.display()))?;
    let top = out.trim();
    if top.is_empty() {
        bail!("{} is not inside a git repository", start.display());
    }
    std::fs::canonicalize(top).with_context(|| format!("resolving {top}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedProject {
    pub id: ProjectId,
    pub name: String,
}

/// Liens chemin local ↔ projet, persistés dans `<state>/links.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    #[serde(flatten)]
    map: BTreeMap<PathBuf, LinkedProject>,
}

fn canon(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Links {
    fn path(dirs: &Dirs) -> PathBuf {
        dirs.state.join("links.yaml")
    }

    pub fn load(dirs: &Dirs) -> Result<Links> {
        let path = Self::path(dirs);
        match std::fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => Ok(Links::default()),
            Ok(text) => serde_yaml_ng::from_str(&text)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Links::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, dirs: &Dirs) -> Result<()> {
        write_atomic(
            &Self::path(dirs),
            serde_yaml_ng::to_string(self)?.as_bytes(),
        )
    }

    pub fn resolve(&self, path: &Path) -> Option<LinkedProject> {
        self.map.get(&canon(path)).cloned()
    }

    /// Lie `path` à un projet. Les liens vers des chemins disparus pour le même id
    /// (dossier déplacé) sont retirés.
    pub fn link(&mut self, path: &Path, project: LinkedProject) {
        let key = canon(path);
        self.map
            .retain(|p, v| *p == key || v.id != project.id || p.exists());
        self.map.insert(key, project);
    }

    pub fn iter(&self) -> impl Iterator<Item = (&PathBuf, &LinkedProject)> {
        self.map.iter()
    }

    pub fn find_by_id(&self, id: &ProjectId) -> Option<(&PathBuf, &LinkedProject)> {
        self.map.iter().find(|(_, v)| &v.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_repo_different_url_forms() {
        let forms = [
            "git@github.com:Xi/App.git",
            "ssh://git@github.com/Xi/App",
            "https://user@GitHub.com/Xi/App.git/",
            "https://GITHUB.COM/Xi/App",
        ];
        for f in forms {
            assert_eq!(
                normalize_remote(f).as_deref(),
                Some("github.com/Xi/App"),
                "{f}"
            );
        }
        let ids: Vec<_> = forms
            .iter()
            .map(|f| ProjectId::from_remote(f).unwrap())
            .collect();
        assert!(ids.windows(2).all(|w| w[0] == w[1]));
        assert_ne!(
            ids[0],
            ProjectId::from_remote("git@github.com:xi/app.git").unwrap()
        );
        assert_eq!(ids[0].as_str().len(), 16);
        assert_eq!(ids[0].short().len(), 8);
        assert_eq!(normalize_remote("nonsense"), None);
    }

    #[test]
    fn no_remote_requires_name() {
        let tmp = tempfile::tempdir().unwrap();
        let git = Git::open(tmp.path());
        git.run(&["init", "-q"]).unwrap();
        assert_eq!(git.origin_url().unwrap(), None);
        assert_eq!(
            find_repo_root(tmp.path()).unwrap(),
            std::fs::canonicalize(tmp.path()).unwrap()
        );
        assert!(find_repo_root(&std::env::temp_dir().join("comb-no-such-dir")).is_err());
        assert_ne!(ProjectId::from_name("a"), ProjectId::from_name("b"));
        assert_eq!(ProjectId::from_name("a"), ProjectId::from_name("a"));
        assert_ne!(
            ProjectId::from_name("a"),
            ProjectId::from_remote("https://a/b").unwrap()
        );
        assert_eq!(ProjectId::global().as_str(), "_global");
    }

    fn lp(name: &str) -> LinkedProject {
        LinkedProject {
            id: ProjectId::from_name(name),
            name: name.into(),
        }
    }

    #[test]
    fn link_survives_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let d = Dirs::from_root(Some(tmp.path().join("h"))).unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        let mut l = Links::load(&d).unwrap();
        assert_eq!(l.resolve(&proj), None);
        l.link(&proj, lp("p"));
        l.save(&d).unwrap();
        assert_eq!(Links::load(&d).unwrap().resolve(&proj), Some(lp("p")));
        assert_eq!(
            Links::load(&d).unwrap().resolve(&tmp.path().join("other")),
            None
        );
    }

    #[test]
    fn relink_moved_folder_keeps_id() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&new).unwrap();
        let mut l = Links::default();
        l.link(&old, lp("p"));
        // Dossier déplacé : l'ancien chemin disparaît, le nouveau reprend l'id.
        std::fs::remove_dir(&old).unwrap();
        let id = l.find_by_id(&ProjectId::from_name("p")).unwrap().1.clone();
        l.link(&new, id.clone());
        assert_eq!(l.resolve(&new).unwrap().id, id.id);
        assert_eq!(l.map.len(), 1);
        // Ancien chemin encore présent : les deux liens coexistent.
        let third = tmp.path().join("third");
        std::fs::create_dir(&third).unwrap();
        l.link(&third, id);
        assert_eq!(l.map.len(), 2);
    }
}
