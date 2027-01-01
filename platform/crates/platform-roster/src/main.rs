//! Held native roster-only executable. No general server or agent dependencies.
use std::{ffi::OsStr, path::PathBuf};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os();
    let _ = args.next();
    let first = args.next();
    if first.as_deref() == Some(OsStr::new("--help")) && args.next().is_none() {
        println!("nero-platform-roster --profile <explicit private synthetic snapshot>");
        return Ok(());
    }
    if first.as_deref() == Some(OsStr::new("--version")) && args.next().is_none() {
        println!("nero-platform-roster {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if first.as_deref() != Some(OsStr::new("--profile")) {
        anyhow::bail!("Experimental roster requires an explicit private profile.")
    }
    let profile = args.next().ok_or_else(|| {
        anyhow::anyhow!("Experimental roster requires an explicit private profile.")
    })?;
    if args.next().is_some() {
        anyhow::bail!("Unsupported experimental roster arguments.")
    }
    nero_platform_roster::run(PathBuf::from(profile)).await
}
