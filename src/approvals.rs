use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ChatRequest<'a> {
    pub owner: &'a str,
    pub connection: u64,
}

#[derive(Default)]
pub struct Approvals(Mutex<Option<Pending>>);

enum Answer {
    Choice(usize),
    Form(Value),
}

struct Pending {
    owner: String,
    connection: u64,
    id: String,
    pages: Vec<String>,
    choices: Vec<String>,
    accept: Option<usize>,
    decline: usize,
    form: Option<Value>,
    decision: oneshot::Sender<Answer>,
}

impl Pending {
    fn page(&self, index: usize) -> String {
        let total = self.pages.len();
        let mut message = format!("待审批 {}\n\n{}", self.id, self.pages[index]);
        if total > 1 {
            message.push_str(&format!("\n\n第 {} / {total} 页。回复 /查看 {} 页码 可查看其他页。", index + 1, self.id));
        }
        if self.form.is_some() { message.push_str(&format!("\n\n/填写 {} JSON对象", self.id)); }
        if self.accept.is_some() { message.push_str(&format!("\n\n/同意 {}", self.id)); }
        if self.choices[self.decline] == "取消当前任务" {
            message.push_str("\n拒绝后 Codex 会停止当前任务。");
        }
        message.push_str(&format!("\n/拒绝 {}", self.id));
        for (i, label) in self.choices.iter().enumerate() {
            if Some(i) != self.accept && i != self.decline {
                message.push_str(&format!("\n{label}\n/选择 {} {}", self.id, i + 1));
            }
        }
        message
    }
}

struct Waiting<'a> {
    approvals: &'a Approvals,
    id: String,
    progress: &'a watch::Sender<String>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut active = self.approvals.0.lock().unwrap();
        if active.as_ref().is_some_and(|p| p.id == self.id) {
            active.take();
        }
        self.progress.send_replace("模型仍在处理…".into());
    }
}

impl Approvals {
    pub async fn decide(&self, scope: ChatRequest<'_>, prompt: NativeApproval, progress: &watch::Sender<String>) -> Value {
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let (decision, reply) = oneshot::channel();
        let mut pages = vec![String::new()];
        for c in prompt.preview.chars() {
            if pages.last().unwrap().len() + c.len_utf8() > 3500 {
                pages.push(String::new());
            }
            pages.last_mut().unwrap().push(c);
        }
        let pending = Pending {
            owner: scope.owner.to_owned(), connection: scope.connection,
            id: id.clone(), pages, decision,
            choices: prompt.options.iter().map(|(label, _)| label.clone()).collect(),
            accept: prompt.accept, decline: prompt.decline, form: prompt.form.clone(),
        };
        let first_page = pending.page(0);
        {
            let mut active = self.0.lock().unwrap();
            if active.is_some() { return prompt.options[prompt.decline].1.clone(); }
            *active = Some(pending);
        }
        let _waiting = Waiting { approvals: self, id, progress };
        progress.send_replace(first_page);
        match reply.await.unwrap_or(Answer::Choice(prompt.decline)) {
            Answer::Choice(index) => prompt.options[index].1.clone(),
            Answer::Form(content) => json!({"action":"accept","content":content}),
        }
    }

    pub fn cancel(&self) {
        self.0.lock().unwrap().take();
    }

    pub fn answer(&self, scope: ChatRequest<'_>, message: &str) -> Option<String> {
        let mut words = message.split_whitespace();
        let command = words.next()?;
        if !matches!(command, "/同意" | "/拒绝" | "/查看" | "/选择" | "/填写") { return None; }
        let id = words.next();
        let mut active = self.0.lock().unwrap();
        let Some(pending) = active.as_ref().filter(|p| {
            Some(p.id.as_str()) == id && p.owner == scope.owner &&
                p.connection == scope.connection && !p.decision.is_closed()
        }) else {
            return Some("没有匹配的待审批请求，请使用当前提示中的编号。".into());
        };
        if command == "/查看" {
            let page = words.next().and_then(|n| n.parse::<usize>().ok());
            return Some(match page {
                Some(n) if n > 0 && n <= pending.pages.len() && words.next().is_none() => pending.page(n - 1),
                _ => format!("请回复 /查看 {} 页码，页码范围为 1 至 {}。", pending.id, pending.pages.len()),
            });
        }
        if command == "/填写" {
            let Some(schema) = &pending.form else { return Some("当前请求无需填写表单。".into()); };
            let raw = message.trim_start().strip_prefix(command)?.trim_start().strip_prefix(&pending.id)?.trim_start();
            let parsed = serde_json::from_str::<Value>(raw).ok();
            let Some(content) = parsed.filter(|v| valid_form(v, schema)) else {
                return Some("请按预览中的字段发送 JSON 对象，填写所有必填字段。".into());
            };
            return Some(if active.take().unwrap().decision.send(Answer::Form(content)).is_ok() {
                "已将表单交给 Codex。"
            } else { "该请求已结束。" }.into());
        }
        let choice = match command {
            "/同意" => pending.accept,
            "/拒绝" => Some(pending.decline),
            "/选择" => words.next().and_then(|n| n.parse::<usize>().ok()).and_then(|n| n.checked_sub(1)),
            _ => None,
        };
        let Some(choice) = choice.filter(|i| *i < pending.choices.len() && words.next().is_none()) else {
            return Some("请使用本次审批提示中列出的命令。".into());
        };
        Some(if active.take().unwrap().decision.send(Answer::Choice(choice)).is_ok() {
            "已将选择交给 Codex。"
        } else { "该请求已结束。" }.into())
    }
}

fn valid_form(value: &Value, schema: &Value) -> bool {
    let (Some(fields), Some(properties)) = (value.as_object(), schema["properties"].as_object()) else { return false };
    if schema["required"].as_array().into_iter().flatten().any(|k| k.as_str().is_none_or(|k| !fields.contains_key(k))) {
        return false;
    }
    fields.iter().all(|(k, v)| properties.get(k).is_some_and(|field| {
        let typed = match field["type"].as_str() {
            Some("boolean") => v.is_boolean(), Some("string") => v.is_string(),
            Some("number") => v.is_number(), Some("integer") => v.is_i64() || v.is_u64(),
            Some("array") => v.is_array(), Some("object") => v.is_object(), _ => true,
        };
        typed && field["enum"].as_array().is_none_or(|values| values.contains(v))
    }))
}

pub struct NativeApproval {
    form: Option<Value>,
    preview: String,
    options: Vec<(String, Value)>,
    accept: Option<usize>,
    decline: usize,
}

impl NativeApproval {
    pub fn from_request(method: &str, params: &Value, patches: &BTreeMap<String, Value>) -> Option<Self> {
        let mut details = Vec::new();
        for (key, label) in [("cwd","目录"), ("command","命令"), ("reason","原因"), ("kind","类型"),
            ("environmentId","执行环境"), ("additionalPermissions","额外权限"), ("networkApprovalContext","网络"),
            ("permissions","申请权限"), ("grantRoot","授权目录"), ("fileChanges","文件变更"),
            ("serverName","服务"), ("message","请求"), ("url","链接")] {
            if let Some(value) = params.get(key).filter(|v| !v.is_null()) {
                let value = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
                details.push(format!("{label}：{value}"));
            }
        }
        if let Some(changes) = params["itemId"].as_str().and_then(|id| patches.get(id)) {
            details.push(format!("文件变更：{changes}"));
        }
        let mut options: Vec<(String, Value)> = Vec::new();
        let mut form = None;
        let mut accept = None;
        let mut decline = None;
        let title = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" | "applyPatchApproval" | "execCommandApproval" => {
                let legacy = matches!(method, "applyPatchApproval" | "execCommandApproval");
                let defaults = if legacy { json!(["approved","denied","approved_for_session"]) }
                    else if params["kind"] == "humanCommand" { json!(["accept","decline","cancel"]) }
                    else { json!(["accept","decline","acceptForSession","cancel"]) };
                let decisions = params["availableDecisions"].as_array().unwrap_or_else(|| defaults.as_array().unwrap());
                for decision in decisions {
                    let label = match decision.as_str() {
                        Some("accept" | "approved") => { accept = Some(options.len()); "允许这一次".into() }
                        Some("decline" | "denied") => { decline = Some(options.len()); "拒绝".into() }
                        Some("acceptForSession" | "approved_for_session") => "本会话允许同类操作".into(),
                        Some("cancel" | "abort") => "取消当前任务".into(),
                        _ => format!("应用 Codex 提供的规则 {decision}"),
                    };
                    options.push((label, json!({"decision":decision})));
                }
                if decline.is_none() {
                    decline = options.iter().position(|(_, r)| r["decision"] == "cancel" || r["decision"] == "abort");
                }
                if decline.is_none() {
                    decline = Some(options.len());
                    options.push(("拒绝".into(), json!({"decision":if legacy {"denied"} else {"decline"}})));
                }
                if method.contains("fileChange") || method == "applyPatchApproval" { "Codex 请求修改文件" } else { "Codex 请求执行命令" }
            }
            "item/permissions/requestApproval" => {
                let requested = params.get("permissions")?.as_object()?;
                accept = Some(0);
                decline = Some(1);
                options.extend([
                    ("本轮授权".into(), json!({"permissions":requested,"scope":"turn"})),
                    ("拒绝".into(), json!({"permissions":{},"scope":"turn"})),
                    ("本会话授权".into(), json!({"permissions":requested,"scope":"session"})),
                ]);
                "Codex 申请额外权限"
            }
            "mcpServer/elicitation/request" => {
                let simple_form = matches!(params["mode"].as_str(), Some("form" | "openai/form" | "openaiForm"))
                    && params.pointer("/requestedSchema/properties").and_then(Value::as_object).is_some_and(|p| p.is_empty());
                if simple_form || params["mode"] == "url" {
                    accept = Some(0);
                    options.push(("同意".into(),json!({"action":"accept","content":if simple_form {json!({})} else {Value::Null}})));
                } else if matches!(params["mode"].as_str(), Some("form" | "openai/form" | "openaiForm")) && params.pointer("/requestedSchema/properties").is_some_and(Value::is_object) {
                    form = Some(params["requestedSchema"].clone());
                    details.push(format!("表单字段：{}", params["requestedSchema"]));
                } else {
                    details.push("此请求需要专用客户端或设备验证，无法通过文字签署。".into());
                }
                decline = Some(options.len());
                options.push(("拒绝".into(),json!({"action":"decline","content":null})));
                "Codex 工具请求确认"
            }
            _ => return None,
        };
        Some(Self { form, preview: format!("{title}\n{}", details.join("\n")), options, accept, decline: decline? })
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_runtime_choices_and_exact_permission_profile() {
        let choices = json!(["accept",{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["cargo","test"]}},"cancel"]);
        let request = NativeApproval::from_request("item/commandExecution/requestApproval",
            &json!({"availableDecisions":choices}), &BTreeMap::new()).unwrap();
        assert_eq!(request.options.len(), 3);
        assert_eq!(request.options[request.accept.unwrap()].1["decision"], "accept");
        assert_eq!(request.options[1].1["decision"], choices[1]);
        assert_eq!(request.options[request.decline].1["decision"], "cancel");
        let permissions = json!({"network":{"enabled":true}});
        let request = NativeApproval::from_request("item/permissions/requestApproval",
            &json!({"permissions":permissions}), &BTreeMap::new()).unwrap();
        assert_eq!(request.options[0].1, json!({"permissions":permissions,"scope":"turn"}));
        assert_eq!(request.options[request.decline].1["permissions"], json!({}));
    }

    #[test]
    fn device_verification_cannot_be_granted_with_a_text_reply() {
        let request = NativeApproval::from_request("mcpServer/elicitation/request",
            &json!({"mode":"openai/userVerification"}), &BTreeMap::new()).unwrap();
        assert!(request.form.is_none() && request.accept.is_none());
        assert_eq!(request.options.len(), 1);
        assert_eq!(request.options[0].1["action"], "decline");
    }

    #[test]
    fn form_fields_must_match_the_requested_schema() {
        let schema = json!({"properties":{"choice":{"type":"string","enum":["ok","no"]}},"required":["choice"]});
        assert!(valid_form(&json!({"choice":"ok"}), &schema));
        for invalid in [json!({}), json!({"choice":"yes"}), json!({"choice":"ok","extra":true})] {
            assert!(!valid_form(&invalid, &schema));
        }
    }
}
