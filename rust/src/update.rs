//! Checks GitHub for a newer release and swaps the exe for it when the user asks.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/404twillCODE/CaptureBoost/releases/latest";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    /// The patch notes.
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// "sha256:..." as computed by GitHub.
    digest: Option<String>,
}

fn numbers(version: &str) -> Vec<u32> {
    version.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

impl Release {
    pub fn is_newer(&self) -> bool {
        numbers(&self.tag_name) > numbers(VERSION)
    }

    /// For screenshots of the update window.
    pub fn example() -> Release {
        let body = Some(include_str!("../../RELEASE_NOTES.md").into());
        Release { tag_name: "v9.9.9".into(), body, assets: Vec::new() }
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent("CaptureBoost")
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build()
}

pub fn latest() -> Result<Release> {
    let text = agent().get(LATEST).call().context("could not reach GitHub")?.into_string()?;
    serde_json::from_str(&text).context("GitHub's answer was not understood")
}

/// Downloads the release's exe, checks it, and puts it where this one is.
pub fn install(release: &Release) -> Result<()> {
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("CaptureBoost.exe"))
        .context("that release has no CaptureBoost.exe")?;
    let wanted = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).context("GitHub gave no checksum")?;
    let mut bytes = Vec::new();
    agent()
        .get(&asset.browser_download_url)
        .call()
        .context("the download failed")?
        .into_reader()
        .take(200 << 20)
        .read_to_end(&mut bytes)
        .context("the download was interrupted")?;
    replace(&std::env::current_exe()?, &bytes, wanted)
}

fn replace(exe: &Path, bytes: &[u8], sha256: &str) -> Result<()> {
    let digest: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if !digest.eq_ignore_ascii_case(sha256) {
        bail!("the download failed its checksum");
    }
    let new = exe.with_extension("new");
    let old = exe.with_extension("old");
    std::fs::write(&new, bytes).context("this folder can't be written to; move CaptureBoost somewhere else")?;
    let _ = std::fs::remove_file(&old);
    // Windows lets a running exe be renamed, but not overwritten.
    std::fs::rename(exe, &old).context("could not set the old version aside")?;
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("could not put the new version in place");
    }
    Ok(())
}

/// Starts the freshly installed exe.
pub fn restart() -> Result<()> {
    // After the rename, current_exe() still names the original path.
    std::process::Command::new(std::env::current_exe()?).spawn()?;
    Ok(())
}

/// Removes the version replaced by the last update.
pub fn clean_up() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("old");
        // The previous process may still be closing.
        std::thread::spawn(move || {
            for _ in 0..20 {
                if !old.exists() || std::fs::remove_file(&old).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_by_number() {
        assert!(numbers("v0.10.0") > numbers("0.9.9"));
        assert!(numbers("v0.3.0") == numbers("0.3.0"));
    }

    #[test]
    fn swaps_the_exe_only_when_the_checksum_matches() {
        let dir = std::env::temp_dir().join(format!("captureboost-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, b"old").unwrap();
        assert!(replace(&exe, b"new", "00").is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        let good: String = Sha256::digest(b"new").iter().map(|b| format!("{b:02x}")).collect();
        replace(&exe, b"new", &good).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(exe.with_extension("old")).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs the network"]
    fn reads_the_real_latest_release() {
        let r = latest().unwrap();
        assert!(r.assets.iter().any(|a| a.digest.is_some()), "{}", r.tag_name);
    }
}
