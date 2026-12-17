//! Incremental plugin directory discovery based on directory and manifest timestamps.
use super::io::Worker;
use eframe::egui;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::{Duration, Instant, SystemTime},
};
use xrtranslate_plugin::directory::{Catalog, discover_packages};

const SCAN_INTERVAL: Duration = Duration::from_secs(5);

type EntryStamp = (OsString, Option<SystemTime>, Option<SystemTime>);
type DirectoryStamp = Vec<(PathBuf, Option<SystemTime>, Vec<EntryStamp>)>;

enum Outcome {
    Unchanged(DirectoryStamp),
    Changed(DirectoryStamp, Result<Catalog, String>),
}

pub(super) struct Scanner {
    next_scan: Instant,
    stamp: Option<DirectoryStamp>,
    pending: Option<Receiver<Outcome>>,
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            next_scan: Instant::now(),
            stamp: None,
            pending: None,
        }
    }

    pub fn next_scan_in(&self, now: Instant) -> Duration {
        self.next_scan.saturating_duration_since(now)
    }

    pub fn cancel_pending(&mut self) {
        self.pending = None;
        self.stamp = None;
    }

    pub fn invalidate(&mut self) {
        self.stamp = None;
        self.next_scan = Instant::now();
    }

    pub fn poll(
        &mut self,
        user: &Path,
        bundled: Option<&Path>,
        executables: Option<&Path>,
        io: &Worker,
        ctx: &egui::Context,
    ) -> Option<Result<Catalog, String>> {
        if self.pending.is_none() && Instant::now() >= self.next_scan {
            let user = user.to_path_buf();
            let bundled = bundled.map(Path::to_path_buf);
            let executables = executables.map(Path::to_path_buf);
            let previous = self.stamp.clone();
            let repaint = ctx.clone();
            self.pending = Some(io.submit(
                move || {
                    let stamp = directory_stamp(&user, bundled.as_deref());
                    if previous.as_ref() == Some(&stamp) {
                        return Outcome::Unchanged(stamp);
                    }
                    let catalog =
                        discover_packages(&user, bundled.as_deref(), executables.as_deref());
                    repaint.request_repaint();
                    Outcome::Changed(stamp, catalog)
                },
                None,
            ));
        }

        let outcome = self.pending.as_ref()?.try_recv().ok()?;
        self.pending = None;
        self.next_scan = Instant::now() + SCAN_INTERVAL;
        match outcome {
            Outcome::Unchanged(stamp) => {
                self.stamp = Some(stamp);
                None
            }
            Outcome::Changed(stamp, catalog) => {
                self.stamp = Some(stamp);
                Some(catalog)
            }
        }
    }
}

fn directory_stamp(user: &Path, bundled: Option<&Path>) -> DirectoryStamp {
    [Some(user), bundled]
        .into_iter()
        .flatten()
        .map(|root| {
            let root_modified = std::fs::metadata(root)
                .ok()
                .and_then(|meta| meta.modified().ok());
            let mut children = Vec::new();
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        continue;
                    }
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    let dir_modified = entry.metadata().ok().and_then(|meta| meta.modified().ok());
                    let manifest_modified = std::fs::metadata(path.join("plugin.json"))
                        .ok()
                        .and_then(|meta| meta.modified().ok());
                    children.push((name, dir_modified, manifest_modified));
                }
            }
            children.sort_by(|left, right| left.0.cmp(&right.0));
            (root.to_path_buf(), root_modified, children)
        })
        .collect()
}
