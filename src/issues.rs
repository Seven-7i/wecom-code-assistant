use crate::config::{IssueSettings, Provider};
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Client, Method, RequestBuilder, Url};
use serde_json::{Value, json};
use std::time::Duration;

pub struct Issues {
    client: Client,
}

impl Issues {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(25))
                .user_agent("wecom-code-assistant")
                .build()?,
        })
    }

    fn request(
        &self,
        settings: &IssueSettings,
        method: Method,
        number: Option<u64>,
    ) -> Result<RequestBuilder> {
        settings.validate()?;
        ensure!(
            settings.provider != Provider::Disabled,
            "当前项目未启用 Issue"
        );
        let url = issue_url(settings, number)?;
        let token = settings
            .token
            .as_ref()
            .context("未配置访问令牌")?
            .decrypt()?;
        let request = self.client.request(method, url);
        Ok(match settings.provider {
            Provider::GitHub => request
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json"),
            Provider::GitLab => request.header("PRIVATE-TOKEN", token),
            Provider::Disabled => unreachable!(),
        })
    }

    pub async fn query(&self, settings: &IssueSettings, args: Value) -> Result<Value> {
        let number = args.get("number").and_then(Value::as_u64);
        let mut request = self.request(settings, Method::GET, number)?;
        let search = args
            .get("search")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if number.is_none() {
            let page = args
                .get("page")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 100);
            request = request.query(&[("per_page", "30"), ("page", &page.to_string())]);
            if settings.provider == Provider::GitLab {
                request = request.query(&[("search", search)]);
            }
            if settings.provider == Provider::GitHub {
                request = request.query(&[("state", "all")]);
            }
        }
        let response = read_response(request).await?;
        if let Some(array) = response.as_array() {
            let mut entries = Vec::new();
            let search = search.to_lowercase();
            for issue in array {
                if issue.get("pull_request").is_some() {
                    continue;
                }
                if settings.provider == Provider::GitHub
                    && !search.is_empty()
                    && !field(issue, "title").to_lowercase().contains(&search)
                    && !field(issue, "body").to_lowercase().contains(&search)
                {
                    continue;
                }
                entries.push(summary(issue, false));
            }
            Ok(json!(entries))
        } else {
            ensure!(
                response.get("pull_request").is_none(),
                "这个编号指向 Pull Request"
            );
            Ok(summary(&response, true))
        }
    }

    pub async fn create(
        &self,
        settings: &IssueSettings,
        title: &str,
        description: &str,
    ) -> Result<String> {
        ensure!(
            settings.provider != Provider::Disabled,
            "当前项目未启用 Issue"
        );
        ensure!(settings.allow_create, "该项目仅允许查询 Issue");
        ensure!(
            !title.is_empty()
                && title.chars().count() <= 200
                && description.chars().count() <= 12_000,
            "Issue 标题或正文长度无效"
        );
        let body = match settings.provider {
            Provider::GitHub => json!({ "title": title, "body": description }),
            Provider::GitLab => json!({ "title": title, "description": description }),
            Provider::Disabled => unreachable!(),
        };
        let request = self.request(settings, Method::POST, None)?.json(&body);
        let issue = read_response(request)
            .await
            .context("建单结果未确认。请先查询仓库，再决定是否重新发送")?;
        let link = field(
            &issue,
            if settings.provider == Provider::GitHub {
                "html_url"
            } else {
                "web_url"
            },
        );
        ensure!(!link.is_empty(), "建单结果未确认，请先查询仓库");
        Ok(link.to_owned())
    }
}

fn issue_url(settings: &IssueSettings, number: Option<u64>) -> Result<Url> {
    let mut url = match settings.provider {
        Provider::GitHub => Url::parse("https://api.github.com/")?,
        Provider::GitLab => settings.gitlab_api()?,
        Provider::Disabled => return Err(anyhow!("未启用 Issue")),
    };
    let mut path = url
        .path_segments_mut()
        .map_err(|_| anyhow!("Issue 接口地址无效"))?;
    path.pop_if_empty();
    match settings.provider {
        Provider::GitHub => {
            path.push("repos").extend(settings.repository.split('/'));
        }
        Provider::GitLab => {
            path.push("projects").push(&settings.repository);
        }
        Provider::Disabled => unreachable!(),
    }
    path.push("issues");
    if let Some(number) = number {
        path.push(&number.to_string());
    }
    drop(path);
    Ok(url)
}

async fn read_response(request: RequestBuilder) -> Result<Value> {
    let mut response = request
        .send()
        .await
        .map_err(|_| anyhow!("无法连接 Issue 服务，请检查网络和仓库设置"))?;
    ensure!(
        response.status().is_success(),
        "Issue 服务返回 HTTP {}，请核对仓库地址和令牌权限",
        response.status().as_u16()
    );
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Issue 响应中断"))?
    {
        ensure!(body.len() + chunk.len() <= 2_000_000, "Issue 服务响应过大");
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).context("Issue 服务返回格式无效")
}

fn summary(issue: &Value, detail: bool) -> Value {
    let mut entry = json!({
        "number": issue.get("number").or(issue.get("iid")),
        "title": field(issue, "title").chars().take(240).collect::<String>(),
        "state": field(issue, "state"),
        "url": issue.get("html_url").or(issue.get("web_url")),
    });
    if detail {
        let text = issue
            .get("body")
            .or(issue.get("description"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        entry["description"] = json!(text.chars().take(4000).collect::<String>());
    }
    entry
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_address_only_configured_repository() -> Result<()> {
        let mut settings = IssueSettings {
            provider: Provider::GitHub,
            repository: "example/sample".into(),
            ..Default::default()
        };
        assert_eq!(
            issue_url(&settings, Some(42))?.as_str(),
            "https://api.github.com/repos/example/sample/issues/42"
        );
        settings.provider = Provider::GitLab;
        settings.origin = "https://gitlab.example.org/service/".into();
        settings.repository = "example/group/sample".into();
        assert_eq!(
            issue_url(&settings, None)?.as_str(),
            "https://gitlab.example.org/service/api/v4/projects/example%2Fgroup%2Fsample/issues"
        );
        settings.origin = "http://gitlab.example.org".into();
        assert!(issue_url(&settings, None).is_err());
        Ok(())
    }
}
