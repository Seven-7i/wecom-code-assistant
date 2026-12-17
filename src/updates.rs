use anyhow::{Context, Result};
use reqwest::StatusCode;
use semver::Version;
use serde::Deserialize;
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_API: &str =
    "https://api.github.com/repos/Seven-7i/wecom-code-assistant/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/Seven-7i/wecom-code-assistant/releases";

#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    NoRelease,
    Current,
    Available { tag: String, version: Version },
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

pub async fn check() -> Result<Check> {
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .get(LATEST_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .header(
            "User-Agent",
            concat!("wecom-code-assistant/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .context("无法连接 GitHub，请稍后重试")?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(Check::NoRelease);
    }
    if matches!(
        response.status(),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    ) {
        anyhow::bail!("GitHub 暂时拒绝了请求，请稍后重试");
    }
    let release: Release = response
        .error_for_status()
        .context("GitHub 暂时无法提供版本信息")?
        .json()
        .await
        .context("无法读取 GitHub 发布信息")?;
    compare(CURRENT_VERSION, release.tag_name)
}

fn compare(current: &str, tag: String) -> Result<Check> {
    let current = Version::parse(current).context("无法识别当前版本")?;
    let version = Version::parse(tag.strip_prefix('v').unwrap_or(&tag))
        .context("GitHub 发布标签应使用 vX.Y.Z 格式")?;
    if version.cmp_precedence(&current).is_gt() {
        Ok(Check::Available { tag, version })
    } else {
        Ok(Check::Current)
    }
}

pub fn release_page(tag: &str) -> String {
    format!("{RELEASES_PAGE}/tag/{tag}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_versions_by_semantic_precedence() -> Result<()> {
        assert_eq!(
            compare("0.2.9", "v0.2.10".into())?,
            Check::Available {
                tag: "v0.2.10".into(),
                version: Version::new(0, 2, 10),
            }
        );
        assert_eq!(compare("0.2.0", "0.1.9".into())?, Check::Current);
        assert_eq!(compare("0.2.0", "v0.2.0+build.9".into())?, Check::Current);
        assert!(compare("0.2.0", "latest".into()).is_err());
        Ok(())
    }
}
