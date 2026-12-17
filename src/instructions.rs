use crate::config::{IssueSettings, Provider, Settings, Source};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;

enum Kind {
    Folder,
    GitHub,
    GitLab,
}

fn declaration(line: &str) -> Option<(Kind, &str, &str)> {
    let (left, value) = line
        .trim()
        .strip_prefix("- ")
        .unwrap_or(line.trim())
        .split_once('=')?;
    for (prefix, kind) in [
        ("目录 ", Kind::Folder),
        ("GitHub ", Kind::GitHub),
        ("GitLab ", Kind::GitLab),
    ] {
        if let Some(name) = left.strip_prefix(prefix) {
            return Some((kind, name.trim(), value.trim()));
        }
    }
    None
}

pub fn model_text(text: &str) -> String {
    text.lines()
        .filter(|line| declaration(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn editor_text(settings: &Settings) -> String {
    let mut text = settings.instructions.clone();
    if text.lines().any(|line| declaration(line).is_some()) || settings.sources.is_empty() {
        return text;
    }
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    let mut lines = Vec::new();
    for source in &settings.sources {
        if source.has_folder() {
            lines.push(format!(
                "目录 {} = {}",
                source.name,
                source.folder.display()
            ));
        }
        match source.issues.provider {
            Provider::GitHub => lines.push(format!(
                "GitHub {} = {}",
                source.name, source.issues.repository
            )),
            Provider::GitLab => lines.push(format!(
                "GitLab {} = {} | {}",
                source.name, source.issues.origin, source.issues.repository
            )),
            Provider::Disabled => {}
        }
    }
    text.push_str(&lines.join("\n"));
    text
}

pub fn sources(text: &str, previous: &[Source]) -> Result<Vec<Source>> {
    let mut sources: Vec<Source> = Vec::new();
    for (line_number, line) in text.lines().enumerate() {
        let Some((kind, name, value)) = declaration(line) else {
            continue;
        };
        let result = (|| -> Result<()> {
            ensure!(
                !name.is_empty() && !value.is_empty(),
                "资料名称和配置值不能为空"
            );
            let index = sources
                .iter()
                .position(|source| source.name.eq_ignore_ascii_case(name))
                .unwrap_or(sources.len());
            if index == sources.len() {
                sources.push(Source {
                    name: name.to_owned(),
                    ..Default::default()
                });
            }
            let source = &mut sources[index];
            match kind {
                Kind::Folder => {
                    ensure!(!source.has_folder(), "同名资料只能声明一个目录");
                    source.folder = PathBuf::from(value.trim_matches('"'));
                }
                Kind::GitHub | Kind::GitLab => {
                    ensure!(
                        source.issues.provider == Provider::Disabled,
                        "同名资料只能声明一个 Issue 仓库"
                    );
                    let (provider, origin, repository) = if matches!(kind, Kind::GitHub) {
                        (Provider::GitHub, "", value)
                    } else {
                        let (origin, repository) = value
                            .split_once('|')
                            .context("GitLab 格式为 https://站点 | group/project")?;
                        (Provider::GitLab, origin.trim(), repository.trim())
                    };
                    let token = previous
                        .iter()
                        .find(|item| {
                            item.issues.provider == provider
                                && item.issues.origin == origin
                                && item.issues.repository == repository
                        })
                        .and_then(|item| item.issues.token.clone());
                    source.issues = IssueSettings {
                        provider,
                        origin: origin.to_owned(),
                        repository: repository.to_owned(),
                        token,
                    };
                }
            }
            source.validate()
        })();
        result.with_context(|| format!("助手指令第 {} 行的资料声明无效", line_number + 1))?;
    }
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_parsed_locally_and_removed_from_model_text() -> Result<()> {
        let text = "用中文回答\n目录 说明 = D:\\docs\nGitHub 说明 = example/guide\nGitLab 待办 = https://gitlab.example.org | group/repo";
        let parsed = sources(text, &[])?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].folder, PathBuf::from("D:\\docs"));
        assert_eq!(parsed[0].issues.provider, Provider::GitHub);
        assert_eq!(parsed[1].issues.repository, "group/repo");
        assert_eq!(model_text(text), "用中文回答");
        assert!(sources("目录 临时 = ../private", &[]).is_err());
        let old = Settings {
            instructions: "用中文回答".into(),
            sources: parsed,
            ..Default::default()
        };
        assert_eq!(sources(&editor_text(&old), &old.sources)?.len(), 2);
        Ok(())
    }
}
