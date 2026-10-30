use anyhow::{Context, Result, bail};
use std::{
    io::Write,
    process::{Command, Stdio},
};
pub fn copy(text: &str) -> Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference='Stop'; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
        ]);
        cmd.creation_flags(0x08000000);
        cmd
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("pbcopy");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Command::new("wl-copy")
    } else {
        let mut cmd = Command::new("xclip");
        cmd.args(["-selection", "clipboard"]);
        cmd
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Буфер обмена недоступен")?;
    let written = child
        .stdin
        .take()
        .context("Нет доступа к буферу обмена")?
        .write_all(text.as_bytes());
    let status = child.wait()?;
    written?;
    if !status.success() {
        bail!("Буфер обмена недоступен");
    }
    Ok(())
}
