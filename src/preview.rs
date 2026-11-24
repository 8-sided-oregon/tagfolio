use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition},
    queue,
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use ratatui::layout::Rect;
use std::{
    io::{Cursor, Write},
    path::Path,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

pub struct Preview {
    width: u32,
    height: u32,
    png: Vec<u8>,
}
impl Preview {
    fn decode(path: &Path, cap: u32) -> Result<Self> {
        let mut decoder = ImageReader::open(path)?
            .with_guessed_format()?
            .into_decoder()?;
        ensure!(
            decoder.total_bytes() <= 256 * 1024 * 1024,
            "image exceeds the 256 MiB decode limit"
        );
        let orientation = decoder.orientation()?;
        let mut img = DynamicImage::from_decoder(decoder)?;
        if img.width().max(img.height()) > cap {
            img = img.thumbnail(cap, cap);
        }
        img.apply_orientation(orientation);
        let mut buffer = Cursor::new(Vec::new());
        img.write_to(&mut buffer, ImageFormat::Png)?;
        Ok(Self {
            width: img.width(),
            height: img.height(),
            png: buffer.into_inner(),
        })
    }

    pub fn show(&self, out: &mut impl Write, area: Rect, cell: (f64, f64)) -> Result<()> {
        let aspect = self.width as f64 * cell.1 / (self.height as f64 * cell.0);
        let (cols, rows, axis) = if area.width as f64 / area.height as f64 <= aspect {
            (
                area.width,
                (area.width as f64 / aspect).ceil() as u16,
                format!("c={}", area.width),
            )
        } else {
            (
                (area.height as f64 * aspect).ceil() as u16,
                area.height,
                format!("r={}", area.height),
            )
        };
        queue!(
            out,
            SavePosition,
            MoveTo(
                area.x + area.width.saturating_sub(cols) / 2,
                area.y + area.height.saturating_sub(rows) / 2
            )
        )?;
        let mut chunks = self.png.chunks(3072).peekable();
        let mut first = true;
        while let Some(data) = chunks.next() {
            write!(out, "\x1b_G")?;
            if first {
                write!(out, "a=T,f=100,t=d,i={},C=1,{axis},", std::process::id())?;
                first = false;
            }
            write!(
                out,
                "q=2,m={};{}\x1b\\",
                u8::from(chunks.peek().is_some()),
                STANDARD.encode(data)
            )?;
        }
        queue!(out, RestorePosition)?;
        out.flush()?;
        Ok(())
    }
}

pub fn clear(out: &mut impl Write) -> std::io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={},q=2;\x1b\\", std::process::id())?;
    out.flush()
}

type Request = (u64, PathBuf);
type Reply = (u64, Result<Preview>);
pub fn worker(cap: u32) -> (Sender<Request>, Receiver<Reply>) {
    let (requests, jobs) = mpsc::channel::<Request>();
    let (done, replies) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(job) = jobs.recv() {
            let (version, path) = jobs.try_iter().last().unwrap_or(job);
            if done.send((version, Preview::decode(&path, cap))).is_err() {
                break;
            }
        }
    });
    (requests, replies)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_chunk_transfer_round_trips_without_repeating_placement() -> Result<()> {
        let frame = Preview {
            width: 200,
            height: 100,
            png: (0..10_000).map(|i| i as u8).collect(),
        };
        let mut output = Vec::new();
        frame.show(&mut output, Rect::new(5, 3, 20, 20), (8., 16.))?;
        let output = String::from_utf8(output)?;
        let packets: Vec<_> = output
            .split("\x1b_G")
            .skip(1)
            .map(|p| p.split_once("\x1b\\").unwrap().0.split_once(';').unwrap())
            .collect();
        assert_eq!(packets.len(), 4);
        assert!(packets[0].0.contains("a=T,f=100"));
        assert!(packets[0].0.contains("c=20,"));
        let mut data = Vec::new();
        for (i, (header, body)) in packets.iter().enumerate() {
            assert!(body.len() <= 4096);
            assert!(header.ends_with(if i == 3 { "m=0" } else { "m=1" }));
            if i > 0 {
                assert!(!header.contains("a="));
            }
            data.extend(STANDARD.decode(body)?);
        }
        assert_eq!(data, frame.png);
        Ok(())
    }
}
