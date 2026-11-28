use anyhow::{Context, Result, ensure};
use std::{
    env,
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
};

pub fn command(path: &Path, video: bool) -> Result<String> {
    let (variable, example) = if video {
        ("MEDIA_PLAYER", "mpv")
    } else {
        ("IMAGE_VIEWER", "feh")
    };
    let viewer =
        env::var(variable).with_context(|| format!("set {variable}, for example {example}"))?;
    command_for(&viewer, path).with_context(|| format!("invalid {variable}"))
}

fn command_for(viewer: &str, path: &Path) -> Result<String> {
    let words = if Path::new(viewer).is_file() {
        vec![viewer.to_owned()]
    } else {
        shlex::split(viewer).context("invalid quotes in command")?
    };
    ensure!(
        words.first().is_some_and(|p| !p.is_empty()),
        "empty command"
    );
    let program = shlex::try_join(words.iter().map(String::as_str))?;
    // A positional argument preserves paths that can't be shown in a one-line UTF-8 editor.
    let image = match path.to_str().filter(|s| !s.chars().any(char::is_control)) {
        Some(s) => shlex::try_quote(s)?,
        None => r#""$1""#.into(),
    };
    Ok(format!("{program} {image}"))
}

/// Keep the gallery interactive and reap viewers as they finish.
#[derive(Default)]
pub struct Viewers(Vec<Child>);
impl Viewers {
    pub fn launch(&mut self, line: &str, image: &Path) -> Result<()> {
        ensure!(!line.trim().is_empty(), "enter a viewer command");
        let child = Command::new("/bin/sh")
            .args(["-c", line, "tagfolio"])
            .arg(image)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .context("launching viewer command")?;
        self.0.push(child);
        Ok(())
    }

    pub fn poll(&mut self) -> Option<String> {
        let mut error = None;
        self.0.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                if !status.success() {
                    error = Some(format!("Viewer command failed ({status})"));
                }
                false
            }
            Err(err) => {
                error = Some(format!("Waiting for viewer: {err}"));
                false
            }
        });
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

    #[test]
    fn default_line_matches_viewer_flags_and_one_literal_path() -> Result<()> {
        assert_eq!(
            command_for("feh", Path::new("/home/yther/file.png"))?,
            "feh /home/yther/file.png"
        );
        for path in [
            Path::new("/pictures/été's $(printf wrong);file.png"),
            Path::new(OsStr::from_bytes(b"/photos/\xff\n.png")),
        ] {
            let line = command_for("printf '%s\\n' 'viewer flag'", path)?;
            let out = Command::new("/bin/sh")
                .args(["-c", &line, "tagfolio"])
                .arg(path)
                .output()?;
            let expected = [
                b"viewer flag\n".as_slice(),
                path.as_os_str().as_bytes(),
                b"\n",
            ]
            .concat();
            assert!(out.status.success());
            assert_eq!(out.stdout, expected);
        }
        assert!(command_for(" ", Path::new("/image")).is_err());
        assert!(command_for("feh \"", Path::new("/image")).is_err());
        Ok(())
    }
}
