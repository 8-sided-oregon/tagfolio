mod animation;
mod clipboard;
mod config;
mod editor;
mod library;
mod pictures;
mod preview;
mod thumbnail_cache;
mod ui;
mod video;
mod viewer;
mod watcher;

use anyhow::{Context, Result, bail};
use config::Config;
use std::{env, path::PathBuf};

fn main() {
    if let Err(e) = run() {
        eprintln!("tagfolio: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    let mut action = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!(
                    "tagfolio [--config PATH] [init-config | scan]\n\nOpen the gallery, write an example configuration, or index directories once.\nIn the gallery, press F1 for controls."
                );
                return Ok(());
            }
            Some("--config") if path.is_none() => {
                path = Some(PathBuf::from(
                    args.next().context("--config requires a path")?,
                ))
            }
            Some("init-config" | "scan") if action.is_none() => action = arg.into_string().ok(),
            _ => bail!("unexpected argument {arg:?}. See --help"),
        }
    }
    let explicit = path.is_some();
    let path = path.map(Ok).unwrap_or_else(config::default_path)?;
    if action.as_deref() == Some("init-config") {
        config::write_example(&path)?;
        println!("Created {}", path.display());
        return Ok(());
    }
    let cfg = Config::load(&path, explicit)?;
    let mut db = library::open(&cfg.database)?;
    if action.as_deref() == Some("scan") {
        let report = library::scan(&mut db, &cfg)?;
        println!("{report}");
        if let Some(reason) = report.warning {
            bail!("{reason}")
        }
        return Ok(());
    }
    ui::run(db, cfg)
}
