use crate::preview::{self, Preview};
use anyhow::Result;
use ratatui::layout::Rect;
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Asset {
    pub image: i64,
    pub path: PathBuf,
    pub thumbnail: bool,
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
    pub fn new(full_cap: u32) -> Self {
        let (send, jobs) = mpsc::channel::<Vec<Asset>>();
        let (done, replies) = mpsc::channel();
        thread::spawn(move || {
            let mut pending = Vec::new().into_iter();
            loop {
                if let Some(jobs) = jobs.try_iter().last() {
                    pending = jobs.into_iter();
                }
                let Some(asset) = pending.next() else {
                    match jobs.recv() {
                        Ok(jobs) => pending = jobs.into_iter(),
                        Err(_) => break,
                    }
                    continue;
                };
                let cap = if asset.thumbnail { 256 } else { full_cap };
                let decoded = Preview::decode(&asset.path, cap).map_err(|e| format!("{e:#}"));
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
