#[cfg(windows)]
use anyhow::Context;
use anyhow::Result;
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Clone, Debug, Deserialize)]
struct Asset {
    name: String,
}

// Only stable three-part release tags are eligible for automatic installation.
fn version(tag: &str) -> Option<[u64; 3]> {
    let parts: Vec<_> = tag.strip_prefix('v').unwrap_or(tag).split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut result = [0; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        result[i] = part.parse().ok()?;
    }
    Some(result)
}
fn eligible(release: &Release, current: &str) -> bool {
    !release.draft
        && !release.prerelease
        && matches!((version(&release.tag_name), version(current)), (Some(next), Some(now)) if next > now)
        && ["ymtui-windows-x64.zip", "ymtui-windows-x64.zip.sha256"]
            .iter()
            .all(|name| release.assets.iter().any(|asset| asset.name == *name))
}
pub fn check() -> Result<Option<Release>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("ymtui/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(8))
        .build()?;
    let response = client
        .get("https://api.github.com/repos/size-prog/Ymtui/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let release: Release = response.error_for_status()?.json()?;
    Ok(eligible(&release, env!("CARGO_PKG_VERSION")).then_some(release))
}

#[cfg(windows)]
pub fn launch(release: &Release) -> Result<()> {
    use std::{fs, os::windows::process::CommandExt, process::Command};
    anyhow::ensure!(version(&release.tag_name).is_some(), "Invalid release tag");
    let exe = std::env::current_exe()?;
    let directory = exe.parent().context("No executable directory")?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let work = std::env::temp_dir().join(format!("ymtui-update-{}-{nonce}", std::process::id()));
    fs::create_dir(&work)?;
    let setup = (|| -> Result<()> {
        fs::write(
            work.join("install-online.ps1"),
            include_str!("../install-online.ps1"),
        )?;
        fs::write(work.join("update.ps1"), include_str!("../update.ps1"))?;
        // A dedicated interactive console displays installation progress and errors.
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(work.join("update.ps1"))
            .arg("-ParentId")
            .arg(std::process::id().to_string())
            .arg("-InstallDir")
            .arg(directory)
            .arg("-Version")
            .arg(&release.tag_name)
            .creation_flags(0x00000010) // CREATE_NEW_CONSOLE
            .spawn()
            .context("Не удалось запустить установщик обновления")?;
        Ok(())
    })();
    if setup.is_err() {
        let _ = fs::remove_dir_all(&work);
    }
    setup
}
#[cfg(not(windows))]
pub fn launch(_: &Release) -> Result<()> {
    anyhow::bail!("Автообновление доступно только для Windows x64")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: ["ymtui-windows-x64.zip", "ymtui-windows-x64.zip.sha256"]
                .into_iter()
                .map(|name| Asset { name: name.into() })
                .collect(),
        }
    }
    #[test]
    fn numeric_versions_and_invalid_tags() {
        assert!(eligible(&release("v1.10.0"), "1.9.9"));
        for tag in [
            "v1.1.0",
            "v1.0.9",
            "v1.2.0-beta",
            "1.2",
            "v1.2.3;exit",
            "v1.+2.3",
        ] {
            assert!(!eligible(&release(tag), "1.1.0"), "{tag}");
        }
    }
    #[test]
    fn rejects_unpublished_or_incomplete_release() {
        let mut r = release("v2.0.0");
        r.draft = true;
        assert!(!eligible(&r, "1.1.0"));
        r.draft = false;
        r.prerelease = true;
        assert!(!eligible(&r, "1.1.0"));
        r.prerelease = false;
        r.assets.pop();
        assert!(!eligible(&r, "1.1.0"));
    }
}
