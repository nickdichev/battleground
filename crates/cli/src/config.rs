//! `bgr config`.

use anyhow::{Result, bail};

use crate::cmd::ConfigCmd;

pub(super) fn config_cmd(cmd: &ConfigCmd) -> Result<()> {
    let path = battleground_config::path();
    match cmd {
        ConfigCmd::Path => println!("{}", path.display()),
        ConfigCmd::Default => print!("{}", battleground_config::template()),
        ConfigCmd::Init => {
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, battleground_config::template())?;
            println!("wrote {}", path.display());
        }
        ConfigCmd::Check => {
            let loaded = battleground_config::load();
            if !loaded.path.exists() {
                println!("{}: not there, using defaults (`bgr config init` writes one)", loaded.path.display());
            } else if loaded.problems.is_empty() {
                println!("{}: ok", loaded.path.display());
            } else {
                for p in &loaded.problems {
                    eprintln!("{}: {p}", loaded.path.display());
                }
                std::process::exit(1);
            }
        }
    }
    Ok(())
}
