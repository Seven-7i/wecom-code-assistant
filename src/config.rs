use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub bot_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_secret: Option<Secret>,
    pub codex_exe: PathBuf,
    pub codex_home: PathBuf,
    pub model_provider: String,
    pub codex_model: String,
    pub reasoning_effort: String,
    pub instructions: String,
    pub autostart: bool,
    #[serde(alias = "projects")]
    pub sources: Vec<Source>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            bot_id: String::new(),
            bot_secret: None,
            codex_exe: PathBuf::new(),
            codex_home: PathBuf::new(),
            model_provider: String::new(),
            codex_model: String::new(),
            reasoning_effort: String::new(),
            instructions: String::new(),
            autostart: true,
            sources: Vec::new(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub name: String,
    pub folder: PathBuf,
    pub issues: IssueSettings,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IssueSettings {
    pub provider: Provider,
    pub origin: String,
    pub repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Disabled,
    GitHub,
    GitLab,
}

// The serialized form is encrypted bytes encoded as Base64, not a plaintext token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn encrypt(plaintext: &str) -> Result<Self> {
        ensure!(!plaintext.trim().is_empty(), "凭据不能为空");
        Ok(Self(STANDARD.encode(protect(plaintext.as_bytes(), true)?)))
    }

    pub fn decrypt(&self) -> Result<String> {
        let encrypted = STANDARD.decode(&self.0).context("本地加密凭据格式无效")?;
        String::from_utf8(protect(&encrypted, false)?).context("本地凭据格式无效")
    }
}

fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let result = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error())
            .context("Windows 无法处理本地凭据，请使用保存配置时的 Windows 账号重新输入");
    }
    let data =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(data)
}

pub fn data_dir() -> Result<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("WeComCodeAssistant"))
        .ok_or_else(|| anyhow!("Windows LOCALAPPDATA 目录不可用"))
}

impl Settings {
    pub fn home(&self) -> Result<PathBuf> {
        if !self.codex_home.as_os_str().is_empty() {
            return Ok(self.codex_home.clone());
        }
        if let Some(path) = env::var_os("CODEX_HOME").filter(|path| !path.is_empty()) {
            return Ok(PathBuf::from(path));
        }
        env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|path| path.join(".codex"))
            .ok_or_else(|| anyhow!("请在设置中填写 Codex 配置目录"))
    }

    pub fn validate_start(&self) -> Result<()> {
        ensure!(
            !self.bot_id.is_empty() && self.bot_secret.is_some(),
            "请填写企微 Bot ID 和 Secret，点击保存后再启动"
        );
        ensure!(
            self.home()?.is_dir(),
            "找不到 Codex 配置目录，请先打开 Codex 并登录"
        );
        ensure!(
            self.instructions.chars().count() <= 12_000,
            "助手指令超过 12000 字"
        );
        for source in &self.sources {
            source
                .validate()
                .with_context(|| format!("资料「{}」的设置无效", source.name))?;
        }
        Ok(())
    }
}

impl Source {
    pub fn has_folder(&self) -> bool {
        !self.folder.as_os_str().is_empty()
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && !self.name.contains(['\r', '\n'])
                && self.name.chars().count() <= 80,
            "请填写不超过 80 字的资料名称"
        );
        if self.has_folder() {
            ensure!(self.folder.is_absolute(), "请选择本地目录的完整路径");
        } else {
            ensure!(
                self.issues.provider != Provider::Disabled,
                "请添加一个本地目录或启用 Issue"
            );
        }
        self.issues.validate()
    }
}

impl IssueSettings {
    pub fn validate(&self) -> Result<()> {
        if self.provider == Provider::Disabled {
            return Ok(());
        }
        let valid_segment = |segment: &str| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
        let segments: Vec<_> = self.repository.split('/').collect();
        ensure!(
            segments.len() >= 2 && segments.iter().copied().all(valid_segment),
            "仓库请填写 owner/repo 或 group/project"
        );
        match self.provider {
            Provider::GitHub => ensure!(segments.len() == 2, "GitHub 仓库请填写 owner/repo"),
            Provider::GitLab => {
                self.gitlab_api()?;
            }
            Provider::Disabled => unreachable!(),
        }
        Ok(())
    }

    pub fn gitlab_api(&self) -> Result<reqwest::Url> {
        let mut url = reqwest::Url::parse(&self.origin).context("GitLab 地址格式无效")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("请填写 GitLab 的 HTTPS 地址，不含账号、查询参数或片段");
        }
        url.path_segments_mut()
            .map_err(|_| anyhow!("GitLab 地址无效"))?
            .pop_if_empty()
            .extend(["api", "v4"]);
        Ok(url)
    }
}

pub fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("无法读取本地文件 {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("无法打开本地文件 {}", path.display())),
    }
}

pub fn write_json<T: Serialize>(path: &Path, data: &T) -> Result<()> {
    let parent = path.parent().context("找不到本地配置目录")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("无法保存本地文件 {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_settings_replace_and_protect_credentials() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        let mut settings = Settings::default();
        write_json(&path, &settings)?;
        settings.bot_secret = Some(Secret::encrypt("fixture-bot-value")?);
        write_json(&path, &settings)?;
        assert!(!fs::read_to_string(&path)?.contains("fixture-bot-value"));
        assert_eq!(
            read_json::<Settings>(&path)?
                .bot_secret
                .unwrap()
                .decrypt()?,
            "fixture-bot-value"
        );
        Ok(())
    }

    #[test]
    fn legacy_projects_load_as_read_only_sources() -> Result<()> {
        let config: Settings = serde_json::from_value(serde_json::json!({ "projects": [{
            "name": "Old repository", "folder": "D:/example", "issues": { "provider": "github", "allow_create": true }
        }] }))?;
        assert_eq!(config.sources.len(), 1);
        assert_eq!(config.sources[0].issues.provider, Provider::GitHub);
        let new = serde_json::to_value(&config)?;
        assert!(new.get("projects").is_none());
        assert!(new.pointer("/sources/0/issues/allow_create").is_none());
        Ok(())
    }
}
