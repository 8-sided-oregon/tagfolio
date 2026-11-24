use crate::{
    library::Stamp,
    preview::{self, Preview},
    thumbnail_cache::{EDGE, ThumbnailCache},
};
use anyhow::Result;
use ratatui::layout::Rect;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Asset {
    pub hash: [u8; 32],
    pub stamp: Stamp,
    pub path: PathBuf,
    pub thumbnail: bool,
}
impl Asset {
    fn decode(&self, full_cap: u32, cache: Option<&ThumbnailCache>) -> Result<Preview> {
        let source = fs::File::open(&self.path)?;
        let img = Preview::decode(&source, if self.thumbnail { EDGE } else { full_cap })?;
        // Compare the file we actually read with the scan. A path can be replaced mid-decode.
        if self.thumbnail
            && let Some(cache) = cache
            && self.stamp.matches(source.metadata())
        {
            let _ = cache.store(&self.hash, &img);
        }
        Ok(img)
    }
}
#[derive(Clone, PartialEq)]
pub struct Placement {
    pub asset: Asset,
    pub rect: Rect,
}
type Decoded = Result<Preview, String>;

pub struct Pictures {
    send: Sender<Vec<Asset>>,
    replies: Receiver<(Asset, Decoded)>,
    wanted: Vec<Asset>,
    cache: HashMap<Asset, Decoded>,
    drawn: HashMap<u32, Placement>,
}

impl Pictures {
    pub fn new(full_cap: u32, cache_dir: Option<PathBuf>) -> Self {
        let (send, jobs) = mpsc::channel::<Vec<Asset>>();
        let (done, replies) = mpsc::channel();
        thread::spawn(move || {
            let cache = cache_dir.and_then(|dir| ThumbnailCache::open(&dir).ok());
            let mut pending = VecDeque::new();
            loop {
                let update = if pending.is_empty() {
                    let Ok(batch) = jobs.recv() else { break };
                    Some(batch)
                } else {
                    jobs.try_recv().ok()
                };
                if let Some(batch) = update {
                    pending.clear();
                    // Send warm tiles before a large full-image decode or a cold thumbnail.
                    for asset in jobs.try_iter().last().unwrap_or(batch) {
                        let hit = cache
                            .as_ref()
                            .filter(|_| asset.thumbnail)
                            .and_then(|c| c.load(&asset.hash))
                            .filter(|_| asset.stamp.matches(fs::metadata(&asset.path)));
                        if let Some(img) = hit {
                            if done.send((asset, Ok(img))).is_err() {
                                return;
                            }
                        } else {
                            pending.push_back(asset);
                        }
                    }
                }
                let Some(asset) = pending.pop_front() else {
                    continue;
                };
                let decoded = asset
                    .decode(full_cap, cache.as_ref())
                    .map_err(|e| format!("{e:#}"));
                if done.send((asset, decoded)).is_err() {
                    break;
                }
            }
        });
        Self {
            send,
            replies,
            wanted: vec![],
            cache: HashMap::new(),
            drawn: HashMap::new(),
        }
    }
    pub fn collect(&mut self) -> bool {
        let mut changed = false;
        for (asset, result) in self.replies.try_iter() {
            if self.wanted.contains(&asset) {
                self.cache.insert(asset, result);
                changed = true;
            }
        }
        changed
    }
    pub fn message(&self, asset: &Asset) -> &str {
        match self.cache.get(asset) {
            Some(Ok(_)) => "",
            Some(Err(e)) => e,
            None => "Loading…",
        }
    }
    pub fn prepare(&mut self, placements: &[Placement], out: &mut impl Write) -> Result<()> {
        let requested: Vec<_> = placements.iter().map(|p| p.asset.clone()).collect();
        if requested != self.wanted {
            let visible: HashSet<_> = requested.iter().collect();
            self.cache.retain(|a, _| visible.contains(a));
            self.send.send(
                requested
                    .iter()
                    .filter(|a| !self.cache.contains_key(a))
                    .cloned()
                    .collect(),
            )?;
            self.wanted = requested;
        }
        // Slot IDs belong to this process and are stable while the viewport is unchanged.
        for (slot, old) in &self.drawn {
            if placements.get(*slot as usize) != Some(old) {
                preview::clear(out, kitty_id(*slot))?;
            }
        }
        self.drawn
            .retain(|slot, old| placements.get(*slot as usize) == Some(old));
        Ok(())
    }
    pub fn paint(&mut self, placements: &[Placement], out: &mut impl Write) -> Result<()> {
        let cell = crossterm::terminal::window_size()
            .ok()
            .filter(|w| w.width > 0 && w.height > 0 && w.columns > 0 && w.rows > 0)
            .map(|w| {
                (
                    w.width as f64 / w.columns as f64,
                    w.height as f64 / w.rows as f64,
                )
            })
            .unwrap_or((8., 16.));
        for (slot, placement) in placements.iter().enumerate() {
            let slot = slot as u32;
            if self.drawn.contains_key(&slot) {
                continue;
            }
            if let Some(Ok(img)) = self.cache.get(&placement.asset) {
                img.show(out, placement.rect, cell, kitty_id(slot))?;
                self.drawn.insert(slot, placement.clone());
            }
        }
        Ok(())
    }
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        for slot in self.drawn.keys() {
            preview::clear(out, kitty_id(*slot))?;
        }
        self.drawn.clear();
        Ok(())
    }
}
fn kitty_id(slot: u32) -> u32 {
    std::process::id().wrapping_mul(65537).wrapping_add(slot) % u32::MAX + 1
}
impl Drop for Pictures {
    fn drop(&mut self) {
        let _ = self.clear(&mut io::stdout());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, library};
    use image::{Rgb, RgbImage};

    #[test]
    fn changed_sources_do_not_poison_the_cache() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("photo.png");
        RgbImage::from_pixel(300, 150, Rgb([0, 200, 100])).save(&path)?;
        let config = Config {
            directories: vec![tmp.path().to_owned()],
            ..Config::default()
        };
        let mut db = library::open(&tmp.path().join("catalog"))?;
        library::scan(&mut db, &config)?;
        let item = library::search(&db, "", config.sort)?.pop().unwrap();
        let cache = ThumbnailCache::open(&tmp.path().join("cache"))?;
        let mut asset = Asset {
            hash: item.hash,
            stamp: item.stamp,
            path: item.path,
            thumbnail: false,
        };
        asset.decode(1400, Some(&cache))?;
        assert!(cache.load(&asset.hash).is_none());
        asset.thumbnail = true;
        RgbImage::from_pixel(450, 250, Rgb([240, 10, 30])).save(&path)?;
        asset.decode(1400, Some(&cache))?;
        assert!(cache.load(&asset.hash).is_none());
        Ok(())
    }
}
