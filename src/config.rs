use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

const EXAMPLE: &str = include_str!("../config.example.toml");
pub const FORMATS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is unset")
}

fn xdg(key: &str, fallback: &str) -> Result<PathBuf> {
    match env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(dir) => Ok(dir),
        None => Ok(home()?.join(fallback)),
    }
}

pub fn default_path() -> Result<PathBuf> {
    Ok(xdg("XDG_CONFIG_HOME", ".config")?.join("tagfolio/config.toml"))
}

pub fn write_example(path: &Path) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?
        .write_all(EXAMPLE.as_bytes())?;
    Ok(())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    Name,
    NewestAdded,
    NewestModified,
}

impl Sort {
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::NewestAdded,
            Self::NewestAdded => Self::NewestModified,
            Self::NewestModified => Self::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Filename A–Z",
            Self::NewestAdded => "Added · newest first",
            Self::NewestModified => "Modified · newest first",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum View {
    Gallery,
    List,
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub directories: Vec<PathBuf>,
    pub database: PathBuf,
    pub thumbnail_cache_dir: Option<PathBuf>,
    pub recursive: bool,
    pub include_hidden: bool,
    pub extensions: Vec<String>,
    pub video_extensions: Option<Vec<String>>,
    pub watch: Option<bool>,
    pub(crate) scan_interval_seconds: Option<u64>,
    pub view: View,
    pub preview_panel: bool,
    pub sort: Sort,
    pub preview_max_pixels: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            directories: vec!["~/Pictures".into()],
            database: PathBuf::new(),
            thumbnail_cache_dir: None,
            recursive: true,
            include_hidden: false,
            extensions: FORMATS.iter().map(|s| s.to_string()).collect(),
            video_extensions: None,
            watch: None,
            scan_interval_seconds: None,
            view: View::Gallery,
            preview_panel: true,
            sort: Sort::Name,
            preview_max_pixels: 1400,
        }
    }
}

fn resolve(base: &Path, path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        bail!("empty directory path")
    }
    if let Ok(rest) = path.strip_prefix("~") {
        return Ok(home()?.join(rest));
    }
    Ok(base.join(path))
}

impl Config {
    pub fn watching(&self) -> bool {
        self.watch.unwrap_or(self.scan_interval_seconds != Some(0))
    }

    pub fn accepts_extension(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| self.extensions.iter().any(|x| x.eq_ignore_ascii_case(ext)))
    }

    pub fn accepts_video(&self, path: &Path) -> bool {
        self.video_extensions.as_ref().is_none_or(|extensions| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| extensions.iter().any(|s| s.eq_ignore_ascii_case(ext)))
        })
    }

    pub fn is_storage(&self, path: &Path) -> bool {
        let sqlite_file = |db: &Path| {
            path == db
                || (path.parent() == db.parent()
                    && path
                        .file_name()
                        .zip(db.file_name())
                        .is_some_and(|(name, base)| {
                            matches!(
                                name.as_encoded_bytes()
                                    .strip_prefix(base.as_encoded_bytes()),
                                Some(b"-wal" | b"-shm" | b"-journal")
                            )
                        }))
        };
        sqlite_file(&self.database)
            || self
                .thumbnail_cache_dir
                .as_ref()
                .is_some_and(|dir| sqlite_file(&dir.join(crate::thumbnail_cache::DATABASE)))
    }

    pub fn load(path: &Path, explicit: bool) -> Result<Self> {
        let mut cfg: Self = match fs::read_to_string(path) {
            Ok(src) => {
                toml::from_str(&src).with_context(|| format!("parsing {}", path.display()))?
            }
            Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let base = env::current_dir()?
            .join(path)
            .parent()
            .context("invalid config path")?
            .to_owned();
        for p in &mut cfg.directories {
            *p = resolve(&base, p)?;
        }
        cfg.database = if cfg.database.as_os_str().is_empty() {
            xdg("XDG_DATA_HOME", ".local/share")?.join("tagfolio/library.sqlite3")
        } else {
            resolve(&base, &cfg.database)?
        };
        cfg.thumbnail_cache_dir = match cfg.thumbnail_cache_dir {
            Some(path) => Some(resolve(&base, &path)?),
            None => xdg("XDG_CACHE_HOME", ".cache")
                .ok()
                .map(|base| base.join("tagfolio")),
        };
        for ext in &mut cfg.extensions {
            *ext = ext.trim_start_matches('.').to_ascii_lowercase();
            if !FORMATS.contains(&ext.as_str()) {
                bail!("unsupported image extension {ext:?}")
            }
        }
        for ext in cfg.video_extensions.iter_mut().flatten() {
            *ext = ext.trim_start_matches('.').to_ascii_lowercase();
        }
        if !(64..=4096).contains(&cfg.preview_max_pixels) {
            bail!("preview_max_pixels must be between 64 and 4096")
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_config_is_checked_and_paths_are_relative_to_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("example.toml");
        assert!(Config::load(&path, true).is_err());
        write_example(&path)?;
        assert!(write_example(&path).is_err());
        assert!(Config::load(&path, true)?.watching());
        fs::write(&path, "scan_interval_seconds = 0")?;
        assert!(!Config::load(&path, true)?.watching());
        fs::write(
            &path,
            "directories=['my photos']\ndatabase='index.sqlite'\nthumbnail_cache_dir='thumbs'\nextensions=['.PNG']\n",
        )?;
        let cfg = Config::load(&path, true)?;
        assert_eq!(cfg.directories, [dir.path().join("my photos")]);
        assert_eq!(cfg.database, dir.path().join("index.sqlite"));
        assert_eq!(cfg.extensions, ["png"]);
        assert_eq!(cfg.thumbnail_cache_dir, Some(dir.path().join("thumbs")));
        fs::write(&path, "recursiv=true")?;
        assert!(Config::load(&path, true).is_err());
        Ok(())
    }
}
