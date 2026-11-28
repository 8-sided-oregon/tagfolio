use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    process::{Command, Stdio},
};

// Treat the input as a local file. Video previews never need network protocols.
const LOCAL_PROTOCOLS: &str = "file,crypto,data";

pub fn has_video(path: &Path) -> Result<bool> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            LOCAL_PROTOCOLS,
            "-select_streams",
            "V:0",
            "-show_entries",
            "stream=index:format=format_name",
            "-of",
            "default=nw=1",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("starting ffprobe for video discovery")?;
    let fields = String::from_utf8_lossy(&out.stdout);
    // Uppercase V excludes album covers. FFprobe also exposes standalone stills
    // through image demuxers; these belong to the gallery's image filter.
    let still = fields
        .lines()
        .filter_map(|s| s.strip_prefix("format_name="))
        .flat_map(|s| s.split(','))
        .any(|name| {
            name.ends_with("_pipe")
                || matches!(name, "image2" | "image2pipe" | "gif" | "apng" | "ico")
        });
    Ok(out.status.success() && !still && fields.lines().any(|s| s.starts_with("index=")))
}

pub fn first_frame(path: &Path, cap: Option<u32>) -> Result<Vec<u8>> {
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            LOCAL_PROTOCOLS,
            "-max_pixels",
            "67108864",
            "-i",
        ])
        .arg(path)
        .args(["-map", "0:V:0", "-frames:v", "1"]);
    if let Some(cap) = cap {
        // Fit the display aspect ratio, including anamorphic and rotated video.
        let aspect = "if(gt(dar,0),dar,iw/ih)";
        command.arg("-vf").arg(format!(
            "scale=w='max(1,min({cap},round(min(ih,{cap})*{aspect})))':h='max(1,min(min(ih,{cap}),round({cap}/{aspect})))',setsar=1"
        ));
    }
    let out = command
        .args([
            "-c:v",
            "png",
            "-threads:v",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .output()
        .context("starting ffmpeg to extract the first video frame")?;
    ensure!(
        out.status.success() && !out.stdout.is_empty(),
        "FFmpeg could not decode a first frame: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, library};
    use std::fs;

    #[test]
    fn video_filter_and_first_frame_follow_content() -> Result<()> {
        if ["ffmpeg", "ffprobe"]
            .iter()
            .any(|tool| Command::new(tool).arg("-version").output().is_err())
        {
            return Ok(());
        }
        let tmp = tempfile::tempdir()?;
        let mut cfg = Config {
            directories: vec![tmp.path().to_owned()],
            database: tmp.path().join("library"),
            ..Config::default()
        };
        let path = tmp.path().join("two frame clip");
        let mut data = b"YUV4MPEG2 W4 H2 F1:1 Ip A1:1 C420jpeg\n".to_vec();
        for y in [16, 235] {
            data.extend(b"FRAME\n");
            data.extend([y; 8]);
            data.extend([128; 4]);
        }
        fs::write(&path, data)?;
        let mut db = library::open(&cfg.database)?;
        library::scan(&mut db, &cfg)?;
        let item = library::search(&db, "", cfg.sort)?.pop().unwrap();
        assert!(item.video && item.path == path);
        let frame = image::load_from_memory(&first_frame(&path, Some(2))?)?.to_rgb8();
        assert_eq!(frame.dimensions(), (2, 1));
        assert!(frame.as_raw().iter().all(|&byte| byte < 5));
        cfg.video_extensions = Some(vec![]);
        library::scan(&mut db, &cfg)?;
        assert!(library::search(&db, "", cfg.sort)?.is_empty());
        Ok(())
    }
}
