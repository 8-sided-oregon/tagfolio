use crate::preview::Preview;
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

pub const EDGE: u32 = 256;
const DATABASE: &str = "thumbnails-v1.sqlite3";

/// Shared by catalogs. The filename versions the rendering recipe, and the edge
/// length is part of each key so a size change cannot serve a smaller image.
pub struct ThumbnailCache(Connection);
impl ThumbnailCache {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let path = dir.join(DATABASE);
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(50))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS thumbnails(
            source BLOB NOT NULL, edge INTEGER NOT NULL, checksum BLOB NOT NULL, png BLOB NOT NULL,
            PRIMARY KEY(source,edge)) WITHOUT ROWID;",
        )?;
        Ok(Self(db))
    }

    pub fn load(&self, hash: &[u8; 32]) -> Option<Preview> {
        // Even an uncompressed 16-bit RGBA tile is well below this limit.
        let (checksum, png): ([u8; 32], Vec<u8>) = self
            .0
            .prepare_cached(
                "SELECT checksum,png FROM thumbnails WHERE source=? AND edge=? AND length(png)<=?",
            )
            .ok()?
            .query_row(params![hash, EDGE, EDGE * EDGE * 9 + 65536], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok()?;
        if blake3::hash(&png).as_bytes() != &checksum {
            return None;
        }
        Preview::from_cached_png(png, EDGE)
    }

    pub fn store(&self, hash: &[u8; 32], img: &Preview) -> Result<()> {
        let png = img.png();
        self.0
            .prepare_cached(
                "INSERT OR REPLACE INTO thumbnails(source,edge,checksum,png) VALUES (?,?,?,?)",
            )?
            .execute(params![hash, EDGE, blake3::hash(png).as_bytes(), png])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use tempfile::tempdir;

    #[test]
    fn warm_cache_reuses_kitty_payload_and_recovers_from_bad_rows() -> Result<()> {
        let tmp = tempdir()?;
        let source = tmp.path().join("source.png");
        RgbImage::from_pixel(600, 200, Rgb([70, 100, 250])).save(&source)?;
        let key = *blake3::hash(&fs::read(&source)?).as_bytes();
        let img = Preview::decode(&fs::File::open(&source)?, EDGE)?;
        let cache = ThumbnailCache::open(tmp.path())?;
        assert!(cache.load(&key).is_none());
        cache.store(&key, &img)?;
        drop(cache);
        let cache = ThumbnailCache::open(tmp.path())?;
        assert_eq!(cache.load(&key).unwrap().png(), img.png());
        assert!(cache.load(&[0; 32]).is_none());
        cache
            .0
            .execute("UPDATE thumbnails SET png=zeroblob(length(png))", [])?;
        assert!(cache.load(&key).is_none());
        cache.store(&key, &img)?;
        assert_eq!(cache.load(&key).unwrap().png(), img.png());
        Ok(())
    }
}
