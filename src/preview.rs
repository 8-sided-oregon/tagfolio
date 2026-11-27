use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition},
    queue,
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use ratatui::layout::Rect;
use std::{
    fs::File,
    io::{BufReader, Cursor, Write},
};

pub const DECODE_LIMIT: u64 = 256 * 1024 * 1024;

pub struct Preview {
    pub is_gif: bool,
    width: u32,
    height: u32,
    png: Vec<u8>,
}
impl Preview {
    pub fn decode(source: &File, cap: u32) -> Result<Self> {
        Self::render(source, Some(cap))
    }

    pub fn full_size_png(source: &File) -> Result<Vec<u8>> {
        Ok(Self::render(source, None)?.png)
    }

    fn render(source: &File, max_edge: Option<u32>) -> Result<Self> {
        let reader = ImageReader::new(BufReader::new(source)).with_guessed_format()?;
        let is_gif = reader.format() == Some(ImageFormat::Gif);
        let mut decoder = reader.into_decoder()?;
        ensure!(
            decoder.total_bytes() <= DECODE_LIMIT,
            "image exceeds the 256 MiB decode limit"
        );
        let orientation = decoder.orientation()?;
        let mut img = DynamicImage::from_decoder(decoder)?;
        if let Some(cap) = max_edge {
            img = fit(img, cap);
        }
        img.apply_orientation(orientation);
        Ok(Self {
            is_gif,
            width: img.width(),
            height: img.height(),
            png: encode_png(&img)?,
        })
    }

    pub fn png(&self) -> &[u8] {
        &self.png
    }

    pub fn from_cached_png(png: Vec<u8>, cap: u32) -> Option<Self> {
        let (width, height) = ImageReader::with_format(Cursor::new(&png), ImageFormat::Png)
            .into_dimensions()
            .ok()?;
        (width > 0 && height > 0 && width.max(height) <= cap).then_some(Self {
            width,
            height,
            png,
            is_gif: false,
        })
    }

    pub fn show(&self, out: &mut impl Write, area: Rect, cell: (f64, f64), id: u32) -> Result<()> {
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
        send_png(
            out,
            &self.png,
            &format!("a=T,f=100,t=d,i={id},C=1,{axis},"),
            "",
        )?;
        queue!(out, RestorePosition)?;
        out.flush()?;
        Ok(())
    }
}

pub fn fit(img: DynamicImage, cap: u32) -> DynamicImage {
    if img.width().max(img.height()) > cap {
        img.thumbnail(cap, cap)
    } else {
        img
    }
}

pub fn encode_png(img: &DynamicImage) -> Result<Vec<u8>> {
    let mut buffer = Cursor::new(Vec::new());
    img.write_to(&mut buffer, ImageFormat::Png)?;
    Ok(buffer.into_inner())
}

pub fn send_png(
    out: &mut impl Write,
    png: &[u8],
    header: &str,
    continuation: &str,
) -> std::io::Result<()> {
    let mut chunks = png.chunks(3072).peekable();
    let mut keys = header;
    while let Some(data) = chunks.next() {
        write!(
            out,
            "\x1b_G{keys}q=2,m={};{}\x1b\\",
            u8::from(chunks.peek().is_some()),
            STANDARD.encode(data)
        )?;
        keys = continuation;
    }
    Ok(())
}

pub fn clear(out: &mut impl Write, id: u32) -> std::io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_chunk_transfer_round_trips_without_repeating_placement() -> Result<()> {
        let frame = Preview {
            is_gif: false,
            width: 200,
            height: 100,
            png: (0..10_000).map(|i| i as u8).collect(),
        };
        let mut output = Vec::new();
        frame.show(&mut output, Rect::new(5, 3, 20, 20), (8., 16.), 17)?;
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
