use crate::{
    codex::Codex,
    config::{self, Project, Provider, Settings},
    issues::Issues,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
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
    sync::{broadcast, mpsc, oneshot},
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, connect_async, tungstenite::Message};

const WECOM_URL: &str = "wss://openws.work.weixin.qq.com";

pub enum Event {
    Status(String),
    Pairing(String),
    Finished(Option<String>),
}

pub struct Control(Option<oneshot::Sender<()>>);

impl Control {
    pub fn stop(&mut self) {
        if let Some(stop) = self.0.take() {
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
    project: String,
    threads: BTreeMap<String, String>,
}

#[derive(Clone)]
struct Job {
    connection: u64,
    req_id: String,
    stream_id: String,
    sender: String,
    text: String,
}

struct Reply {
    connection: u64,
    frame: Value,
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
    Ok(Control(Some(stop)))
}

async fn service(settings: Settings, directory: &Path, events: &sync::Sender<Event>) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let _ = events.send(Event::Status("正在启动 Codex".into()));
    let codex = Codex::start(&settings, directory).await?;
    let issues = Issues::new()?;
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
    let mut endpoint = Endpoint {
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
        settings: &settings,
        directory,
        codex,
        issues,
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
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if pending_ping.is_some() { break; }
                    let id = format!("ping_{}", uuid::Uuid::new_v4().simple());
                    if !send(socket, frame("ping", &id, Value::Null)).await { break; }
                    pending_ping = Some(id);
                    if self.pairing.as_ref().is_some_and(|(_, start)| start.elapsed() > Duration::from_secs(900)) {
                        *self.pairing = Some(pairing_code(self.events));
                    }
                }
                reply = replies.recv() => {
                    let Some(reply) = reply else { bail!("企微任务服务已退出"); };
                    if reply.connection == connection && !send(socket, reply.frame).await { break; }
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
                        if let Some(response) = self.accept(&value, connection)? {
                            if !send(socket, response).await { break; }
                        }
                    }
                }
            }
        }
        let _ = self.cancel.send(());
        Ok(Disconnect::Retry)
    }

    fn accept(&mut self, value: &Value, connection: u64) -> Result<Option<Value>> {
        let body = &value["body"];
        if body["chattype"].as_str() != Some("single") || body["msgtype"].as_str() != Some("text") {
            return Ok(None);
        }
        let (Some(req_id), Some(message_id), Some(sender), Some(text)) = (
            req_id(value),
            body["msgid"].as_str(),
            body.pointer("/from/userid").and_then(Value::as_str),
            body.pointer("/text/content").and_then(Value::as_str),
        ) else {
            return Ok(None);
        };
        let text = text.trim();
        if text.is_empty() || self.identity.recent.iter().any(|id| id == message_id) {
            return Ok(None);
        }
        let job = Job {
            connection,
            req_id: req_id.to_owned(),
            stream_id: uuid::Uuid::new_v4().simple().to_string(),
            sender: sender.to_owned(),
            text: text.to_owned(),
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
        if text == "/停止" {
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
        if text.chars().count() > 12_000 {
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
    settings: &'a Settings,
    directory: &'a Path,
    codex: Codex,
    issues: Issues,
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
            let result = self
                .handle(&job, &mut session, &path)
                .await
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
        let projects = &self.settings.projects;
        let selected = projects
            .iter()
            .find(|project| project.name == session.project)
            .unwrap_or(&projects[0]);
        if matches!(job.text.as_str(), "/帮助" | "帮助" | "/help") {
            return Ok(format!(
                "当前项目：{}\n直接输入问题可查代码。\n/项目 查看列表，/项目 名称 切换\n/新会话 清空当前上下文，/停止 停止当前问答{}",
                selected.name,
                match (selected.issues.provider, selected.issues.allow_create) {
                    (Provider::Disabled, _) => "",
                    (_, true) => "\n可以直接问 Issue，或发 /建单 标题 并在换行后附正文。",
                    (_, false) => "\n可以直接问当前项目的 Issue。",
                }
            ));
        }
        if job.text == "/项目" {
            let names = projects
                .iter()
                .map(|project| project.name.as_str())
                .collect::<Vec<_>>()
                .join("、");
            return Ok(format!("当前项目：{}\n可切换：{names}", selected.name));
        }
        if let Some(name) = job.text.strip_prefix("/项目 ") {
            let project = projects
                .iter()
                .find(|project| project.name == name.trim())
                .context("找不到这个项目，请发 /项目 查看列表")?;
            session.project.clone_from(&project.name);
            config::write_json(path, session)?;
            return Ok(format!("已切换到 {}。", project.name));
        }
        let key = session_key(selected);
        if job.text == "/新会话" {
            session.threads.remove(&key);
            config::write_json(path, session)?;
            return Ok("已开启新会话。".to_owned());
        }
        if let Some(command) = job.text.strip_prefix("/建单 ") {
            ensure!(
                selected.issues.provider != Provider::Disabled,
                "当前项目未启用 Issue"
            );
            let (title, description) = command.split_once('\n').unwrap_or((command, ""));
            return Ok(format!(
                "已创建 Issue\n{}",
                self.issues
                    .create(&selected.issues, title.trim(), description.trim())
                    .await?
            ));
        }
        let mut stop = self.cancel.subscribe();
        self.active.store(true, Ordering::Relaxed);
        let result = self
            .answer(job, selected, session, path, &key, &mut stop)
            .await;
        self.active.store(false, Ordering::Relaxed);
        result
    }

    async fn answer(
        &mut self,
        job: &Job,
        project: &Project,
        session: &mut Session,
        path: &Path,
        key: &str,
        stop: &mut broadcast::Receiver<()>,
    ) -> Result<String> {
        let thread = self
            .codex
            .thread(
                self.directory,
                project,
                session.threads.get(key).map(String::as_str),
            )
            .await?;
        session.threads.insert(key.to_owned(), thread.clone());
        config::write_json(path, session)?;
        let future = self
            .codex
            .answer(&thread, &job.text, project, &self.issues, stop);
        tokio::pin!(future);
        let mut progress = interval(Duration::from_secs(15));
        progress.tick().await;
        let result = loop {
            tokio::select! {
                result = &mut future => break result,
                _ = progress.tick() => {
                    let _ = self.outgoing.try_send(Reply { connection: job.connection, frame: job.reply(false, "Codex 仍在处理…") });
                }
            }
        };
        if result.is_err() {
            session.threads.remove(key);
            config::write_json(path, session)?;
        }
        result
    }
}

fn session_key(project: &Project) -> String {
    json!([
        project.name,
        project.folder,
        project.issues.provider,
        project.issues.origin,
        project.issues.repository
    ])
    .to_string()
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
    use tokio_tungstenite::tungstenite::protocol::Role;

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
        let (events, _) = sync::channel();
        let (jobs, mut incoming) = mpsc::channel(4);
        let (_outgoing, mut replies) = mpsc::channel(4);
        let (cancel, _) = broadcast::channel(1);
        let active = AtomicBool::new(false);
        let mut endpoint = Endpoint {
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
            assert!(send(&mut server, callback("ignored", "other", "hello")).await);
            assert!(send(&mut server, callback("first", "owner", "hello")).await);
            let response = text_frame(server.next().await.unwrap()?).unwrap();
            assert_eq!(req_id(&response), Some("first"));
            assert!(send(&mut server, callback("first", "owner", "hello")).await);
            server.close(None).await?;
            Ok::<_, anyhow::Error>(())
        };
        let (state, simulated) = timeout(Duration::from_secs(3), async {
            tokio::join!(endpoint.connected(1, &mut client, &mut replies), simulated)
        })
        .await?;
        assert!(state? == Disconnect::Retry);
        simulated?;
        assert_eq!(incoming.try_recv()?.text, "hello");
        assert!(incoming.try_recv().is_err());
        assert_eq!(config::read_json::<Identity>(&binding)?.owner, "owner");
        Ok(())
    }

    #[test]
    fn reply_keeps_callback_id_and_truncates_at_utf8_boundary() {
        let job = Job {
            connection: 1,
            req_id: "callback".into(),
            stream_id: "same-stream".into(),
            sender: "test".into(),
            text: String::new(),
        };
        let reply = job.reply(true, &"界".repeat(8000));
        assert_eq!(req_id(&reply), Some("callback"));
        assert_eq!(reply["body"]["stream"]["id"], "same-stream");
        assert_eq!(reply["body"]["stream"]["finish"], true);
        assert!(reply["body"]["stream"]["content"].as_str().unwrap().len() < 16_200);
    }
}
