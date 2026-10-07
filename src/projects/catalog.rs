//! Registry publication and durable project names share one refresh boundary.
use std::path::Path;
use std::sync::{Arc, RwLock};

use super::ValidProject;
use crate::error::Result;
use crate::history::HistoryStore;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogProject {
    pub project: ValidProject,
    pub removed: bool,
}

#[derive(Clone, Default)]
pub struct ProjectCatalog(Arc<RwLock<Vec<CatalogProject>>>);

impl ProjectCatalog {
    pub fn selectable(&self) -> Vec<ValidProject> {
        self.0
            .read()
            .unwrap()
            .iter()
            .filter(|p| !p.removed)
            .map(|p| p.project.clone())
            .collect()
    }

    pub fn all(&self) -> Vec<CatalogProject> {
        self.0.read().unwrap().clone()
    }

    pub fn lookup(&self, id: &str) -> Option<CatalogProject> {
        self.0
            .read()
            .unwrap()
            .iter()
            .find(|p| p.project.id == id)
            .cloned()
    }

    pub async fn refresh(&self, path: &Path, store: &HistoryStore) -> Result<Vec<String>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let (projects, warnings) = match toml::from_str::<super::registry::RawRegistry>(&text) {
            Ok(raw) => {
                let parsed = super::registry::validate(raw);
                (Some(parsed.projects), parsed.warnings)
            }
            Err(error) => (
                None,
                vec![format!(
                    "registry.toml: {error}; retaining the saved project catalog"
                )],
            ),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let all = store
            .conn()
            .call(move |c| {
                if let Some(projects) = projects {
                    let tx = c.transaction()?;
                    tx.execute(
                        "UPDATE projects SET removed_at = ?1 WHERE removed_at IS NULL",
                        [now],
                    )?;
                    for project in projects {
                        tx.execute(
                            "INSERT INTO projects (id, name, voice_json_path, last_seen_mtime, removed_at)
                             VALUES (?1, ?2, ?3, ?4, NULL)
                             ON CONFLICT(id) DO UPDATE SET name=excluded.name,
                               voice_json_path=excluded.voice_json_path,
                               last_seen_mtime=excluded.last_seen_mtime, removed_at=NULL",
                            rusqlite::params![
                                project.id,
                                project.name,
                                project.voice_json_path.to_string_lossy(),
                                now,
                            ],
                        )?;
                    }
                    tx.commit()?;
                }
                let mut statement = c.prepare(
                    "SELECT id, name, voice_json_path, removed_at IS NOT NULL
                     FROM projects ORDER BY name, id",
                )?;
                let rows = statement
                    .query_map([], |row| {
                        Ok(CatalogProject {
                            project: ValidProject {
                                id: row.get(0)?,
                                name: row.get(1)?,
                                voice_json_path: std::path::PathBuf::from(row.get::<_, String>(2)?),
                            },
                            removed: row.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .map_err(crate::history::store::map_tokio_sqlite)?;
        *self.0.write().unwrap() = all;
        Ok(warnings)
    }

    #[cfg(test)]
    pub fn from_projects(projects: Vec<ValidProject>) -> Self {
        Self(Arc::new(RwLock::new(
            projects
                .into_iter()
                .map(|project| CatalogProject {
                    project,
                    removed: false,
                })
                .collect(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::store::NoopWipeNotifier;
    #[tokio::test]
    async fn refresh_populates_foreign_keys_and_preserves_removed_names() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open_at(
            dir.path().join("history.sqlite"),
            dir.path().join("history.sqlite-wal"),
            dir.path().join("history.sqlite-shm"),
            Arc::new(NoopWipeNotifier),
        )
        .await
        .unwrap()
        .0;
        let registry = dir.path().join("registry.toml");
        let text = "[[project]]\nid = 'p'\nname = 'Project One'\nproject_root = '/project'\n";
        std::fs::write(&registry, text).unwrap();
        let catalog = ProjectCatalog::default();
        catalog.refresh(&registry, &store).await.unwrap();
        store.conn().call(|c| {
            c.execute("INSERT INTO sessions (created_at, project_id, mode, status, raw_text, clean_text, duration_ms, transcription_model) VALUES (1, 'p', 'clipboard', 'ok', 'raw', 'clean', 1000, 'test')", [])?;
            Ok::<_, rusqlite::Error>(())
        }).await.expect("published projects must be usable as session foreign keys");
        std::fs::write(&registry, "").unwrap();
        catalog.refresh(&registry, &store).await.unwrap();
        assert!(catalog.selectable().is_empty());
        let removed = catalog.lookup("p").expect("keep the saved project name");
        assert_eq!(removed.project.name, "Project One");
        assert!(removed.removed);
        std::fs::write(&registry, text).unwrap();
        catalog.refresh(&registry, &store).await.unwrap();
        assert!(!catalog.lookup("p").unwrap().removed);

        // A malformed edit must preserve the last catalog, including after restart.
        std::fs::write(&registry, "[[project").unwrap();
        let restarted = ProjectCatalog::default();
        let warnings = restarted
            .refresh(&registry, &store)
            .await
            .expect("invalid registry should retain the durable catalog and report a warning");
        assert!(!warnings.is_empty());
        assert_eq!(restarted.lookup("p").unwrap().project.name, "Project One");
        assert!(!restarted.lookup("p").unwrap().removed);
    }
}
