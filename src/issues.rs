use crate::config::{IssueSettings, Provider};
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Client, RequestBuilder, Response, Url};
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

    fn request(&self, settings: &IssueSettings, number: Option<u64>) -> Result<RequestBuilder> {
        self.api_request(settings, number, reqwest::Method::GET)
    }

    fn api_request(&self, settings: &IssueSettings, number: Option<u64>, method: reqwest::Method) -> Result<RequestBuilder> {
        settings.validate()?;
        ensure!(
            settings.provider != Provider::Disabled,
            "当前项目未启用 Issue"
        );
        let url = issue_url(settings, number)?;
        let mut request = self.client.request(method, url);
        if settings.provider == Provider::GitHub {
            request = request.header("Accept", "application/vnd.github+json");
        }
        if let Some(token) = &settings.token {
            let token = token.decrypt()?;
            request = if settings.provider == Provider::GitHub {
                request.bearer_auth(token)
            } else {
                request.header("PRIVATE-TOKEN", token)
            };
        }
        Ok(request)
    }

    pub async fn publish(&self, settings: &IssueSettings, number: Option<u64>, title: &str, body: &str) -> Result<Value> {
        let body_key = if settings.provider == Provider::GitHub { "body" } else { "description" };
        let payload = json!({"title":title, (body_key):body});
        let method = match (number, settings.provider) {
            (None, _) => reqwest::Method::POST,
            (Some(_), Provider::GitHub) => reqwest::Method::PATCH,
            _ => reqwest::Method::PUT,
        };
        if let Some(id) = number {
            self.query(settings, json!({"number":id})).await?;
        }
        let builder = self.api_request(settings, number, method.clone())?;
        let response = if settings.token.is_some() {
            read_response(builder.json(&payload).send().await?).await?
        } else {
            authenticated_api(settings, &issue_url(settings, number)?, &method, Some(&payload)).await?
        };
        Ok(summary(&response, false))
    }

    pub async fn query(&self, settings: &IssueSettings, args: Value) -> Result<Value> {
        let number = args.get("number").and_then(Value::as_u64);
        let mut request = self.request(settings, number)?;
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
        let request = request.build()?;
        let url = request.url().clone();
        let response = self
            .client
            .execute(request)
            .await
            .map_err(|_| anyhow!("无法连接 Issue 服务，请检查网络和仓库设置"))?;
        let response =
            if settings.token.is_none() && matches!(response.status().as_u16(), 401 | 403 | 404) {
                authenticated_api(settings, &url, &reqwest::Method::GET, None).await?
            } else {
                read_response(response).await?
            };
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

async fn authenticated_api(settings: &IssueSettings, url: &Url, method: &reqwest::Method, payload: Option<&Value>) -> Result<Value> {
    let (exe, hostname, path) = match settings.provider {
        Provider::GitHub => (
            "gh.exe",
            "github.com".to_owned(),
            url.path().trim_start_matches('/').to_owned(),
        ),
        Provider::GitLab => {
            let api = settings.gitlab_api()?;
            let path = url
                .path()
                .strip_prefix(api.path())
                .context("GitLab Issue 接口路径无效")?
                .trim_start_matches('/');
            let hostname = api.host_str().context("GitLab 缺少主机名")?;
            (
                "glab.exe",
                api.port()
                    .map_or_else(|| hostname.to_owned(), |port| format!("{hostname}:{port}")),
                path.to_owned(),
            )
        }
        Provider::Disabled => return Err(anyhow!("当前资料没有启用 Issue 查询")),
    };
    let route = url
        .query()
        .map_or(path.clone(), |query| format!("{path}?{query}"));
    let mut command = tokio::process::Command::new(exe);
    command
        .args(["api", "--hostname", &hostname, "--method", method.as_str(), &route])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000);
    if payload.is_some() {
        command.args(["--input", "-"]).stdin(std::process::Stdio::piped());
    }
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let mut child = command.spawn()?;
        if let Some(data) = payload {
            use tokio::io::AsyncWriteExt;
            let mut pipe = child.stdin.take().context("找不到 Issue 请求输入管道")?;
            pipe.write_all(&serde_json::to_vec(data)?).await?;
        }
        Ok::<_, anyhow::Error>(child.wait_with_output().await?)
    })
        .await?
        .with_context(|| format!("无法调用本机 {exe} 访问 Issue"))?;
    ensure!(
        result.status.success(),
        "Issue 请求失败，请核对仓库名称和本机 {exe} 的登录权限"
    );
    ensure!(result.stdout.len() <= 2_000_000, "Issue 服务响应过大");
    serde_json::from_slice(&result.stdout).context("Issue 服务返回格式无效")
}

async fn read_response(mut response: Response) -> Result<Value> {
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
