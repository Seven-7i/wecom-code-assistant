use crate::config::Settings;
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use crate::approvals::{Approvals, ChatRequest};
use tokio::sync::watch;

pub struct Review<'a> {
    pub approvals: &'a Approvals,
    pub scope: ChatRequest<'a>,
    pub progress: &'a watch::Sender<String>,
}

pub fn workspace(settings: &Settings, name: &str) -> Result<PathBuf> {
    let source = settings.sources.iter()
        .find(|s| s.has_folder() && s.name.eq_ignore_ascii_case(name.trim()))
        .context("请选择桌面端已配置的项目名称")?;
    let path = source.folder.canonicalize().context("找不到配置的项目目录")?;
    ensure!(path.is_dir(), "项目目录不可用");
    Ok(path)
}

pub fn is_project(settings: &Settings, dir: &Path) -> bool {
    settings.sources.iter().filter(|s| s.has_folder())
        .any(|s| s.folder.canonicalize().is_ok_and(|root| root == dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{assistant, config::{Provider, Source, IssueSettings}};

    #[test]
    fn legacy_mode_is_ignored_and_named_projects_can_be_selected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut settings: Settings = serde_json::from_str(r#"{"mode":"read_only"}"#)?;
        settings.sources.push(Source {
            name: "客户系统".into(),
            folder: dir.path().to_owned(),
            issues: IssueSettings { provider: Provider::GitHub, repository: "ent/crm".into(), ..Default::default() },
        });
        let tools = assistant::tools(&settings);
        assert_eq!(tools.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(), ["select_workspace", "zip_read_text"]);
        assert!(is_project(&settings, &workspace(&settings, "客户系统")?));
        assert!(workspace(&settings, dir.path().to_str().unwrap()).is_err());
        assert!(workspace(&settings, "另一个项目").is_err());
        Ok(())
    }

}
