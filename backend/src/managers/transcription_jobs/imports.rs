use super::{HistoryManager, TranscriptionJobManager};
use anyhow::{anyhow, Result};
use log::warn;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const WATCH_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Default, Serialize)]
pub(crate) struct BatchImport {
    queued: usize,
    failures: Vec<ImportFailure>,
}

#[derive(Serialize)]
struct ImportFailure {
    path: PathBuf,
    error: String,
}

impl BatchImport {
    fn failed(&mut self, path: PathBuf, error: impl std::fmt::Display) {
        self.failures.push(ImportFailure {
            path,
            error: error.to_string(),
        });
    }
}

impl TranscriptionJobManager {
    pub(crate) fn import_paths(&self, paths: Vec<PathBuf>) -> Result<BatchImport> {
        self.app
            .state::<Arc<HistoryManager>>()
            .ensure_disk_jobs_allowed()?;
        let mut batch = BatchImport::default();
        let mut seen = HashSet::new();
        for path in paths {
            match absolute_path(&path) {
                Ok(path) if path.is_dir() => {
                    for (path, result) in folder_files(&path) {
                        match result {
                            Ok(_) => self.queue_batch_file(path, &mut seen, &mut batch),
                            Err(error) => batch.failed(path, error),
                        }
                    }
                }
                Ok(path) if path.is_file() => self.queue_batch_file(path, &mut seen, &mut batch),
                Ok(path) => batch.failed(path, "Expected a regular file or folder"),
                Err(error) => batch.failed(path, error),
            }
        }
        if batch.queued > 0 {
            crate::events::publish_history_changed(&self.app);
        }
        Ok(batch)
    }

    fn queue_batch_file(
        &self,
        path: PathBuf,
        seen: &mut HashSet<PathBuf>,
        batch: &mut BatchImport,
    ) {
        if seen.insert(path.clone()) {
            match self.import_entry(&path, None) {
                Ok(true) => batch.queued += 1,
                Ok(false) => {}
                Err(error) => batch.failed(path, error),
            }
        }
    }

    pub(crate) fn watched_folders(&self) -> Result<Vec<PathBuf>> {
        self.app.state::<Arc<HistoryManager>>().watched_folders()
    }

    pub(crate) fn set_watched_folder(&self, path: PathBuf, watching: bool) -> Result<Vec<PathBuf>> {
        if !path.is_absolute() {
            return Err(anyhow!("path must be absolute"));
        }
        let folder = if watching {
            let folder = absolute_path(&path)?;
            if !folder.is_dir() {
                return Err(anyhow!("Expected a folder"));
            }
            let history = self.app.state::<Arc<HistoryManager>>();
            // Handy's copied recordings are WAVs too. Keep them out of incoming scans.
            if history.recordings_dir().starts_with(&folder)
                || folder.starts_with(history.recordings_dir())
            {
                return Err(anyhow!(
                    "A watched folder cannot contain Handy's recordings"
                ));
            }
            fs::read_dir(&folder)?;
            folder
        } else {
            // A removed or unmounted directory still needs to be removable.
            path
        };
        let history = self.app.state::<Arc<HistoryManager>>();
        history.set_watched_folder(&folder, watching)?;
        history.watched_folders()
    }

    pub(super) fn start_folder_watcher(self: &Arc<Self>) {
        let manager = Arc::downgrade(self);
        if let Err(error) = thread::Builder::new()
            .name("transcription-folder-watch".into())
            .spawn(move || {
                let mut scans = HashMap::<PathBuf, StableFiles>::new();
                while let Some(manager) = {
                    thread::sleep(WATCH_INTERVAL);
                    manager.upgrade()
                } {
                    if crate::settings::get_settings(&manager.app).privacy_mode_ram_only {
                        scans.clear();
                        continue;
                    }
                    match manager.watched_folders() {
                        Ok(folders) => {
                            scans.retain(|folder, _| folders.contains(folder));
                            for folder in folders {
                                scans
                                    .entry(folder.clone())
                                    .or_default()
                                    .scan(&manager, &folder);
                            }
                        }
                        Err(error) => warn!("Could not read transcription watch folders: {error}"),
                    }
                }
            })
        {
            warn!("Could not start transcription folder watcher: {error}");
        }
    }
}

#[derive(Default)]
struct StableFiles {
    previous: HashSet<String>,
    handled: HashSet<String>,
}

impl StableFiles {
    fn scan(&mut self, manager: &TranscriptionJobManager, folder: &Path) {
        let mut current = HashSet::new();
        let mut queued = false;
        for (path, result) in folder_files(folder) {
            let Ok(metadata) = result else { continue };
            let revision = fingerprint(&metadata);
            if !current.insert(revision.clone()) {
                continue;
            }
            // A file must have the same identity and size/mtime on consecutive scans.
            if self.previous.contains(&revision) && !self.handled.contains(&revision) {
                match manager.import_entry(&path, Some((folder, &revision))) {
                    Ok(imported) => {
                        self.handled.insert(revision);
                        queued |= imported;
                    }
                    Err(error) => warn!("Could not queue {}: {error}", path.display()),
                }
            }
        }
        self.handled.retain(|revision| current.contains(revision));
        self.previous = current;
        if queued {
            crate::events::publish_history_changed(&manager.app);
        }
    }
}

fn fingerprint(metadata: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    )
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(anyhow!("path must be absolute"));
    }
    Ok(path.canonicalize()?)
}

fn folder_files(root: &Path) -> Vec<(PathBuf, std::io::Result<Metadata>)> {
    let mut directories = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        // A watched root may be replaced after registration.
        if !fs::symlink_metadata(&directory).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                files.push((directory, Err(error)));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    files.push((directory.clone(), Err(error)));
                    continue;
                }
            };
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => directories.push(path),
                Ok(meta) if meta.is_file() && is_media(&path) => files.push((path, Ok(meta))),
                Ok(_) => {}
                Err(error) => files.push((path, Err(error))),
            }
        }
    }
    files.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    files
}

fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "aac"
                    | "aif"
                    | "aifc"
                    | "aiff"
                    | "alac"
                    | "caf"
                    | "flac"
                    | "m4a"
                    | "m4b"
                    | "m4v"
                    | "mkv"
                    | "mov"
                    | "mp3"
                    | "mp4"
                    | "oga"
                    | "ogg"
                    | "opus"
                    | "wav"
                    | "wave"
                    | "webm"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn folder_import_visits_nested_media_and_skips_hidden_files_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("nested")).unwrap();
        for path in [
            "mixed.MP4",
            ".hidden.wav",
            "nested/audio.WAV",
            "nested/notes.txt",
        ] {
            fs::write(root.join(path), []).unwrap();
        }
        symlink(root, root.join("nested/loop")).unwrap();
        symlink(root.join("mixed.MP4"), root.join("alias.mp4")).unwrap();
        let files = folder_files(root);
        let paths: Vec<_> = files
            .iter()
            .map(|(path, _)| path.strip_prefix(root).unwrap())
            .collect();
        assert_eq!(
            paths,
            [Path::new("mixed.MP4"), Path::new("nested/audio.WAV")]
        );
        let original = fingerprint(files[0].1.as_ref().unwrap());
        fs::write(root.join("mixed.MP4"), [1]).unwrap();
        assert_ne!(
            original,
            fingerprint(&fs::metadata(root.join("mixed.MP4")).unwrap())
        );
    }
}
