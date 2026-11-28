use crate::config::{Config, Sort};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fmt, fs,
    io::{BufRead, BufReader},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use walkdir::WalkDir;

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let db =
        Connection::open(path).with_context(|| format!("opening database {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS images(id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE);
        CREATE TABLE IF NOT EXISTS videos(image INTEGER PRIMARY KEY REFERENCES images(id));
        CREATE TABLE IF NOT EXISTS files(path BLOB PRIMARY KEY, image INTEGER NOT NULL REFERENCES images(id),
            size INTEGER NOT NULL, modified TEXT NOT NULL, active INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS files_by_image ON files(image,active);
        CREATE TABLE IF NOT EXISTS catalog_revision(id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS tags(name TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS image_tags(image INTEGER NOT NULL REFERENCES images(id),
            tag TEXT NOT NULL REFERENCES tags(name), PRIMARY KEY(image,tag));
        CREATE INDEX IF NOT EXISTS images_by_tag ON image_tags(tag,image);")?;
    Ok(db)
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub warnings: usize,
    pub warning: Option<String>,
}
impl Report {
    fn warn(&mut self, err: impl fmt::Display) {
        self.warnings += 1;
        self.warning.get_or_insert_with(|| err.to_string());
    }
}
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Indexed {} file(s)", self.files)?;
        if self.warnings > 0 {
            write!(f, " · {} scan warning(s)", self.warnings)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    modified: String,
}
fn stamp(meta: &fs::Metadata) -> Stamp {
    Stamp {
        size: meta.len(),
        modified: format!(
            "{}:{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        ),
    }
}

impl Stamp {
    fn mtime(&self) -> Option<(i64, u32)> {
        // The catalog stores dev:ino:mtime_sec:mtime_nsec:ctime_sec:ctime_nsec.
        let mut fields = self.modified.split(':').skip(2);
        Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
    }

    pub fn matches(&self, metadata: std::io::Result<fs::Metadata>) -> bool {
        metadata.is_ok_and(|m| stamp(&m) == *self)
    }
}

enum Identity {
    Known(i64),
    Digest(blake3::Hash, bool),
}

fn fingerprint(path: &Path, before: &Stamp, cfg: &Config) -> Result<Option<Identity>> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let recognized_image = image::guess_format(reader.fill_buf()?).is_ok();
    let video = if recognized_image && cfg.accepts_extension(path) {
        false
    } else if cfg.accepts_video(path) && crate::video::has_video(path)? {
        true
    } else if cfg.accepts_extension(path) && !recognized_image {
        bail!("unrecognized image header");
    } else {
        return Ok(None);
    };
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut reader, &mut hasher)?;
    ensure!(
        &stamp(&fs::metadata(path)?) == before,
        "file changed during scan"
    );
    Ok(Some(Identity::Digest(hasher.finalize(), video)))
}

const UPSERT_FILE: &str = "INSERT INTO files(path,image,size,modified,active) VALUES (?,?,?,?,?)
    ON CONFLICT(path) DO UPDATE SET image=excluded.image,size=excluded.size,modified=excluded.modified,active=excluded.active
    WHERE image!=excluded.image OR size!=excluded.size OR modified!=excluded.modified OR active!=excluded.active";

struct ScannedFile {
    path: Vec<u8>,
    stamp: Stamp,
    identity: Identity,
}

fn inspect_directories(db: &Connection, cfg: &Config) -> Result<(Report, Vec<ScannedFile>)> {
    let known: HashMap<Vec<u8>, (Stamp, i64, bool)> = db
        .prepare("SELECT path,size,modified,image,EXISTS(SELECT 1 FROM videos v WHERE v.image=files.image) FROM files")?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                (
                    Stamp {
                        size: r.get(1)?,
                        modified: r.get(2)?,
                    },
                    r.get(3)?, r.get(4)?,
                ),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut report = Report::default();
    let mut seen = HashSet::new();
    let mut records = Vec::new();
    // Walk and hash outside the write transaction so the UI can tag during a scan.
    for root in &cfg.directories {
        let root = match fs::canonicalize(root) {
            Ok(p) if p.is_dir() => p,
            Ok(_) => {
                report.warn(format!("{} is not a directory", root.display()));
                continue;
            }
            Err(e) => {
                report.warn(format!("{}: {e}", root.display()));
                continue;
            }
        };
        let walk = WalkDir::new(root)
            .max_depth(if cfg.recursive { usize::MAX } else { 1 })
            .into_iter()
            .filter_entry(|e| {
                cfg.include_hidden || e.depth() == 0 || !e.file_name().as_bytes().starts_with(b".")
            });
        for entry in walk {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    report.warn(e);
                    continue;
                }
            };
            let path = entry.path();
            if !entry.file_type().is_file()
                || cfg.is_storage(path)
                || !(cfg.accepts_extension(path) || cfg.accepts_video(path))
            {
                continue;
            }
            let key = path.as_os_str().as_bytes().to_vec();
            if !seen.insert(key.clone()) {
                continue;
            }
            let inspect = || -> Result<_> {
                let info = stamp(&entry.metadata()?);
                let identity = match known.get(&key) {
                    Some((old, id, video)) if *old == info => {
                        let allowed = if *video {
                            cfg.accepts_video(path)
                        } else {
                            cfg.accepts_extension(path)
                        };
                        allowed.then_some(Identity::Known(*id))
                    }
                    _ => fingerprint(path, &info, cfg)?,
                };
                Ok(identity.map(|id| (info, id)))
            };
            match inspect() {
                Ok(None) => {}
                Ok(Some((info, identity))) => records.push(ScannedFile {
                    path: key,
                    stamp: info,
                    identity,
                }),
                Err(e) => report.warn(format!("{}: {e:#}", path.display())),
            }
        }
    }
    Ok((report, records))
}

fn catalog_revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT coalesce(max(revision),0) FROM catalog_revision",
        [],
        |r| r.get(0),
    )
}

pub fn scan(db: &mut Connection, cfg: &Config) -> Result<Report> {
    // A concurrent rename invalidates a directory walk, even in another Tagfolio process.
    let (tx, mut report, records) = loop {
        let before = catalog_revision(db)?;
        let (report, records) = inspect_directories(db, cfg)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if before == catalog_revision(&tx)? {
            break (tx, report, records);
        }
    };
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS scanned_paths(path BLOB PRIMARY KEY) WITHOUT ROWID;
        DELETE FROM scanned_paths;",
    )?;
    for ScannedFile {
        path,
        stamp: info,
        identity,
    } in records
    {
        let id = match identity {
            Identity::Known(id) => id,
            Identity::Digest(hash, video) => {
                let bytes = hash.as_bytes().as_slice();
                tx.prepare_cached("INSERT INTO images(hash) VALUES (?) ON CONFLICT DO NOTHING")?
                    .execute([bytes])?;
                let id = tx
                    .prepare_cached("SELECT id FROM images WHERE hash=?")?
                    .query_row([bytes], |r| r.get(0))?;
                if video {
                    tx.prepare_cached("INSERT OR IGNORE INTO videos(image) VALUES (?)")?
                        .execute([id])?;
                }
                id
            }
        };
        tx.prepare_cached("INSERT INTO scanned_paths VALUES (?)")?
            .execute([&path])?;
        tx.prepare_cached(UPSERT_FILE)?.execute(params![
            path,
            id,
            info.size,
            info.modified,
            true
        ])?;
        report.files += 1;
    }
    tx.execute(
        "UPDATE files SET active=0 WHERE active=1 AND path NOT IN (SELECT path FROM scanned_paths)",
        [],
    )?;
    tx.commit()?;
    Ok(report)
}

const CATEGORIES: &[&str] = &["general", "artist", "character", "copyright", "meta"];

pub fn tag_name(raw: &str) -> Result<String> {
    let raw = raw.to_lowercase();
    let (category, name) = raw.split_once(':').unwrap_or(("general", &raw));
    ensure!(
        CATEGORIES.contains(&category),
        "unknown tag category {category:?}"
    );
    ensure!(
        !name.is_empty()
            && !name.starts_with('-')
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "_-.()".contains(c)),
        "invalid tag {raw:?}. Use underscores for spaces"
    );
    Ok(if category == "general" {
        name.into()
    } else {
        format!("{category}:{name}")
    })
}

pub fn edit_tags(db: &mut Connection, image: i64, input: &str, add: bool) -> Result<()> {
    edit_many(db, &[image], input, add)
}

pub fn edit_many(db: &mut Connection, images: &[i64], input: &str, add: bool) -> Result<()> {
    let tags = input
        .split_whitespace()
        .map(tag_name)
        .collect::<Result<Vec<_>>>()?;
    ensure!(!tags.is_empty(), "enter at least one tag");
    let tx = db.transaction()?;
    for tag in tags {
        if add {
            tx.execute("INSERT OR IGNORE INTO tags(name) VALUES (?)", [&tag])?;
        }
        let sql = if add {
            "INSERT OR IGNORE INTO image_tags(image,tag) VALUES (?,?)"
        } else {
            "DELETE FROM image_tags WHERE image=? AND tag=?"
        };
        let mut stmt = tx.prepare_cached(sql)?;
        for image in images {
            stmt.execute(params![image, tag])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Both expressions must match the same active path. Identical copies share an image ID.
pub fn regex_images(db: &Connection, filename: &str, directory: &str) -> Result<Vec<i64>> {
    ensure!(
        !filename.is_empty() || !directory.is_empty(),
        "enter a filename or directory regex"
    );
    let filename = regex::Regex::new(filename).context("invalid filename regex")?;
    let directory = regex::Regex::new(directory).context("invalid directory regex")?;
    let mut found = HashSet::new();
    let mut statement = db.prepare("SELECT image,path FROM files WHERE active=1")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let path = PathBuf::from(std::ffi::OsString::from_vec(row.get(1)?));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy();
        if filename.is_match(&name) && directory.is_match(&parent) {
            found.insert(row.get(0)?);
        }
    }
    Ok(found.into_iter().collect())
}

pub fn tags(db: &Connection, image: i64) -> Result<Vec<String>> {
    Ok(db
        .prepare("SELECT tag FROM image_tags WHERE image=? ORDER BY tag")?
        .query_map([image], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn completion(db: &Connection, prefix: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT name FROM tags WHERE substr(name,1,length(?1))=?1 ORDER BY name LIMIT 1",
            [prefix.to_lowercase()],
            |r| r.get(0),
        )
        .optional()?)
}

#[derive(Clone)]
pub struct Item {
    pub video: bool,
    pub id: i64,
    pub hash: [u8; 32],
    pub stamp: Stamp,
    pub path: PathBuf,
}
impl Item {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

pub fn rename_file(item: &Item, name: &str) -> Result<PathBuf> {
    ensure!(
        Path::new(name).file_name() == Some(std::ffi::OsStr::new(name)),
        "enter one filename in the current directory"
    );
    let target = item.path.with_file_name(name);
    ensure!(
        item.stamp.matches(fs::symlink_metadata(&item.path)),
        "the selected file changed or moved; rescan with R and select it again"
    );
    if target != item.path {
        rename_exclusive(&item.path, &target).context("Rename failed")?;
    }
    Ok(target)
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "redox"
))]
fn rename_exclusive(old: &Path, new: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, old, CWD, new, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "redox"
)))]
fn rename_exclusive(old: &Path, new: &Path) -> Result<()> {
    fs::hard_link(old, new)?;
    fs::remove_file(old).with_context(|| {
        format!(
            "created {}, but could not remove the original",
            new.display()
        )
    })
}

/// Publish both path changes together; the image ID owns the tag associations.
pub fn record_rename(db: &mut Connection, cfg: &Config, item: &Item, new: &Path) -> Result<()> {
    let info = stamp(&fs::metadata(new)?);
    let allowed = if item.video {
        cfg.accepts_video(new)
    } else {
        cfg.accepts_extension(new)
    };
    let active = allowed
        && (cfg.include_hidden
            || !new
                .file_name()
                .unwrap_or_default()
                .as_bytes()
                .starts_with(b"."));
    let tx = db.transaction()?;
    tx.execute(
        "UPDATE files SET active=0 WHERE path=? AND image=?",
        params![item.path.as_os_str().as_bytes(), item.id],
    )?;
    tx.prepare_cached(UPSERT_FILE)?.execute(params![
        new.as_os_str().as_bytes(),
        item.id,
        info.size,
        info.modified,
        active
    ])?;
    tx.execute("INSERT INTO catalog_revision VALUES(1,1) ON CONFLICT(id) DO UPDATE SET revision=revision+1",[])?;
    tx.commit()?;
    Ok(())
}

pub enum Filter {
    Tags(String),
    Path(regex::bytes::Regex),
}

impl Filter {
    pub fn items(&self, db: &Connection, sort: Sort) -> Result<Vec<Item>> {
        match self {
            Self::Tags(query) => search(db, query, sort),
            Self::Path(pattern) => search_paths(db, pattern, sort),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Tags(tags) if tags.is_empty())
    }
}

fn read_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        video: row.get(5)?,
        id: row.get(0)?,
        path: std::ffi::OsString::from_vec(row.get(1)?).into(),
        hash: row.get(2)?,
        stamp: Stamp {
            size: row.get(3)?,
            modified: row.get(4)?,
        },
    })
}

pub fn sort_items(items: &mut [Item], sort: Sort) {
    match sort {
        Sort::Name => items.sort_by_cached_key(|i| (i.name().to_lowercase(), i.path.clone())),
        Sort::NewestAdded => items.sort_unstable_by_key(|i| Reverse(i.id)),
        Sort::NewestModified => items.sort_by_cached_key(|i| Reverse((i.stamp.mtime(), i.id))),
    }
}

fn search_paths(db: &Connection, pattern: &regex::bytes::Regex, sort: Sort) -> Result<Vec<Item>> {
    let mut stmt = db.prepare(
        "SELECT i.id, f.path, i.hash, f.size, f.modified, EXISTS(SELECT 1 FROM videos v WHERE v.image=i.id) FROM images i JOIN files f ON f.image=i.id
         WHERE f.active=1 ORDER BY i.id DESC, f.path",
    )?;
    let mut rows = stmt.query([])?;
    let mut items = Vec::new();
    let mut last_match = None;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        if last_match == Some(id) {
            continue;
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(row.get_ref(1)?.as_blob()?));
        let matches = pattern.is_match(path.as_os_str().as_bytes())
            || path
                .parent()
                .is_some_and(|dir| pattern.is_match(dir.as_os_str().as_bytes()))
            || path.iter().any(|part| pattern.is_match(part.as_bytes()));
        if matches {
            items.push(read_item(row)?);
            last_match = Some(id);
        }
    }
    sort_items(&mut items, sort);
    Ok(items)
}

pub fn search(db: &Connection, query: &str, sort: Sort) -> Result<Vec<Item>> {
    // SQLite takes the bare file columns from the row providing the unique minimum path.
    let mut sql = String::from(
        "SELECT i.id, min(f.path), i.hash, f.size, f.modified, EXISTS(SELECT 1 FROM videos v WHERE v.image=i.id) FROM images i JOIN files f ON f.image=i.id WHERE f.active=1",
    );
    let mut args = Vec::new();
    for (n, term) in query.split_whitespace().enumerate() {
        if n >= 64 {
            bail!("use at most 64 search terms")
        }
        let neg = term.starts_with('-');
        let term = term.strip_prefix('-').unwrap_or(term);
        let untagged = term == "is:untagged";
        sql.push_str(if neg ^ untagged {
            " AND NOT EXISTS ("
        } else {
            " AND EXISTS ("
        });
        sql.push_str("SELECT 1 FROM image_tags t WHERE t.image=i.id");
        if !untagged {
            args.push(tag_name(term)?);
            sql.push_str(" AND t.tag=?");
        }
        sql.push(')');
    }
    sql.push_str(" GROUP BY i.id");
    let mut items = db
        .prepare(&sql)?
        .query_map(params_from_iter(args), read_item)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    sort_items(&mut items, sort);
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use tempfile::tempdir;

    #[test]
    fn path_search_shows_matching_active_copies_in_configured_order() -> Result<()> {
        let tmp = tempdir()?;
        let db = open(&tmp.path().join("catalog"))?;
        for id in 1..=3 {
            db.execute(
                "INSERT INTO images(id,hash) VALUES (?,?)",
                params![id, [id as u8; 32]],
            )?;
        }
        for (id, path, modified, active) in [
            (1, "/elsewhere/draft.png", "7:1:-1:0:99:0", true),
            (1, "/trips/Tokyo/night/alpha.png", "1:2:4:100:2:0", true),
            (1, "/trips/Tokyo/night/copy.png", "1:3:0:0:3:0", true),
            (2, "/trips/Tokyo/beta.JPG", "9:4:4:9:55:0", true),
            (3, "/trips/Tokyo/gone.png", "9:5:99:0:99:0", false),
        ] {
            db.execute(
                "INSERT INTO files VALUES (?,?,1,?,?)",
                params![path.as_bytes(), id, modified, active],
            )?;
        }
        let names = |pattern: &str, sort| -> Result<Vec<String>> {
            Ok(
                search_paths(&db, &regex::bytes::Regex::new(pattern)?, sort)?
                    .into_iter()
                    .map(|item| item.name())
                    .collect(),
            )
        };
        assert_eq!(names("^Tokyo$", Sort::Name)?, ["alpha.png", "beta.JPG"]);
        assert_eq!(
            names("^Tokyo$", Sort::NewestModified)?,
            ["alpha.png", "beta.JPG"]
        );
        let catalog = search(&db, "is:untagged", Sort::NewestModified)?;
        assert_eq!(
            catalog.iter().map(Item::name).collect::<Vec<_>>(),
            ["beta.JPG", "draft.png"]
        );
        assert_eq!(
            names("^Tokyo$", Sort::NewestAdded)?,
            ["beta.JPG", "alpha.png"]
        );
        assert_eq!(names(r"(?i)^beta\.jpg$", Sort::Name)?, ["beta.JPG"]);
        assert_eq!(names(r"Tokyo/night/copy\.png$", Sort::Name)?, ["copy.png"]);
        assert_eq!(names("^/trips/Tokyo/night$", Sort::Name)?, ["alpha.png"]);
        assert!(names("gone", Sort::Name)?.is_empty());
        Ok(())
    }

    #[test]
    fn rename_preserves_identity_and_refuses_conflicts_and_stale_sources() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("images");
        fs::create_dir(&root)?;
        let old = root.join("old.png");
        RgbImage::from_pixel(3, 2, Rgb([10, 20, 30])).save(&old)?;
        let bytes = fs::read(&old)?;
        let cfg = Config {
            directories: vec![root.clone()],
            ..Config::default()
        };
        let mut db = open(&dir.path().join("catalog"))?;
        scan(&mut db, &cfg)?;
        let item = search(&db, "", Sort::Name)?.pop().unwrap();
        edit_tags(&mut db, item.id, "night", true)?;
        let taken = root.join("taken.png");
        fs::write(&taken, b"occupied")?;
        std::os::unix::fs::symlink(root.join("absent"), root.join("link.png"))?;
        for name in [
            "",
            "..",
            ".",
            "../escape.png",
            "a/b",
            "nested/",
            "taken.png",
            "link.png",
        ] {
            assert!(rename_file(&item, name).is_err(), "accepted {name:?}");
        }
        assert_eq!(fs::read(&taken)?, b"occupied");
        assert_eq!(rename_file(&item, "old.png")?, old);
        let new = rename_file(&item, "été's new.png")?;
        record_rename(&mut db, &cfg, &item, &new)?;
        assert_eq!(fs::read(&new)?, bytes);
        assert!(!old.exists());
        let updated = search(&db, "night", Sort::Name)?.pop().unwrap();
        assert_eq!((updated.id, &updated.path), (item.id, &new));
        assert!(updated.stamp.matches(fs::metadata(&new)));
        assert_eq!(catalog_revision(&db)?, 1);
        fs::write(&new, b"replacement")?;
        assert!(rename_file(&updated, "stale.png").is_err());
        Ok(())
    }

    #[test]
    fn tags_follow_content_across_scans_and_restarts() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path().join("images");
        fs::create_dir(&root)?;
        let cfg = Config {
            directories: vec![root.clone()],
            database: tmp.path().join("db"),
            ..Config::default()
        };
        let path = root.join("first.png");
        RgbImage::from_pixel(4, 3, Rgb([90, 40, 20])).save(&path)?;
        let bytes = fs::read(&path)?;
        let original_modified = fs::metadata(&path)?.modified()?;
        let mut db = open(&cfg.database)?;
        scan(&mut db, &cfg)?;
        let id = search(&db, "is:untagged", Sort::Name)?[0].id;
        edit_tags(&mut db, id, "ARTIST:Aya sky general:sky night", true)?;
        edit_tags(&mut db, id, "night", false)?;
        assert!(edit_tags(&mut db, id, "rain invalid:tag", true).is_err());
        assert_eq!(tags(&db, id)?, ["artist:aya", "sky"]);
        assert_eq!(fs::read(&path)?, bytes);
        assert_eq!(fs::metadata(&path)?.modified()?, original_modified);
        drop(db);

        let mut db = open(&cfg.database)?;
        let moved = root.join("renamed.png");
        fs::rename(&path, &moved)?;
        fs::copy(&moved, &path)?;
        assert_eq!(scan(&mut db, &cfg)?.files, 2);
        assert_eq!(search(&db, "sky artist:aya -night", Sort::Name)?.len(), 1);
        assert!(search(&db, "-sky", Sort::Name)?.is_empty());
        fs::remove_file(&moved)?;
        RgbImage::from_pixel(4, 3, Rgb([90, 40, 21])).save(&path)?;
        scan(&mut db, &cfg)?;
        assert_eq!(search(&db, "is:untagged", Sort::Name)?.len(), 1);
        assert!(search(&db, "sky", Sort::Name)?.is_empty());
        fs::write(&moved, bytes)?;
        scan(&mut db, &cfg)?;
        assert_eq!(search(&db, "-is:untagged", Sort::Name)?[0].id, id);
        assert_eq!(completion(&db, "ARTIST:")?.as_deref(), Some("artist:aya"));
        Ok(())
    }

    #[test]
    fn regex_bulk_tagging_matches_aliases_and_deduplicates_content() -> Result<()> {
        let tmp = tempdir()?;
        let db = &mut open(&tmp.path().join("catalog"))?;
        for (id, path, active) in [
            (1, "/one/draft.png", 1),
            (1, "/prints/sky-1.PNG", 1),
            (1, "/prints/sky-1b.PNG", 1),
            (2, "/prints/sky-2.png", 1),
            (3, "/other/sky-3.png", 1),
            (4, "/prints/gone.png", 0),
        ] {
            db.execute("INSERT OR IGNORE INTO images(id,hash) VALUES (?1,?1)", [id])?;
            db.execute(
                "INSERT INTO files VALUES (?,?,1,'',?)",
                params![path.as_bytes(), id, active],
            )?;
        }
        let mut ids = regex_images(db, r"(?i)^sky-.*\.png$", "^prints$")?;
        ids.sort();
        assert_eq!(ids, [1, 2]);
        assert_eq!(regex_images(db, "", "^prints$")?.len(), 2);
        assert_eq!(regex_images(db, "^sky", "")?.len(), 3);
        assert!(regex_images(db, "draft", "prints")?.is_empty());
        assert!(regex_images(db, "", "").is_err());
        assert!(regex_images(db, "[", "").is_err());
        assert!(edit_many(db, &ids, "sky invalid:tag", true).is_err());
        assert!(tags(db, 1)?.is_empty());
        for _ in 0..2 {
            edit_many(db, &ids, "sky artist:aya", true)?;
        }
        assert_eq!(tags(db, 1)?, ["artist:aya", "sky"]);
        assert_eq!(tags(db, 2)?, ["artist:aya", "sky"]);
        assert!(tags(db, 3)?.is_empty());
        Ok(())
    }
    #[test]
    fn configured_roots_extensions_and_visibility_control_membership() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path().join("photos");
        fs::create_dir_all(root.join("sub"))?;
        fs::create_dir(root.join(".hidden"))?;
        for (i, name) in [
            "main.PNG",
            "sub/inner.png",
            ".hidden/hidden.png",
            ".private.png",
        ]
        .iter()
        .enumerate()
        {
            RgbImage::from_pixel(2, 2, Rgb([i as u8, 0, 0]))
                .save_with_format(root.join(name), image::ImageFormat::Png)?;
        }
        fs::write(root.join("broken.png"), "broken")?;
        fs::write(root.join("skip.txt"), "text")?;
        std::os::unix::fs::symlink(&root, root.join("sub/loop"))?;
        let mut cfg = Config {
            directories: vec![root.clone(), root.clone()],
            ..Config::default()
        };
        let mut db = open(&tmp.path().join("db"))?;
        let report = scan(&mut db, &cfg)?;
        assert_eq!((report.files, report.warnings), (2, 1));
        cfg.recursive = false;
        assert_eq!(scan(&mut db, &cfg)?.files, 1);
        cfg.include_hidden = true;
        cfg.recursive = true;
        assert_eq!(scan(&mut db, &cfg)?.files, 4);
        cfg.directories = vec![root.join("sub")];
        assert_eq!(scan(&mut db, &cfg)?.files, 1);
        assert_eq!(search(&db, "", Sort::Name)?[0].name(), "inner.png");
        cfg.extensions = vec!["jpg".into()];
        scan(&mut db, &cfg)?;
        assert!(search(&db, "", Sort::Name)?.is_empty());
        Ok(())
    }
}
