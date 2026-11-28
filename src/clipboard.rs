use crate::preview::Preview;
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
};

pub enum CopyKind {
    Image,
    VideoFrame,
    Path,
    Tags(String),
}

impl CopyKind {
    fn name(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::VideoFrame => "video frame",
            Self::Path => "path",
            Self::Tags(_) => "tags",
        }
    }

    fn payload(&self, path: &Path) -> Result<Vec<u8>> {
        match self {
            Self::Image => {
                let source =
                    File::open(path).with_context(|| format!("opening {}", path.display()))?;
                Preview::full_size_png(&source)
            }
            Self::VideoFrame => crate::video::first_frame(path, None),
            Self::Tags(tags) => Ok(tags.as_bytes().to_vec()),
            Self::Path => {
                let text = path
                    .to_str()
                    .context("the selected path cannot be represented as UTF-8 text")?;
                Ok(text.as_bytes().to_vec())
            }
        }
    }
}

pub struct Clipboard {
    requests: Option<Sender<(CopyKind, PathBuf)>>,
    messages: Receiver<String>,
    worker: Option<JoinHandle<()>>,
}
impl Clipboard {
    pub fn new() -> Self {
        let (requests, jobs) = mpsc::channel::<(CopyKind, PathBuf)>();
        let (done, messages) = mpsc::channel();
        let worker = thread::spawn(move || {
            while let Ok(job) = jobs.recv() {
                let (kind, path) = jobs.try_iter().last().unwrap_or(job);
                let copied = kind.payload(&path).and_then(|bytes| publish(&kind, &bytes));
                let message = match copied {
                    Ok(()) => format!("Copied {} · {}", kind.name(), path.display()),
                    Err(err) => format!("Copy failed · {err:#}"),
                };
                if done.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            requests: Some(requests),
            messages,
            worker: Some(worker),
        }
    }

    pub fn request(&self, kind: CopyKind, path: &Path) -> String {
        let name = kind.name();
        if self
            .requests
            .as_ref()
            .is_some_and(|tx| tx.send((kind, path.to_owned())).is_ok())
        {
            format!("Copying {name}…")
        } else {
            "Clipboard worker unavailable".into()
        }
    }

    pub fn status(&self) -> Option<String> {
        self.messages.try_iter().last()
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // A quick copy followed by quit must finish handing the data to the system.
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn pipe_to(program: &str, args: &[&str], bytes: &[u8]) -> Result<()> {
    // Clipboard owners may stay alive to serve paste requests after the helper forks.
    let mut child = Command::new(program)
        .args(args)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let sent = child
        .stdin
        .take()
        .expect("piped clipboard stdin")
        .write_all(bytes);
    let status = child
        .wait()
        .with_context(|| format!("waiting for {program}"))?;
    ensure!(
        status.success(),
        "{program} could not set the clipboard ({status})"
    );
    sent.with_context(|| format!("sending clipboard data to {program}"))
}

#[cfg(not(target_os = "macos"))]
fn publish(kind: &CopyKind, bytes: &[u8]) -> Result<()> {
    use std::env;
    let has_display = |name| env::var_os(name).is_some_and(|v| !v.is_empty());
    let mut errors = Vec::new();
    if has_display("WAYLAND_DISPLAY") || has_display("WAYLAND_SOCKET") {
        let mime = match kind {
            CopyKind::Image | CopyKind::VideoFrame => "image/png",
            CopyKind::Path | CopyKind::Tags(_) => "text/plain;charset=utf-8",
        };
        match pipe_to("wl-copy", &["--type", mime], bytes) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    if has_display("DISPLAY") {
        let target = match kind {
            CopyKind::Image | CopyKind::VideoFrame => "image/png",
            CopyKind::Path | CopyKind::Tags(_) => "UTF8_STRING",
        };
        match pipe_to(
            "xclip",
            &["-selection", "clipboard", "-in", "-target", target],
            bytes,
        ) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    ensure!(!errors.is_empty(), "no Wayland or X11 display available");
    anyhow::bail!("{}", errors.join(" · "))
}

#[cfg(target_os = "macos")]
fn publish(kind: &CopyKind, bytes: &[u8]) -> Result<()> {
    const SET_PASTEBOARD: &str = r#"
        ObjC.import('AppKit')
        function run(args) {
            const data = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile
            const board = $.NSPasteboard.generalPasteboard
            board.clearContents
            if (!board.setDataForType(data, $(args[0]))) throw Error('Pasteboard write failed')
        }
    "#;
    let uti = match kind {
        CopyKind::Image | CopyKind::VideoFrame => "public.png",
        CopyKind::Path | CopyKind::Tags(_) => "public.utf8-plain-text",
    };
    pipe_to(
        "/usr/bin/osascript",
        &["-l", "JavaScript", "-e", SET_PASTEBOARD, uti],
        bytes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn image_payload_preserves_dimensions_and_alpha() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("original.png");
        let expected =
            RgbaImage::from_fn(1601, 9, |x, y| Rgba([x as u8, y as u8, 218, (x + y) as u8]));
        expected.save(&path)?;
        let payload = CopyKind::Image.payload(&path)?;
        assert!(payload.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(image::load_from_memory(&payload)?.to_rgba8(), expected);
        Ok(())
    }

    #[test]
    fn path_payload_is_exact_utf8_with_no_quoting_or_added_newline() -> Result<()> {
        let path = Path::new("/pictures/été\n2026/a b's.png");
        assert_eq!(
            CopyKind::Path.payload(path)?,
            path.as_os_str().as_encoded_bytes()
        );
        Ok(())
    }
}
