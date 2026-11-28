//! Keep directory watches in place before the initial scan. A tree move or queue
//! overflow installs a fresh watch set before scheduling a reconciliation scan.
#[cfg(target_os = "linux")]
mod platform {
    use crate::config::Config;
    use anyhow::{Context, Result};
    use inotify::{EventMask as E, Inotify, WatchDescriptor, WatchMask as W};
    use std::{
        collections::{HashMap, HashSet},
        fs, io,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
        sync::mpsc::{self, Receiver, Sender},
    };
    use walkdir::WalkDir;

    pub struct Watcher {
        fd: Inotify,
        probe: Sender<HashSet<PathBuf>>,
        probed: Receiver<Result<bool>>,
        paths: HashMap<WatchDescriptor, PathBuf>,
        roots: Vec<PathBuf>,
        pub warning: Option<String>,
    }
    impl Watcher {
        pub fn new(cfg: &Config) -> Result<Self> {
            let (probe, batches) = mpsc::channel::<HashSet<PathBuf>>();
            let (results, probed) = mpsc::channel();
            std::thread::spawn(move || {
                while let Ok(mut paths) = batches.recv() {
                    for batch in batches.try_iter() {
                        paths.extend(batch);
                    }
                    // One confirmed video schedules a scan that covers the whole batch.
                    let found = paths
                        .into_iter()
                        .filter(|path| fs::symlink_metadata(path).is_ok_and(|m| m.is_file()))
                        .map(|path| crate::video::has_video(&path))
                        .find(|result| !matches!(result, Ok(false)))
                        .unwrap_or(Ok(false));
                    if results.send(found).is_err() {
                        break;
                    }
                }
            });
            let mut this = Self {
                probe,
                probed,
                fd: Inotify::init().context("opening inotify")?,
                paths: HashMap::new(),
                roots: vec![],
                warning: None,
            };
            for root in &cfg.directories {
                // Follow the nearest existing ancestor even if the configured root is created later.
                let Some(base) = root.ancestors().find(|p| p.is_dir()) else {
                    continue;
                };
                let absolute = fs::canonicalize(base)?;
                let resolved = absolute.join(root.strip_prefix(base)?);
                if let Some(parent) = resolved.parent().filter(|p| p.is_dir()) {
                    this.add(parent);
                }
                this.add(&absolute);
                this.roots.push(resolved.clone());
                if !resolved.is_dir() || !cfg.recursive {
                    continue;
                }
                let walk = WalkDir::new(&resolved).into_iter().filter_entry(|e| {
                    e.file_type().is_dir()
                        && (cfg.include_hidden
                            || e.depth() == 0
                            || !e.file_name().as_bytes().starts_with(b"."))
                });
                for entry in walk {
                    match entry {
                        Ok(entry) => this.add(entry.path()),
                        Err(err) => {
                            this.warning.get_or_insert_with(|| err.to_string());
                        }
                    }
                }
            }
            Ok(this)
        }
        fn add(&mut self, path: &Path) {
            let mask = W::CREATE
                | W::ATTRIB
                | W::CLOSE_WRITE
                | W::MOVED_TO
                | W::MOVED_FROM
                | W::DELETE
                | W::DELETE_SELF
                | W::MOVE_SELF
                | W::ONLYDIR;
            match self.fd.watches().add(path, mask) {
                Ok(wd) => {
                    self.paths.insert(wd, path.to_owned());
                }
                Err(err) => {
                    self.warning
                        .get_or_insert_with(|| format!("watching {}: {err}", path.display()));
                }
            }
        }
        pub fn changed(&mut self, cfg: &Config, db: &rusqlite::Connection) -> Result<bool> {
            let mut rescan = false;
            for result in self.probed.try_iter() {
                match result {
                    Ok(video) => rescan |= video,
                    Err(err) => {
                        self.warning.get_or_insert_with(|| format!("{err:#}"));
                    }
                }
            }
            let mut candidates = HashSet::new();
            let mut buffer = [0; 16384];
            let events = match self.fd.read_events(&mut buffer) {
                Ok(events) => events,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(rescan),
                Err(err) => return Err(err.into()),
            };
            let mut rebuild = false;
            for event in events {
                if event.mask.intersects(
                    E::Q_OVERFLOW | E::DELETE_SELF | E::MOVE_SELF | E::UNMOUNT | E::IGNORED,
                ) {
                    rebuild = true;
                    continue;
                }
                let (Some(parent), Some(name)) = (self.paths.get(&event.wd), event.name) else {
                    continue;
                };
                let path = parent.join(name);
                let is_dir = event.mask.contains(E::ISDIR);
                for root in &self.roots {
                    if root.starts_with(&path) {
                        rebuild = true;
                        break;
                    }
                    let Ok(rel) = path.strip_prefix(root) else {
                        continue;
                    };
                    if !cfg.include_hidden
                        && rel.iter().any(|part| part.as_bytes().starts_with(b"."))
                    {
                        continue;
                    }
                    if is_dir {
                        rebuild |= cfg.recursive;
                    } else if (cfg.recursive || parent == root) && !cfg.is_storage(&path) {
                        if cfg.accepts_extension(&path) {
                            rescan = true;
                        } else if cfg.accepts_video(&path) {
                            let active: bool = db
                                .prepare_cached(
                                    "SELECT EXISTS(SELECT 1 FROM files WHERE path=? AND active=1)",
                                )?
                                .query_row([path.as_os_str().as_bytes()], |r| r.get(0))?;
                            if active {
                                rescan = true;
                            } else if event
                                .mask
                                .intersects(E::CREATE | E::CLOSE_WRITE | E::MOVED_TO)
                            {
                                candidates.insert(path.clone());
                            }
                        }
                    }
                }
            }
            if !rescan && !rebuild && !candidates.is_empty() {
                self.probe.send(candidates)?;
            }
            if rebuild {
                *self = Self::new(cfg)?;
            }
            Ok(rescan || rebuild)
        }
    }
}
#[cfg(not(target_os = "linux"))]
mod platform {
    use crate::config::Config;
    use anyhow::Result;
    pub struct Watcher {
        pub warning: Option<String>,
    }
    impl Watcher {
        pub fn new(_: &Config) -> Result<Self> {
            Ok(Self {
                warning: Some("inotify requires Linux; use R to rescan".into()),
            })
        }
        pub fn changed(&mut self, _: &Config, _: &rusqlite::Connection) -> Result<bool> {
            Ok(false)
        }
    }
}
pub use platform::Watcher;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::config::Config;
    use anyhow::Result;
    use std::fs;
    #[test]
    fn watches_new_trees_and_recreated_roots_without_idle_refresh() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("later/images");
        let cfg = Config {
            directories: vec![root.clone()],
            ..Config::default()
        };
        let db = crate::library::open(&tmp.path().join("catalog"))?;
        let mut w = Watcher::new(&cfg)?;
        assert!(!w.changed(&cfg, &db)?);
        fs::create_dir_all(&root)?;
        assert!(w.changed(&cfg, &db)?);
        fs::write(root.join("notes.txt"), "nothing to index")?;
        fs::write(root.join(".hidden.jpg"), "")?;
        assert!(!w.changed(&cfg, &db)?);
        fs::create_dir(root.join("nested"))?;
        assert!(w.changed(&cfg, &db)?);
        fs::write(root.join("nested/a.PNG"), "")?;
        assert!(w.changed(&cfg, &db)?);
        fs::rename(&root, tmp.path().join("gone"))?;
        assert!(w.changed(&cfg, &db)?);
        fs::create_dir(&root)?;
        assert!(w.changed(&cfg, &db)?);
        fs::write(root.join("b.jpg"), "")?;
        assert!(w.changed(&cfg, &db)?);
        assert!(!w.changed(&cfg, &db)?);
        Ok(())
    }
}
