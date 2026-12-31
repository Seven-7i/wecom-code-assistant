use crate::{assistant, attachments, chat, config::Settings};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use sysinfo::{Process, System};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::broadcast,
    time::timeout,
};

const NO_WINDOW: u32 = 0x0800_0000;
const RPC_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub default_effort: Option<String>,
    pub efforts: Vec<String>,
}

impl Model {
    fn from_catalog(entry: &Value) -> Option<Self> {
        let id = entry["model"]
            .as_str()
            .or_else(|| entry["id"].as_str())
            .filter(|id| !id.is_empty())?;
        let name = entry["displayName"]
            .as_str()
            .filter(|name| !name.is_empty())
            .unwrap_or(id);
        let efforts = entry["supportedReasoningEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["reasoningEffort"].as_str())
            .filter(|effort| !effort.is_empty())
            .map(str::to_owned)
            .collect();
        Some(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            is_default: entry["isDefault"].as_bool().unwrap_or(false),
            default_effort: entry["defaultReasoningEffort"].as_str().map(str::to_owned),
            efforts,
        })
    }
}

pub struct Codex {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    deferred: VecDeque<Value>,
    loaded: BTreeSet<String>,
}

pub struct NativeTurn<'a> {
    pub cwd: &'a Path,
    pub review: chat::Review<'a>,
    pub next_directory: Option<PathBuf>,
}

impl Codex {
    pub fn runtime_ready(settings: &Settings) -> bool {
        runtime_path(&settings.codex_exe).is_ok()
    }
    pub async fn start(settings: &Settings, directory: &Path) -> Result<Self> {
        let home = settings.home()?;
        let executable = runtime_path(&settings.codex_exe)?;
        let mut command = Command::new(&executable);
        command
            .args(["app-server", "--stdio"])
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW)
            .kill_on_drop(true);
        command.env("CODEX_HOME", &home);
        if !settings.model_provider.is_empty() {
            command
                .arg("-c")
                .arg(format!("model_provider={}", json!(settings.model_provider)));
        }
        if !settings.codex_model.trim().is_empty() {
            command
                .arg("-c")
                .arg(format!("model={}", json!(settings.codex_model.trim())));
        }
        if !settings.reasoning_effort.trim().is_empty() {
            command.arg("-c").arg(format!(
                "model_reasoning_effort={}",
                json!(settings.reasoning_effort.trim())
            ));
        }
        let mut child = command.spawn().context("无法启动 Codex App Server")?;
        let input = child.stdin.take().context("找不到 Codex 输入管道")?;
        let output = BufReader::new(child.stdout.take().context("找不到 Codex 输出管道")?).lines();
        let mut codex = Self {
            child,
            input,
            output,
            next_id: 0,
            deferred: VecDeque::new(),
            loaded: BTreeSet::new(),
        };
        codex.request("initialize", json!({
            "clientInfo": { "name": "wecom_code_assistant", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "experimentalApi": true, "requiredHumanApproval": true },
        })).await.context("Codex App Server 初始化失败")?;
        codex
            .send(json!({ "method": "initialized", "params": {} }))
            .await?;
        let account = codex
            .request("account/read", json!({ "refreshToken": false }))
            .await?;
        ensure!(
            account
                .get("account")
                .is_some_and(|account| !account.is_null()),
            "Codex 尚未登录，请先在 Codex 中登录"
        );
        Ok(codex)
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        self.input
            .write_all(&line)
            .await
            .context("Codex 进程已经关闭")?;
        Ok(())
    }

    async fn next(&mut self) -> Result<Value> {
        let line = self
            .output
            .next_line()
            .await?
            .context("Codex 进程已经退出")?;
        serde_json::from_str(&line).context("Codex 返回的消息格式无效")
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({ "id": id, "method": method, "params": params }))
            .await?;
        timeout(RPC_TIMEOUT, async {
            loop {
                let message = self.next().await?;
                if message.get("id").and_then(Value::as_u64) == Some(id)
                    && message.get("method").is_none()
                {
                    ensure!(
                        message.get("error").is_none(),
                        "Codex 请求失败（{}）",
                        method
                    );
                    return message.get("result").cloned().context("Codex 响应缺少结果");
                }
                if message.get("method").is_some() {
                    ensure!(self.deferred.len() < 512, "Codex 通知积压过多");
                    self.deferred.push_back(message);
                }
            }
        })
        .await
        .with_context(|| format!("Codex 请求超时（{method}）"))?
    }

    pub async fn thread(
        &mut self,
        directory: &Path,
        source_settings: &Settings,
        previous: Option<&str>,
    ) -> Result<String> {
        // The desktop runtime can exit while the bot's WebSocket stays connected.
        // Recover before using cached threads and before submitting a user turn.
        if self.child.try_wait()?.is_some() {
            *self = Self::start(source_settings, directory)
                .await
                .context("Codex 已退出，重新启动失败")?;
        }
        if let Some(id) = previous.filter(|id| self.loaded.contains(*id)) {
            return Ok(id.to_owned());
        }
        let mut settings = json!({
            "cwd": directory,
            "developerInstructions": assistant::instructions(source_settings),
        });
        if !source_settings.codex_model.trim().is_empty() {
            settings["model"] = json!(source_settings.codex_model.trim());
        }
        if let Some(id) = previous {
            settings["threadId"] = json!(id);
            if self
                .request("thread/resume", settings.clone())
                .await
                .is_ok()
            {
                self.loaded.insert(id.to_owned());
                return Ok(id.to_owned());
            }
            settings.as_object_mut().unwrap().remove("threadId");
        }
        settings["dynamicTools"] = json!(assistant::tools(source_settings));
        let result = self.request("thread/start", settings).await?;
        let id = result
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .context("Codex 未返回会话编号")?
            .to_owned();
        self.loaded.insert(id.clone());
        Ok(id)
    }

    pub async fn available_models(&mut self) -> Result<Vec<Model>> {
        let mut models: Vec<Model> = Vec::new();
        let mut cursor = None::<String>;
        for _ in 0..8 {
            let result = self
                .request(
                    "model/list",
                    json!({ "cursor": cursor, "limit": 50, "includeHidden": false }),
                )
                .await?;
            let data = result["data"]
                .as_array()
                .context("本机 Codex 返回的模型列表格式无效")?;
            for model in data.iter().filter_map(Model::from_catalog) {
                if !models.iter().any(|previous| previous.id == model.id) {
                    models.push(model);
                }
            }
            let next = result["nextCursor"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if next.is_none() || next == cursor || models.len() >= 200 {
                break;
            }
            cursor = next;
        }
        Ok(models)
    }

    pub async fn answer(
        &mut self,
        thread: &str,
        text: &str,
        settings: &Settings,
        archive: Option<&Arc<Vec<u8>>>,
        stop: &mut broadcast::Receiver<()>,
        native: Option<&mut NativeTurn<'_>>,
    ) -> Result<String> {
        let mut params = json!({
            "threadId": thread,
            "input": [{ "type": "text", "text": text }],
        });
        if let Some(turn) = native.as_ref() {
            params["cwd"] = json!(turn.cwd);
        }
        if !settings.reasoning_effort.trim().is_empty() {
            params["effort"] = json!(settings.reasoning_effort.trim());
        }
        let result = self.request("turn/start", params).await?;
        let turn = result
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .context("Codex 未返回任务编号")?;
        let result = tokio::select! {
            result = timeout(Duration::from_secs(900), self.read_turn(thread, turn, settings, archive, native)) => {
                result.context("任务超过 15 分钟，已请求中止").and_then(|result| result)
            }
            _ = stop.recv() => Err(anyhow!("任务已请求停止")),
        };
        if result.is_err() {
            self.loaded.remove(thread);
            let _ = timeout(
                Duration::from_secs(3),
                self.request(
                    "turn/interrupt",
                    json!({ "threadId": thread, "turnId": turn }),
                ),
            )
            .await;
        }
        result
    }

    async fn read_turn(
        &mut self,
        thread: &str,
        turn: &str,
        settings: &Settings,
        archive: Option<&Arc<Vec<u8>>>,
        mut native: Option<&mut NativeTurn<'_>>,
    ) -> Result<String> {
        let mut deltas = String::new();
        let mut last_text = None;
        let mut question = None;
        let mut patches = std::collections::BTreeMap::<String, Value>::new();
        loop {
            let message = match self.deferred.pop_front() {
                Some(message) => message,
                None => self.next().await?,
            };
            let method = message
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let params = &message["params"];
            let same_turn = params["threadId"].as_str().or_else(|| params["conversationId"].as_str()) == Some(thread)
                && params
                    .get("turnId")
                    .or_else(|| params.pointer("/turn/id"))
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == turn);
            if let Some(id) = message.get("id").filter(|_| !method.is_empty()) {
                if same_turn && let Some(chat) = native.as_ref()
                    && let Some(prompt) = crate::approvals::NativeApproval::from_request(method, params, &patches)
                {
                    let result = chat.review.approvals.decide(chat.review.scope, prompt, chat.review.progress).await;
                    self.send(json!({"id":id,"result":result})).await?;
                    continue;
                }
                if same_turn && native.is_some() && method == "item/tool/requestUserInput" {
                    let questions = params["questions"].as_array().into_iter().flatten()
                        .filter(|q| q["isSecret"] != true)
                        .filter_map(|q| {
                            let mut text = q["question"].as_str()?.to_string();
                            for label in q["options"].as_array().into_iter().flatten()
                                .filter_map(|o| o["label"].as_str()) {
                                text.push_str(&format!("\n· {label}"));
                            }
                            Some(text)
                        }).collect::<Vec<_>>();
                    if !questions.is_empty() { question = Some(questions.join("\n\n")); }
                    self.send(json!({"id":id,"result":{"answers":{}}})).await?;
                    continue;
                }
                if method != "item/tool/call" || !same_turn {
                    self.send(
                        json!({ "id": id, "error": { "code": -32601, "message": "该操作不可用" } }),
                    )
                    .await?;
                    continue;
                }
                let name = params["tool"].as_str().unwrap_or_default();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let result = if question.is_some() {
                    Err(anyhow!("等待用户下一条企微回复，请结束这一轮"))
                } else if name == "select_workspace" && let Some(chat) = native.as_mut() {
                    chat::workspace(settings, args["project"].as_str().unwrap_or("")).map(|dir| {
                        if chat.cwd.canonicalize().ok().as_ref() == Some(&dir) {
                            json!("当前已在这个项目，可以继续操作。")
                        } else {
                            chat.next_directory = Some(dir);
                            json!("已选定项目。立即结束本轮，让宿主在新目录继续这次请求。")
                        }
                    })
                } else if name == "zip_read_text" {
                    attachments::read_requested_member(archive, &args).await
                } else {
                    Err(anyhow!("当前会话没有注册这个企微工具"))
                };
                let (success, text) = assistant::tool_result(result);
                self.send(json!({ "id": id, "result": { "success": success, "contentItems": [{ "type": "inputText", "text": text }] } })).await?;
                if name == "select_workspace" && native.as_ref().is_some_and(|n| n.next_directory.is_some()) {
                    let interrupted = self.request("turn/interrupt", json!({"threadId":thread, "turnId":turn})).await;
                    if !self.deferred.iter().any(|message| {
                        message["method"] == "turn/completed" && message["params"]["threadId"] == thread
                            && message["params"]["turn"]["id"] == turn
                    }) {
                        interrupted?;
                    }
                }
                continue;
            }
            if !same_turn {
                continue;
            }
            match method {
                "item/started" if params["item"]["type"] == "fileChange" => {
                    if let Some(id) = params["item"]["id"].as_str() {
                        patches.insert(id.to_owned(), params["item"]["changes"].clone());
                    }
                }
                "item/fileChange/patchUpdated" => {
                    if let Some(id) = params["itemId"].as_str() {
                        patches.insert(id.to_owned(), params["changes"].clone());
                    }
                }
                "item/agentMessage/delta" => {
                    if deltas.len() < 60_000 {
                        deltas.push_str(params["delta"].as_str().unwrap_or_default());
                    }
                }
                "item/completed"
                    if params.pointer("/item/type").and_then(Value::as_str)
                        == Some("agentMessage") =>
                {
                    last_text = params
                        .pointer("/item/text")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "turn/completed" => {
                    if native.as_ref().is_some_and(|n| n.next_directory.is_some())
                        && matches!(params.pointer("/turn/status").and_then(Value::as_str), Some("interrupted" | "completed")) {
                        return Ok(String::new());
                    }
                    if params.pointer("/turn/status").and_then(Value::as_str) == Some("interrupted") {
                        return Ok("本次任务已停止。".into());
                    }
                    ensure!(
                        params.pointer("/turn/status").and_then(Value::as_str) == Some("completed"),
                        "Codex 未能完成任务，请重试"
                    );
                    if let Some(question) = question { return Ok(question); }
                    let answer = last_text.filter(|text| !text.is_empty()).unwrap_or(deltas);
                    return Ok(if answer.is_empty() {
                        "任务已完成，未返回文本。".to_owned()
                    } else {
                        answer
                    });
                }
                _ => {}
            }
        }
    }
}

fn runtime_path(configured: &Path) -> Result<PathBuf> {
    if !configured.as_os_str().is_empty() {
        ensure!(
            configured.is_absolute()
                && configured.is_file()
                && configured
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "请指定有效的 codex.exe 完整路径"
        );
        return Ok(configured.to_owned());
    }
    let local = env::var_os("LOCALAPPDATA").context("找不到 Codex 桌面运行时")?;
    let bin = PathBuf::from(local)
        .join("OpenAI")
        .join("Codex")
        .join("bin");
    let system = System::new_all();
    let runtime = system
        .processes()
        .values()
        .filter(|process| {
            process.exe().is_some_and(|path| {
                path.starts_with(&bin)
                    && path
                        .file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"))
            }) && std::iter::successors(process.parent(), |pid| {
                system.process(*pid).and_then(Process::parent)
            })
            .take(32)
            .any(|pid| {
                system
                    .process(pid)
                    .and_then(Process::exe)
                    .is_some_and(desktop_app)
            })
        })
        .max_by_key(|process| process.start_time())
        .and_then(Process::exe);
    runtime
        .map(Path::to_owned)
        .context("未找到正在运行的 Codex。请先打开桌面端，或在设置中选择 codex.exe")
}

fn desktop_app(executable: &Path) -> bool {
    executable.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("codex.exe") || name.eq_ignore_ascii_case("chatgpt.exe")
    }) && executable.components().any(|part| {
        part.as_os_str()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("openai.codex_")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires a signed-in local Codex runtime and model access"]
    async fn answer_recovers_after_local_app_server_exits() -> Result<()> {
        let data = crate::config::data_dir()?;
        let mut settings: Settings = crate::config::read_json(&data.join("config.json"))?;
        settings.instructions.clear();
        settings.sources.clear();
        let directory = tempfile::tempdir()?;
        let mut codex = Codex::start(&settings, directory.path()).await?;
        let previous = codex.thread(directory.path(), &settings, None).await?;
        codex.child.kill().await?;
        let thread = codex
            .thread(directory.path(), &settings, Some(&previous))
            .await?;
        let (_cancel, mut stop) = broadcast::channel(1);
        let answer = codex
            .answer(
                &thread,
                "Reply with just WECOM_OK.",
                &settings,
                None,
                &mut stop,
                None,
            )
            .await?;
        assert!(
            answer.contains("WECOM_OK"),
            "missing test response after restarting Codex"
        );
        Ok(())
    }
}
