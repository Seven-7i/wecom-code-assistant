use crate::{
    attachments::{self, Attachment, RemoteFile},
    chat,
    approvals::{Approvals, ChatRequest},
    codex::{Codex, NativeTurn},
    config::{self, Provider, Settings},
};
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc as sync,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot, watch},
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, connect_async, tungstenite::Message};

const WECOM_URL: &str = "wss://openws.work.weixin.qq.com";

pub enum Event {
    Status(String),
    ReplyWarning(String),
    Pairing(String),
    Finished(Option<String>),
}

pub struct Control {
    stop: Option<oneshot::Sender<()>>,
}

impl Control {
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Identity {
    bot_id: String,
    owner: String,
    recent: VecDeque<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    bot_id: String,
    owner: String,
    threads: BTreeMap<String, String>,
    codex_workspace: Option<PathBuf>,
    #[serde(skip)]
    attachment: Option<CurrentAttachment>,
}

#[derive(Serialize)]
enum CurrentAttachment {
    Ready(Attachment),
    Unavailable,
}

impl Session {
    fn archive(&self) -> Option<&Arc<Vec<u8>>> {
        match &self.attachment {
            Some(CurrentAttachment::Ready(file)) => file.archive(),
            _ => None,
        }
    }

    fn conversation_key(&self, legacy: &str) -> String {
        // App Server attaches tool definitions at thread creation, not on resume.
        let current = format!("{legacy}:zip-read");
        if self.archive().is_none() && self.threads.contains_key(legacy) && !self.threads.contains_key(&current) {
            legacy.to_owned()
        } else {
            current
        }
    }

    fn question(&self, text: &str) -> String {
        match &self.attachment {
            Some(file) => format!("本次私聊最近一次上传的附件数据：{}\n用户的问题：{}", json!(file), text),
            None => text.to_owned(),
        }
    }

    async fn receive_file(&mut self, file: &RemoteFile, client: &reqwest::Client) -> Result<String> {
        self.attachment = Some(CurrentAttachment::Unavailable);
        let file = file.read(client).await?;
        let receipt = file.receipt();
        self.attachment = Some(CurrentAttachment::Ready(file));
        Ok(receipt)
    }
}

enum Incoming {
    Text(String),
    File(RemoteFile),
}

struct Job {
    connection: u64,
    req_id: String,
    stream_id: String,
    sender: String,
    message: Incoming,
}

struct Reply {
    connection: u64,
    frame: Value,
}

struct PendingAck {
    deadline: tokio::time::Instant,
    next: Option<Value>,
}

pub fn start(
    settings: Settings,
    directory: PathBuf,
    events: sync::Sender<Event>,
) -> Result<Control> {
    settings.validate_start()?;
    let (stop, requested) = oneshot::channel();
    thread::Builder::new()
        .name("wecom-service".to_owned())
        .spawn(move || {
            let run = || -> Result<()> {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?;
                let result = runtime.block_on(async {
                    tokio::select! {
                        result = service(settings, &directory, &events) => result,
                        _ = requested => Ok(()),
                    }
                });
                runtime.shutdown_timeout(Duration::from_secs(2));
                result
            };
            let _ = events.send(Event::Finished(
                run().err().map(|error| format!("{error:#}")),
            ));
        })?;
    Ok(Control { stop: Some(stop) })
}

async fn service(settings: Settings, directory: &Path, events: &sync::Sender<Event>) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let _ = events.send(Event::Status("正在启动 Codex".into()));
    let workspace = chat_directory(directory)?;
    let codex = Codex::start(&settings, &workspace).await?;
    let secret = settings
        .bot_secret
        .as_ref()
        .context("缺少企微 Secret")?
        .decrypt()?;
    let identity_path = directory.join("binding.json");
    let mut identity: Identity = config::read_json(&identity_path)?;
    if identity.bot_id != settings.bot_id {
        identity = Identity {
            bot_id: settings.bot_id.clone(),
            ..Default::default()
        };
    }
    let mut pairing = if identity.owner.is_empty() {
        Some(pairing_code(events))
    } else {
        let _ = events.send(Event::Pairing(String::new()));
        None
    };
    let (jobs, incoming) = mpsc::channel(4);
    let (outgoing, mut replies) = mpsc::channel(16);
    let (cancel, _) = broadcast::channel(1);
    let active = Arc::new(AtomicBool::new(false));
    let approvals = Approvals::default();
    let mut endpoint = Endpoint {
        approvals: &approvals,
        settings: &settings,
        secret: &secret,
        identity: &mut identity,
        identity_path: &identity_path,
        pairing: &mut pairing,
        events,
        jobs: &jobs,
        cancel: &cancel,
        active: &active,
    };
    let worker = Worker {
        approvals: &approvals,
        settings: settings.clone(),
        directory,
        codex: Some(codex),
        files: attachments::client()?,
        outgoing,
        cancel: &cancel,
        active: &active,
    };
    tokio::select! {
        result = endpoint.run(&mut replies) => result,
        result = worker.run(incoming) => result,
    }
}

fn pairing_code(events: &sync::Sender<Event>) -> (String, Instant) {
    let value = uuid::Uuid::new_v4().simple().to_string()[..10].to_owned();
    let _ = events.send(Event::Pairing(value.clone()));
    (value, Instant::now())
}

struct Endpoint<'a> {
    approvals: &'a Approvals,
    settings: &'a Settings,
    secret: &'a str,
    identity: &'a mut Identity,
    identity_path: &'a Path,
    pairing: &'a mut Option<(String, Instant)>,
    events: &'a sync::Sender<Event>,
    jobs: &'a mpsc::Sender<Job>,
    cancel: &'a broadcast::Sender<()>,
    active: &'a AtomicBool,
}

impl Endpoint<'_> {
    async fn run(&mut self, replies: &mut mpsc::Receiver<Reply>) -> Result<()> {
        let mut delay = Duration::from_secs(1);
        for connection in 1.. {
            let label = if connection == 1 {
                "正在连接企业微信"
            } else {
                "企微连接中断，正在重连"
            };
            let _ = self.events.send(Event::Status(label.into()));
            if let Ok(Ok((mut socket, _))) =
                timeout(Duration::from_secs(15), connect_async(WECOM_URL)).await
            {
                let result = self.connected(connection, &mut socket, replies).await?;
                if result == Disconnect::Conflict {
                    bail!("同一个企微 Bot 已被另一个服务连接，请先停止另一实例");
                }
                if result == Disconnect::Rejected {
                    bail!("企微拒绝认证，请核对 Bot ID 和 Secret");
                }
                if result == Disconnect::Retry {
                    delay = Duration::from_secs(1);
                }
            }
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(30));
        }
        Ok(())
    }

    async fn connected<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: u64,
        socket: &mut WebSocketStream<S>,
        replies: &mut mpsc::Receiver<Reply>,
    ) -> Result<Disconnect> {
        let subscribe = format!("aibot_subscribe_{}", uuid::Uuid::new_v4().simple());
        let body = json!({ "bot_id": self.settings.bot_id, "secret": self.secret });
        if !send(socket, frame("aibot_subscribe", &subscribe, body)).await {
            return Ok(Disconnect::BeforeAuth);
        }
        let auth = timeout(Duration::from_secs(12), async {
            while let Some(message) = socket.next().await {
                let Ok(message) = message else {
                    break;
                };
                if let Some(value) = text_frame(message) {
                    if req_id(&value) == Some(&subscribe) {
                        return Some(value["errcode"].as_i64() == Some(0));
                    }
                }
            }
            None
        })
        .await;
        match auth {
            Ok(Some(true)) => {
                let _ = self.events.send(Event::Status("企微已连接".into()));
            }
            Ok(Some(false)) => return Ok(Disconnect::Rejected),
            _ => return Ok(Disconnect::BeforeAuth),
        }
        let mut heartbeat = interval(Duration::from_secs(25));
        heartbeat.tick().await;
        let mut pending_ping = None;
        let mut acks = BTreeMap::<String, PendingAck>::new();
        loop {
            let next_ack_timeout = async {
                let Some((id, ack)) = acks.iter().min_by_key(|(_, ack)| ack.deadline) else {
                    return std::future::pending().await;
                };
                tokio::time::sleep_until(ack.deadline).await;
                id.clone()
            };
            let response = tokio::select! {
                _ = heartbeat.tick() => {
                    if pending_ping.is_some() { break; }
                    let id = format!("ping_{}", uuid::Uuid::new_v4().simple());
                    if !send(socket, frame("ping", &id, Value::Null)).await { break; }
                    pending_ping = Some(id);
                    if self.pairing.as_ref().is_some_and(|(_, start)| start.elapsed() > Duration::from_secs(900)) {
                        *self.pairing = Some(pairing_code(self.events));
                    }
                    continue;
                }
                reply = replies.recv() => {
                    let Some(reply) = reply else { bail!("企微任务服务已退出"); };
                    if reply.connection != connection { continue; }
                    Some(reply.frame)
                }
                id = next_ack_timeout => {
                    let _ = self.events.send(Event::ReplyWarning("企微回复回执超时，无法确认送达。".into()));
                    acks.remove(&id).and_then(|ack| ack.next)
                }
                message = socket.next() => {
                    let Some(Ok(message)) = message else { break; };
                    if message.is_close() { break; }
                    if let Message::Ping(payload) = message {
                        if socket.send(Message::Pong(payload)).await.is_err() { break; }
                        continue;
                    }
                    let Some(value) = text_frame(message) else { continue; };
                    if pending_ping.as_deref().is_some_and(|id| req_id(&value) == Some(id)) && value["errcode"].as_i64() == Some(0) {
                        pending_ping = None;
                    }
                    if value.pointer("/body/event/eventtype").and_then(Value::as_str) == Some("disconnected_event") {
                        return Ok(Disconnect::Conflict);
                    }
                    if value["cmd"].as_str() == Some("aibot_msg_callback") {
                        self.accept(&value, connection)?
                    } else if let (Some(id), Some(code)) = (req_id(&value), value["errcode"].as_i64()) {
                        let Some(ack) = acks.remove(id) else { continue; };
                        if code != 0 {
                            let _ = self.events.send(Event::ReplyWarning(format!("企微拒收回复（错误码 {code}）。")));
                        }
                        ack.next
                    } else {
                        None
                    }
                }
            };
            if let Some(frame) = response {
                let id = req_id(&frame).context("企微回复缺少请求编号")?.to_owned();
                if let Some(ack) = acks.get_mut(&id) {
                    // Stream updates replace the full text. Keep the newest update while awaiting the ACK.
                    ack.next = Some(frame);
                } else {
                    if !send(socket, frame).await {
                        break;
                    }
                    acks.insert(
                        id,
                        PendingAck {
                            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                            next: None,
                        },
                    );
                }
            }
        }
        self.approvals.cancel();
        let _ = self.cancel.send(());
        Ok(Disconnect::Retry)
    }

    fn accept(&mut self, value: &Value, connection: u64) -> Result<Option<Value>> {
        let body = &value["body"];
        if body["chattype"].as_str() != Some("single") {
            return Ok(None);
        }
        let (Some(req_id), Some(message_id), Some(sender)) = (
            req_id(value),
            body["msgid"].as_str(),
            body.pointer("/from/userid").and_then(Value::as_str),
        ) else {
            return Ok(None);
        };
        if self.identity.recent.iter().any(|id| id == message_id) {
            return Ok(None);
        }
        let text = body.pointer("/text/content").and_then(Value::as_str).unwrap_or("").trim();
        let message = match body["msgtype"].as_str() {
            Some("text") if !text.is_empty() => Incoming::Text(text.to_owned()),
            Some("file") if self.identity.owner == sender && !sender.is_empty() =>
                Incoming::File(serde_json::from_value(body["file"].clone()).unwrap_or_default()),
            _ => return Ok(None),
        };
        let job = Job {
            connection,
            req_id: req_id.to_owned(),
            stream_id: uuid::Uuid::new_v4().simple().to_string(),
            sender: sender.to_owned(),
            message,
        };
        if self.identity.owner.is_empty() {
            let valid = self.pairing.as_ref().is_some_and(|(code, started)| {
                started.elapsed() <= Duration::from_secs(900)
                    && text
                        .strip_prefix("/绑定 ")
                        .is_some_and(|value| value.trim() == code)
            });
            if !valid {
                return Ok(None);
            }
            self.identity.owner = sender.to_owned();
            config::write_json(self.identity_path, self.identity)?;
            *self.pairing = None;
            let _ = self.events.send(Event::Pairing(String::new()));
            return Ok(Some(job.reply(true, "已绑定。发送 /帮助 查看可用命令。")));
        }
        if self.identity.owner != sender {
            return Ok(None);
        }
        self.identity.recent.push_back(message_id.to_owned());
        while self.identity.recent.len() > 2000 {
            self.identity.recent.pop_front();
        }
        // Persist the callback before a write can be attempted; reconnects never retry it.
        config::write_json(self.identity_path, self.identity)?;
        if matches!(&job.message, Incoming::Text(_)) {
            let scope = ChatRequest { owner: sender, connection };
            if let Some(answer) = self.approvals.answer(scope, text) {
                return Ok(Some(job.reply(true, &answer)));
            }
        }
        if matches!(&job.message, Incoming::Text(command) if command == "/停止") {
            self.approvals.cancel();
            let stop = self.active.load(Ordering::Relaxed) && self.cancel.send(()).is_ok();
            return Ok(Some(job.reply(
                true,
                if stop {
                    "已请求停止当前问答。"
                } else {
                    "当前没有可停止的问答。"
                },
            )));
        }
        if matches!(&job.message, Incoming::Text(text) if text.chars().count() > 12_000) {
            return Ok(Some(job.reply(true, "消息过长，请拆成几条发送。")));
        }
        let pending = job.reply(false, "已收到，正在处理…");
        match self.jobs.try_send(job) {
            Ok(()) => Ok(Some(pending)),
            Err(mpsc::error::TrySendError::Full(job)) => {
                Ok(Some(job.reply(true, "已有多条消息排队，请稍后重发。")))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(anyhow!("企微任务服务已退出")),
        }
    }
}

#[derive(PartialEq)]
enum Disconnect {
    BeforeAuth,
    Retry,
    Rejected,
    Conflict,
}

impl Job {
    fn reply(&self, finish: bool, text: &str) -> Value {
        let mut end = text.len().min(16_000);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let content = if end < text.len() {
            format!("{}\n\n（回复较长，请就其中一部分继续追问。）", &text[..end])
        } else {
            text.to_owned()
        };
        frame(
            "aibot_respond_msg",
            &self.req_id,
            json!({ "msgtype": "stream", "stream": { "id": self.stream_id, "finish": finish, "content": content } }),
        )
    }
}

struct Worker<'a> {
    approvals: &'a Approvals,
    settings: Settings,
    directory: &'a Path,
    codex: Option<Codex>,
    files: reqwest::Client,
    outgoing: mpsc::Sender<Reply>,
    cancel: &'a broadcast::Sender<()>,
    active: &'a AtomicBool,
}

impl Worker<'_> {
    async fn run(mut self, mut incoming: mpsc::Receiver<Job>) -> Result<()> {
        let path = self.directory.join("sessions.json");
        let mut session: Session = config::read_json(&path)?;
        while let Some(job) = incoming.recv().await {
            if session.owner != job.sender || session.bot_id != self.settings.bot_id {
                session = Session {
                    owner: job.sender.clone(),
                    bot_id: self.settings.bot_id.clone(),
                    ..Default::default()
                };
            }
            let result = self.handle(&job, &mut session, &path).await
                .unwrap_or_else(|error| format!("处理失败：{error:#}"));
            let _ = self
                .outgoing
                .send(Reply {
                    connection: job.connection,
                    frame: job.reply(true, &result),
                })
                .await;
        }
        Ok(())
    }

    async fn handle(&mut self, job: &Job, session: &mut Session, path: &Path) -> Result<String> {
        let text = match &job.message {
            Incoming::Text(text) => text.as_str(),
            Incoming::File(file) => {
                let mut stop = self.cancel.subscribe();
                self.active.store(true, Ordering::Relaxed);
                let result = tokio::select! {
                    result = session.receive_file(file, &self.files) => result,
                    _ = stop.recv() => {
                        session.attachment = Some(CurrentAttachment::Unavailable);
                        Err(anyhow!("附件读取已停止"))
                    }
                };
                self.active.store(false, Ordering::Relaxed);
                return result;
            }
        };
        if matches!(text, "/帮助" | "帮助" | "/help") {
            return Ok("直接和本机 Codex 聊天即可。需要操作项目时可以说桌面端配置的项目名，目标不明确时会询问你。本机 Codex 需要审批时，我会在这里转发请求。按提示回复即可。\n/项目 查看已配置的项目\n/新会话 开始新对话\n/停止 停止当前任务".to_owned());
        }
        if matches!(text, "/资料" | "/项目") {
            let sources = &self.settings.sources;
            if sources.is_empty() {
                return Ok("还没有配置资料。可以直接聊天，也可以在电脑端添加资料。".to_owned());
            }
            let names = sources
                .iter()
                .map(|source| {
                    let access = match (
                        source.has_folder(),
                        source.issues.provider == Provider::Disabled,
                    ) {
                        (true, true) => "目录",
                        (true, false) => "目录和 Issue",
                        (false, _) => "Issue",
                    };
                    format!("{} · {access}", source.name)
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(format!("可以在一个问题中引用多项资料。\n{names}"));
        }
        let legacy_key = format!("{}:native-policy", session_key(&self.settings));
        if text == "/新会话" {
            session.codex_workspace = None;
            session.threads.remove(&legacy_key);
            session.threads.remove(&format!("{legacy_key}:zip-read"));
            session.attachment = None;
            config::write_json(path, session)?;
            return Ok("已开启新会话。".to_owned());
        }
        let mut stop = self.cancel.subscribe();
        self.active.store(true, Ordering::Relaxed);
        let question = session.question(text);
        let key = session.conversation_key(&legacy_key);
        let result = self.answer(job, &question, session, path, &key, &mut stop).await;
        self.active.store(false, Ordering::Relaxed);
        result
    }

    async fn answer(
        &mut self,
        job: &Job,
        question: &str,
        session: &mut Session,
        path: &Path,
        key: &str,
        stop: &mut broadcast::Receiver<()>,
    ) -> Result<String> {
        let general = chat_directory(self.directory)?;
        let mut cwd = session.codex_workspace.clone().filter(|dir| chat::is_project(&self.settings, dir)).unwrap_or(general);
        if self.codex.is_none() {
            self.codex = Some(Codex::start(&self.settings, &cwd).await?);
        }
        let codex = self.codex.as_mut().unwrap();
        let mut thread = codex
            .thread(
                &cwd,
                &self.settings,
                session.threads.get(key).map(String::as_str),
            )
            .await?;
        session.threads.insert(key.to_owned(), thread.clone());
        if let Some(legacy) = key.strip_suffix(":zip-read") {
            session.threads.remove(legacy);
        }
        config::write_json(path, session)?;
        let mut input = question.to_owned();
        let mut changes = 0;
        let result = loop {
            let (progress_text, mut updates) = watch::channel("模型仍在处理…".to_owned());
            let mut native = NativeTurn {
                cwd: &cwd, next_directory: None,
                review: chat::Review {
                    approvals: self.approvals, progress: &progress_text,
                    scope: ChatRequest { owner: &job.sender, connection: job.connection },
                },
            };
            let answer = {
                let future = codex.answer(&thread, &input, &self.settings, session.archive(), stop, Some(&mut native));
                tokio::pin!(future);
                let mut progress = interval(Duration::from_secs(15));
                progress.tick().await;
                loop {
                    tokio::select! {
                        result = &mut future => break result,
                        _ = progress.tick() => {}
                        _ = updates.changed() => {}
                    }
                    let frame = job.reply(false, &updates.borrow_and_update());
                    let _ = self.outgoing.try_send(Reply { connection: job.connection, frame });
                }
            };
            let Some(dir) = native.next_directory.filter(|_| answer.is_ok()) else { break answer; };
            changes += 1;
            if changes > 3 { break Err(anyhow!("项目切换次数过多，请明确要使用的目录")); }
            cwd = dir;
            // Resolve project-local configuration in the selected directory while retaining conversation history.
            *codex = Codex::start(&self.settings, &cwd).await?;
            thread = codex.thread(&cwd, &self.settings, Some(&thread)).await?;
            session.threads.insert(key.to_owned(), thread.clone());
            session.codex_workspace = Some(cwd.clone());
            config::write_json(path, session)?;
            input = format!("工作目录已切换为 {}。请结合之前的对话继续用户原任务。\n{}", cwd.display(), question);
        };
        if result.is_err() {
            session.threads.remove(key);
            config::write_json(path, session)?;
        }
        result
    }
}

fn chat_directory(directory: &Path) -> Result<PathBuf> {
    let workspace = directory.join("chat-workspace");
    std::fs::create_dir_all(&workspace)?;
    Ok(workspace)
}

fn session_key(settings: &Settings) -> String {
    let mut hash = DefaultHasher::new();
    let sources = settings
        .sources
        .iter()
        .map(|source| {
            json!([
                source.name,
                source.folder,
                source.issues.provider,
                source.issues.origin,
                source.issues.repository
            ])
        })
        .collect::<Vec<_>>();
    json!([
        settings.instructions,
        settings.codex_home,
        settings.codex_exe,
        settings.model_provider,
        settings.codex_model,
        settings.reasoning_effort,
        sources
    ])
    .to_string()
    .hash(&mut hash);
    format!("assistant:{:016x}", hash.finish())
}

fn req_id(value: &Value) -> Option<&str> {
    value.pointer("/headers/req_id").and_then(Value::as_str)
}

fn text_frame(message: Message) -> Option<Value> {
    match message {
        Message::Text(text) => serde_json::from_str(&text).ok(),
        _ => None,
    }
}

fn frame(cmd: &str, id: &str, body: Value) -> Value {
    let mut frame = json!({ "cmd": cmd, "headers": { "req_id": id } });
    if !body.is_null() {
        frame["body"] = body;
    }
    frame
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    frame: Value,
) -> bool {
    timeout(
        Duration::from_secs(6),
        socket.send(Message::Text(frame.to_string().into())),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_tungstenite::tungstenite::protocol::Role;

    async fn queued_zip_and_question(directory: &Path) -> Result<mpsc::Receiver<Job>> {
        // ZIP created by .NET ZipArchive and encrypted with the WeCom transport padding.
        let encrypted = base64::engine::general_purpose::STANDARD.decode(concat!(
            "jyDBVflNZjjTmniYtDtGJuMMdu/HXL+vWtabcsYETVPsO6mj+mAdgsqxWPQEGlnAsrK6OyhM4WWGFi19TLYg1cE+",
            "fttcMvFg2w+Tb3ALBoLXnKIq2cqtyYrRGTRvqNOWzEGa+WIIqvnhl3+DJ3V9Non2AbBpPY+UB7JgaSJoScYGgSeYo",
            "aW+aB5+VrT84XAl3d6iqoT4YfZf5rdL+HD5bpD98tfKf75g9qc3TrxYFwkBjH3q4/gTk4T2i7xa6qOK3g9YGUMf6hi",
            "NMseI4ENvlXvgVKD8IIw8wR54bL2FAmLn8k6nRs8qEFtfdqlUpM5yghhW5lheS3ZUailE89HzejlCzBNL2FTzpK1fgS2",
            "xgmQcAav4Cx9xQtfDm0ok8anF"
        ))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/fixture", listener.local_addr()?);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = BufReader::new(&mut socket);
            let mut line = String::new();
            loop {
                line.clear();
                if request.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" { break; }
            }
            let headers = format!("HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename*=UTF-8''%E8%AE%BE%E8%AE%A1.zip\r\nContent-Length: {}\r\n\r\n", encrypted.len());
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&encrypted).await.unwrap();
        });
        let settings = Settings::default();
        let mut identity = Identity { owner: "owner".into(), ..Default::default() };
        let (events, _) = sync::channel();
        let (jobs, incoming) = mpsc::channel(4);
        let (cancel, _) = broadcast::channel(1);
        let mut endpoint = Endpoint {
            approvals: &Approvals::default(),
            settings: &settings, secret: "", identity: &mut identity,
            identity_path: &directory.join("binding.json"), pairing: &mut None,
            events: &events, jobs: &jobs, cancel: &cancel, active: &AtomicBool::new(false),
        };
        let mut upload = frame("aibot_msg_callback", "upload", json!({
            "chattype": "single", "msgtype": "file", "msgid": "1", "from": {"userid":"other"},
            "file": {"url":url, "aeskey":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"}
        }));
        assert!(endpoint.accept(&upload, 1)?.is_none());
        upload["body"]["from"]["userid"] = json!("owner");
        assert!(endpoint.accept(&upload, 1)?.is_some());
        assert!(endpoint.accept(&upload, 1)?.is_none());
        let question = frame("aibot_msg_callback", "question", json!({
            "chattype":"single", "msgtype":"text", "msgid":"2", "from":{"userid":"owner"},
            "text":{"content":"这里面是什么？列出文件完整路径。"}
        }));
        assert!(endpoint.accept(&question, 1)?.is_some());
        let followup = frame("aibot_msg_callback", "contents", json!({
            "chattype":"single", "msgtype":"text", "msgid":"3", "from":{"userid":"owner"},
            "text":{"content":"说明.txt 里写了什么？"}
        }));
        assert!(endpoint.accept(&followup, 1)?.is_some());
        Ok(incoming)
    }

    #[tokio::test]
    async fn zip_upload_supplies_filenames_to_the_next_question() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut jobs = queued_zip_and_question(directory.path()).await?;
        let Incoming::File(file) = jobs.try_recv()?.message else { panic!("expected file"); };
        let Incoming::Text(text) = jobs.try_recv()?.message else { panic!("expected question"); };
        let client = reqwest::Client::builder().no_proxy().build()?;
        let mut session = Session::default();
        assert!(session.receive_file(&file, &client).await?.contains("设计.zip"));
        let question = session.question(&text);
        for expected in ["设计/首页.png", "说明.txt", "这里面是什么"] {
            assert!(question.contains(expected));
        }
        assert!(!question.contains("http://") && !question.contains("AAECAwQF"));
        assert!(!question.contains("LARCH-7049"));
        let args = json!({"path":"说明.txt"});
        let member = attachments::read_requested_member(session.archive(), &args).await?;
        assert_eq!(member["text"], "本次验收的登记码是 LARCH-7049。");
        assert!(session.receive_file(&RemoteFile::default(), &client).await.is_err());
        assert!(!session.question(&text).contains("说明.txt"));
        assert!(attachments::read_requested_member(session.archive(), &args).await.is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a signed-in local Codex runtime and model access"]
    async fn local_codex_answers_followup_about_uploaded_zip() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut settings: Settings = config::read_json(&config::data_dir()?.join("config.json"))?;
        settings.instructions.clear();
        settings.sources = vec![crate::config::Source {
            name: "测试资料".into(), folder: directory.path().to_owned(), ..Default::default()
        }];
        let jobs = queued_zip_and_question(directory.path()).await?;
        let (cancel, _) = broadcast::channel(1);
        let (outgoing, mut replies) = mpsc::channel(32);
        let worker = Worker {
            approvals: &Approvals::default(),
            settings: settings.clone(), directory: directory.path(),
            codex: Some(Codex::start(&settings, directory.path()).await?),
            files: reqwest::Client::builder().no_proxy().build()?, outgoing, cancel: &cancel,
            active: &AtomicBool::new(false),
        };
        timeout(Duration::from_secs(120), worker.run(jobs)).await??;
        let mut answered = false;
        let mut opened = false;
        while let Some(reply) = replies.recv().await {
            if req_id(&reply.frame) == Some("contents") && reply.frame["body"]["stream"]["finish"] == true {
                let text = reply.frame["body"]["stream"]["content"].as_str().unwrap();
                assert!(text.contains("LARCH-7049"), "{text}");
                opened = true;
            }
            if req_id(&reply.frame) == Some("question") && reply.frame["body"]["stream"]["finish"] == true {
                let text = reply.frame["body"]["stream"]["content"].as_str().unwrap();
                assert!(text.contains("设计/首页.png") && text.contains("说明.txt"), "{text}");
                answered = true;
            }
        }
        assert!(answered && opened);
        Ok(())
    }

    #[tokio::test]
    async fn wecom_auth_pairing_and_duplicate_filter_round_trip() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let binding = directory.path().join("binding.json");
        let settings = Settings {
            bot_id: "test-bot".into(),
            ..Default::default()
        };
        let mut identity = Identity {
            bot_id: settings.bot_id.clone(),
            ..Default::default()
        };
        let mut pairing = Some(("test-code".to_owned(), Instant::now()));
        let (events, status) = sync::channel();
        let (jobs, mut incoming) = mpsc::channel(4);
        let (outgoing, mut replies) = mpsc::channel(4);
        let (cancel, _) = broadcast::channel(1);
        let active = AtomicBool::new(false);
        let mut endpoint = Endpoint {
            approvals: &Approvals::default(),
            settings: &settings,
            secret: "test-secret",
            identity: &mut identity,
            identity_path: &binding,
            pairing: &mut pairing,
            events: &events,
            jobs: &jobs,
            cancel: &cancel,
            active: &active,
        };
        let (client, server) = tokio::io::duplex(16 * 1024);
        let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let callback = |id: &str, sender: &str, text: &str| {
            frame(
                "aibot_msg_callback",
                id,
                json!({
                    "chattype": "single", "msgtype": "text", "msgid": id, "from": { "userid": sender }, "text": { "content": text },
                }),
            )
        };
        let simulated = async {
            let request = text_frame(server.next().await.unwrap()?).unwrap();
            assert_eq!(request["cmd"], "aibot_subscribe");
            assert_eq!(request["body"]["secret"], "test-secret");
            assert!(
                send(
                    &mut server,
                    json!({ "headers": { "req_id": req_id(&request) }, "errcode": 0 })
                )
                .await
            );
            assert!(send(&mut server, callback("bind", "owner", "/绑定 test-code")).await);
            let response = text_frame(server.next().await.unwrap()?).unwrap();
            assert_eq!(response["body"]["stream"]["finish"], true);
            assert!(send(&mut server, json!({ "headers": { "req_id": "bind" }, "errcode": 0 })).await);
            assert!(send(&mut server, callback("ignored", "other", "hello")).await);
            assert!(send(&mut server, callback("first", "owner", "hello")).await);
            let response = text_frame(server.next().await.unwrap()?).unwrap();
            assert_eq!(req_id(&response), Some("first"));
            let job = incoming.recv().await.unwrap();
            assert!(matches!(&job.message, Incoming::Text(text) if text == "hello"));
            let final_frame = job.reply(true, "处理失败：Codex 无法启动");
            outgoing
                .send(Reply {
                    connection: 1,
                    frame: final_frame.clone(),
                })
                .await?;
            assert!(timeout(Duration::from_millis(50), server.next()).await.is_err());
            assert!(send(&mut server, json!({ "headers": { "req_id": "first" }, "errcode": 0 })).await);
            assert_eq!(text_frame(server.next().await.unwrap()?).unwrap(), final_frame);
            assert!(send(&mut server, json!({ "headers": { "req_id": "first" }, "errcode": 1234 })).await);
            assert!(send(&mut server, callback("first", "owner", "hello")).await);
            // A missing progress ACK must not hold the final answer indefinitely.
            assert!(send(&mut server, callback("second", "owner", "again")).await);
            let pending = text_frame(server.next().await.unwrap()?).unwrap();
            assert_eq!(req_id(&pending), Some("second"));
            let job = incoming.recv().await.unwrap();
            let final_frame = job.reply(true, "done");
            outgoing
                .send(Reply {
                    connection: 1,
                    frame: final_frame.clone(),
                })
                .await?;
            assert_eq!(text_frame(server.next().await.unwrap()?).unwrap(), final_frame);
            server.close(None).await?;
            Ok::<_, anyhow::Error>(())
        };
        let (state, simulated) = timeout(Duration::from_secs(10), async {
            tokio::join!(endpoint.connected(1, &mut client, &mut replies), simulated)
        })
        .await?;
        assert!(state? == Disconnect::Retry);
        simulated?;
        assert!(incoming.try_recv().is_err());
        assert!(status.try_iter().any(
            |event| matches!(event, Event::ReplyWarning(msg) if msg.contains("1234"))
        ));
        assert_eq!(config::read_json::<Identity>(&binding)?.owner, "owner");
        Ok(())
    }

    #[tokio::test]
    async fn owner_can_approve_in_chat_while_the_job_queue_is_full() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let binding = directory.path().join("binding.json");
        let settings = Settings::default();
        let mut identity = Identity { owner: "owner".into(), ..Default::default() };
        let approvals = Approvals::default();
        let (events, _) = sync::channel();
        let (jobs, mut queued) = mpsc::channel(1);
        let (cancel, _) = broadcast::channel(1);
        let mut endpoint = Endpoint {
            approvals: &approvals, settings: &settings,
            secret: "", identity: &mut identity, identity_path: &binding, pairing: &mut None,
            events: &events, jobs: &jobs, cancel: &cancel, active: &AtomicBool::default(),
        };
        let callback = |id, chat, sender, content: &str| frame("aibot_msg_callback", id, json!({
            "chattype":chat, "msgid":id, "msgtype":"text", "from":{"userid":sender}, "text":{"content":content}
        }));
        endpoint.accept(&callback("queued", "single", "owner", "hello"), 7)?;
        let (progress, mut status) = watch::channel(String::new());
        let scope = ChatRequest { owner: "owner", connection: 7 };
        let preview = format!("{}末页", "文字".repeat(700));
        let check = async {
            status.changed().await?;
            let prompt = status.borrow().clone();
            let command = prompt.lines().find(|line| line.starts_with("/同意 ")).unwrap();
            let id = command.split_whitespace().nth(1).unwrap();
            assert!(endpoint.accept(&callback("group", "group", "owner", command), 7)?.is_none());
            assert!(endpoint.accept(&callback("outsider", "single", "other", command), 7)?.is_none());
            let old = endpoint.accept(&callback("old", "single", "owner", command), 6)?.unwrap();
            assert!(old["body"]["stream"]["content"].as_str().unwrap().contains("没有匹配"));
            let page = endpoint.accept(&callback("page", "single", "owner", &format!("/查看 {id} 2")), 7)?.unwrap();
            assert!(page["body"]["stream"]["content"].as_str().unwrap().contains("末页"));
            let grant = callback("grant", "single", "owner", command);
            let accepted = endpoint.accept(&grant, 7)?.unwrap();
            assert_eq!(accepted["body"]["stream"]["content"], "已将选择交给 Codex。");
            assert!(endpoint.accept(&grant, 7)?.is_none());
            let replay = endpoint.accept(&callback("again", "single", "owner", command), 7)?.unwrap();
            assert!(replay["body"]["stream"]["content"].as_str().unwrap().contains("没有匹配"));
            Ok::<_, anyhow::Error>(())
        };
        let prompt = crate::approvals::NativeApproval::from_request("item/commandExecution/requestApproval",
            &json!({"command":preview}), &BTreeMap::new()).unwrap();
        let (result, checked) = tokio::join!(approvals.decide(scope, prompt, &progress), check);
        checked?;
        assert_eq!(result["decision"], "accept");
        assert_eq!(queued.try_recv()?.req_id, "queued");
        assert!(queued.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn reply_keeps_callback_id_and_truncates_at_utf8_boundary() {
        let job = Job {
            connection: 1,
            req_id: "callback".into(),
            stream_id: "same-stream".into(),
            sender: "test".into(),
            message: Incoming::Text(String::new()),
        };
        let reply = job.reply(true, &"界".repeat(8000));
        assert_eq!(req_id(&reply), Some("callback"));
        assert_eq!(reply["body"]["stream"]["id"], "same-stream");
        assert_eq!(reply["body"]["stream"]["finish"], true);
        assert!(reply["body"]["stream"]["content"].as_str().unwrap().len() < 16_200);
    }

}
