use crate::{
    pictures::Asset,
    preview::{self, DECODE_LIMIT},
};
use anyhow::{Context, Result, ensure};
use image::{AnimationDecoder, DynamicImage, Frame, ImageDecoder, Limits, codecs::gif::GifDecoder};
use std::{
    fs::File,
    io::{BufRead, BufReader, Seek, Write},
    sync::mpsc::{self, Receiver},
    thread,
};

/// Only the UI thread writes to the terminal. Dropping the receiver cancels a
/// superseded preview, including any unsent frames for its reused Kitty ID.
pub fn start(asset: Asset, cap: u32, id: u32) -> Receiver<Result<Vec<u8>>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = (|| {
            let file = File::open(&asset.path)?;
            ensure!(
                asset.stamp.matches(file.metadata()),
                "GIF changed during preview"
            );
            stream(BufReader::new(file), cap, id, |packet| {
                send.send(Ok(packet)).is_ok()
            })
        })();
        if let Err(err) = result {
            let _ = send.send(Err(err));
        }
    });
    receive
}

fn gap(frame: &Frame) -> u32 {
    let (ms, divisor) = frame.delay().numer_denom_ms();
    // GIF delays are whole centiseconds. Give an unspecified delay a visible duration.
    if ms == 0 { 100 } else { ms / divisor }
}

fn stream(
    mut input: impl BufRead + Seek,
    cap: u32,
    id: u32,
    mut send: impl FnMut(Vec<u8>) -> bool,
) -> Result<()> {
    // The GIF reader distinguishes an absent loop extension (play once) from
    // an explicit infinite loop. Kitty encodes finite play counts as plays + 1.
    let loops = match gif::DecodeOptions::new().read_info(&mut input)?.repeat() {
        gif::Repeat::Infinite => 1,
        gif::Repeat::Finite(repetitions) => u32::from(repetitions) + 2,
    };
    input.rewind()?;
    let mut decoder = GifDecoder::new(input)?;
    ensure!(
        decoder.total_bytes() <= DECODE_LIMIT,
        "GIF exceeds the 256 MiB decode limit"
    );
    let mut limits = Limits::default();
    limits.max_alloc = Some(DECODE_LIMIT);
    decoder.set_limits(limits)?;
    let mut frames = decoder.into_frames();
    let first_gap = gap(&frames.next().context("GIF has no frames")??);
    let mut started = false;
    for frame in frames {
        let frame = frame?;
        let delay = gap(&frame);
        // The image decoder has already applied GIF offsets, transparency and disposal.
        let img = preview::fit(DynamicImage::ImageRgba8(frame.into_buffer()), cap);
        let png = preview::encode_png(&img)?;
        let mut packet = Vec::new();
        preview::send_png(
            &mut packet,
            &png,
            &format!("a=f,f=100,i={id},X=1,z={delay},"),
            "a=f,",
        )?;
        if !started {
            write!(packet, "\x1b_Ga=a,i={id},r=1,z={first_gap},s=2,q=2;\x1b\\")?;
            started = true;
        }
        if !send(packet) {
            return Ok(());
        }
    }
    if started {
        send(format!("\x1b_Ga=a,i={id},s=3,v={loops},q=2;\x1b\\").into_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Cursor;

    fn fixture(repeats: Option<gif::Repeat>, extra_frames: bool) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut gif = gif::Encoder::new(&mut data, 2, 1, &[255, 0, 0, 0, 255, 0])?;
        if let Some(count) = repeats {
            gif.set_repeat(count)?;
        }
        gif.write_frame(&gif::Frame {
            width: 2,
            height: 1,
            delay: 3,
            buffer: vec![0, 0].into(),
            dispose: gif::DisposalMethod::Keep,
            ..Default::default()
        })?;
        if extra_frames {
            // Paint just the right pixel, restoring it before the third frame.
            for (left, delay) in [(1, 7), (0, 0)] {
                gif.write_frame(&gif::Frame {
                    left,
                    width: 1,
                    height: 1,
                    delay,
                    buffer: vec![1].into(),
                    dispose: gif::DisposalMethod::Previous,
                    ..Default::default()
                })?;
            }
        }
        drop(gif);
        Ok(data)
    }

    #[test]
    fn gif_frames_preserve_disposal_timing_and_repetitions() -> Result<()> {
        for (repeat, loops) in [
            (None, 2),
            (Some(gif::Repeat::Infinite), 1),
            (Some(gif::Repeat::Finite(2)), 4),
        ] {
            let mut packets = Vec::new();
            stream(Cursor::new(fixture(repeat, true)?), 64, 17, |packet| {
                packets.push(String::from_utf8(packet).unwrap());
                true
            })?;
            assert_eq!(packets.len(), 3);
            assert!(packets[0].contains("i=17,X=1,z=70,"));
            assert!(packets[0].contains("i=17,r=1,z=30,s=2,"));
            assert!(packets[1].contains("i=17,X=1,z=100,"));
            assert!(packets[2].contains(&format!("i=17,s=3,v={loops},")));
            let red = [255, 0, 0, 255];
            let green = [0, 255, 0, 255];
            for (packet, colors) in packets.iter().zip([[red, green], [green, red]]) {
                let png = packet
                    .split_once(';')
                    .unwrap()
                    .1
                    .split_once('\x1b')
                    .unwrap()
                    .0;
                let img = image::load_from_memory(&STANDARD.decode(png)?)?.to_rgba8();
                assert_eq!(img.as_raw(), &colors.concat());
            }
        }
        Ok(())
    }

    #[test]
    fn single_frame_gif_uses_only_the_static_placement() -> Result<()> {
        stream(Cursor::new(fixture(None, false)?), 64, 17, |_| {
            panic!("unexpected animation command")
        })
    }
}
