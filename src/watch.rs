use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use notify::RecursiveMode;
use notify_debouncer_full::{new_debouncer, DebounceEventResult};

use crate::{db::Db, ingest::Ingestor};

pub fn run(root: &Path, db: Arc<Db>) -> Result<()> {
    let ingestor = Ingestor::new(db);
    let initial = ingestor.run_full(root)?;
    tracing::info!("initial watch ingest complete: {initial}");

    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer =
        new_debouncer(Duration::from_millis(500), None, tx).context("create file watcher")?;
    debouncer
        .watch(root, RecursiveMode::Recursive)
        .with_context(|| format!("watch {}", root.display()))?;

    for result in rx {
        match result {
            DebounceEventResult::Ok(events) => {
                for event in events {
                    if event.event.need_rescan() {
                        match ingestor.run_full(root) {
                            Ok(stats) => tracing::info!("watch rescan complete: {stats}"),
                            Err(e) => tracing::warn!("watch rescan failed: {e}"),
                        }
                        continue;
                    }

                    for path in normalized_paths(root, event.event.paths) {
                        match ingestor.upsert_path(root, &path) {
                            Ok(stats) => {
                                if stats.files_indexed > 0
                                    || stats.files_deleted > 0
                                    || stats.files_skipped > 0
                                {
                                    tracing::info!("watch update for {}: {stats}", path.display());
                                }
                            }
                            Err(e) => {
                                tracing::warn!("watch update failed for {}: {e}", path.display())
                            }
                        }
                    }
                }
            }
            DebounceEventResult::Err(errors) => {
                for error in errors {
                    tracing::warn!("watch error: {error}");
                }
            }
        }
    }

    Ok(())
}

fn normalized_paths(root: &Path, paths: Vec<PathBuf>) -> impl Iterator<Item = PathBuf> + '_ {
    paths
        .into_iter()
        .map(move |path| {
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        })
        .filter(move |path| path.starts_with(root))
}
