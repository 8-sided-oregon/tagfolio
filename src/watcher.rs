//! Keep directory watches in place before the initial scan. A tree move or queue
//! overflow installs a fresh watch set before scheduling a reconciliation scan.
#[cfg(target_os = "linux")]
mod platform {
    use crate::config::Config;
    use anyhow::{Context, Result};
    use inotify::{EventMask as E, Inotify, WatchDescriptor, WatchMask as W};
    use std::{
        collections::HashMap,
        fs, io,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };
    use walkdir::WalkDir;

    pub struct Watcher {
        fd: Inotify,
        paths: HashMap<WatchDescriptor, PathBuf>,
        roots: Vec<PathBuf>,
        pub warning: Option<String>,
    }
    impl Watcher {
        pub fn new(cfg: &Config) -> Result<Self> {
            let mut this = Self {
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
        pub fn changed(&mut self, cfg: &Config) -> Result<bool> {
            let mut buffer = [0; 16384];
            let events = match self.fd.read_events(&mut buffer) {
                Ok(events) => events,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(err) => return Err(err.into()),
            };
            let mut rescan = false;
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
                    } else if cfg.accepts_extension(&path) && (cfg.recursive || parent == root) {
                        rescan = true;
                    }
                }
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
        pub fn changed(&mut self, _: &Config) -> Result<bool> {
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
        let mut w = Watcher::new(&cfg)?;
        assert!(!w.changed(&cfg)?);
        fs::create_dir_all(&root)?;
        assert!(w.changed(&cfg)?);
        fs::write(root.join("notes.txt"), "nothing to index")?;
        fs::write(root.join(".hidden.jpg"), "")?;
        assert!(!w.changed(&cfg)?);
        fs::create_dir(root.join("nested"))?;
        assert!(w.changed(&cfg)?);
        fs::write(root.join("nested/a.PNG"), "")?;
        assert!(w.changed(&cfg)?);
        fs::rename(&root, tmp.path().join("gone"))?;
        assert!(w.changed(&cfg)?);
        fs::create_dir(&root)?;
        assert!(w.changed(&cfg)?);
        fs::write(root.join("b.jpg"), "")?;
        assert!(w.changed(&cfg)?);
        assert!(!w.changed(&cfg)?);
        Ok(())
    }
}
