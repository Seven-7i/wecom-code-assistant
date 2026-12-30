use anyhow::{Context, Result, ensure};
use reqwest::StatusCode;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_API: &str = "https://api.github.com/repos/Seven-7i/wecom-code-assistant/releases/latest";
const DOWNLOAD_BASE: &str = "https://github.com/Seven-7i/wecom-code-assistant/releases/download";
const ASSET_NAME: &str = "wecom-code-assistant.exe";
const MAX_BYTES: u64 = 128 * 1024 * 1024;

pub enum Check {
    NoRelease,
    Current,
    Downloaded(Prepared),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
    state: String,
}

impl Asset {
    fn checksum(&self) -> Result<&str> {
        ensure!(self.state == "uploaded" && (1..=MAX_BYTES).contains(&self.size), "安装包未就绪或大小无效");
        self.digest.as_deref().and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            .context("发布版本缺少有效的 SHA-256 校验值")
    }
}

fn newer(current: &str, tag: &str) -> Result<Option<Version>> {
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).context("无法识别 GitHub 发布版本")?;
    let current = Version::parse(current)?;
    Ok((version.pre.is_empty() && version.cmp_precedence(&current).is_gt()).then_some(version))
}

pub async fn check_and_download(progress: impl Fn(u8)) -> Result<Check> {
    let client = reqwest::Client::builder().https_only(true)
        .user_agent(concat!("wecom-code-assistant/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10)).build()?;
    let response = client.get(LATEST_API).timeout(Duration::from_secs(15))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .send().await.context("无法连接 GitHub，请稍后重试")?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(Check::NoRelease);
    }
    let release: Release = response.error_for_status().context("GitHub 暂时无法提供版本信息")?
        .json().await.context("无法读取 GitHub 发布信息")?;
    if release.draft || release.prerelease {
        return Ok(Check::NoRelease);
    }
    let Some(version) = newer(CURRENT_VERSION, &release.tag_name)? else {
        return Ok(Check::Current);
    };
    let asset = release.assets.iter().find(|a| a.name == ASSET_NAME).context("发布页中缺少 Windows 安装包")?;
    let target = std::env::current_exe()?;
    let url = format!("{DOWNLOAD_BASE}/{}/{ASSET_NAME}", release.tag_name);
    Ok(Check::Downloaded(download(&client, &url, asset, &version, &target, std::process::id(), progress).await?))
}

async fn download(
    client: &reqwest::Client, url: &str, asset: &Asset, version: &Version,
    target: &Path, pid: u32, progress: impl Fn(u8),
) -> Result<Prepared> {
    let digest = asset.checksum()?;
    let dir = tempfile::Builder::new().prefix(".wecom-update-")
        .tempdir_in(target.parent().context("无法确定程序目录")?)
        .context("无法写入程序目录，请检查目录权限")?;
    let mut file = File::create(dir.path().join("new.exe"))?;
    progress(0);
    let mut response = client.get(url)
        .timeout(Duration::from_secs(180)).send().await.context("下载新版失败")?
        .error_for_status().context("下载新版失败")?;
    let mut hash = Sha256::new();
    let mut received = 0;
    let mut last = 0;
    while let Some(chunk) = response.chunk().await.context("安装包下载中断")? {
        received += chunk.len() as u64;
        ensure!(received <= asset.size, "安装包超过发布大小");
        file.write_all(&chunk)?;
        hash.update(&chunk);
        let percent = (received * 100 / asset.size) as u8;
        if percent != last {
            progress(percent);
            last = percent;
        }
    }
    ensure!(received == asset.size && format!("{:x}", hash.finalize()).eq_ignore_ascii_case(digest),
        "安装包大小或 SHA-256 校验失败");
    file.sync_all()?;
    drop(file);
    Prepared::start(dir, target, version, digest, pid)
}

pub struct Prepared {
    input: ChildStdin,
    dir: TempDir,
}

pub fn signal_ready() -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
    };
    let Some(name) = std::env::var_os("WCA_UPDATE_READY").filter(|name| !name.is_empty()) else {
        return Ok(());
    };
    let wide: Vec<_> = name.encode_wide().chain([0]).collect();
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr());
        ensure!(!event.is_null(), "无法连接更新程序");
        let ok = SetEvent(event);
        CloseHandle(event);
        ensure!(ok != 0, "无法确认新版启动");
    }
    Ok(())
}

impl Prepared {
    // Bind to the old process before signalling readiness. EOF cancels an unused handoff.
    fn start(dir: TempDir, target: &Path, version: &Version, digest: &str, pid: u32) -> Result<Self> {
        let shell = PathBuf::from(std::env::var_os("SystemRoot").context("找不到 Windows 目录")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut child = Command::new(shell)
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", include_str!("update-windows.ps1")])
            .env("WCA_UPDATE_TARGET", target).env("WCA_UPDATE_DIR", dir.path())
            .env("WCA_UPDATE_VERSION", version.to_string()).env("WCA_UPDATE_DIGEST", digest)
            .env("WCA_UPDATE_PARENT", pid.to_string()).creation_flags(0x0800_0000)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().context("无法启动 Windows 更新程序")?;
        let mut ready = String::new();
        BufReader::new(child.stdout.take().context("无法读取更新程序状态")?).read_line(&mut ready)?;
        if ready.trim() != "ready" {
            let output = child.wait_with_output()?;
            let reason = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("更新程序未就绪：{}", reason.lines().next().unwrap_or("请检查安装包版本和目录权限"));
        }
        Ok(Self { input: child.stdin.take().context("更新程序管道不可用")?, dir })
    }

    pub fn install(mut self, resume_service: bool) -> Result<()> {
        let command: &[u8] = if resume_service { b"install-resume\n" } else { b"install\n" };
        self.input.write_all(command).context("无法交接更新，旧版仍在运行")?;
        let _ = self.dir.keep();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
