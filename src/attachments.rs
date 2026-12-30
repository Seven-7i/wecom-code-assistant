use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::{STANDARD, STANDARD_NO_PAD}};
use percent_encoding::percent_decode_str;
use reqwest::{Client, header::CONTENT_DISPOSITION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{borrow::Cow, io::{Cursor, Read}, sync::Arc, time::Duration};
use zip::unstable::read::ZipIterable;

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 200;
const PREVIEW_BYTES: usize = 12_000;
const MAX_MEMBER_BYTES: usize = 1024 * 1024;

// These fields come exclusively from WeCom's authenticated file callback.
// Never serialize a download URL or key into session data or model input.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RemoteFile {
    url: String,
    aeskey: Option<String>,
    filename: Option<String>,
}

#[derive(Serialize)]
pub struct Attachment {
    name: String,
    bytes: usize,
    contents: Contents,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Contents {
    ZipDirectory {
        total_entries: usize,
        entries: Vec<String>,
        #[serde(skip)]
        archive: Arc<Vec<u8>>,
    },
    Text { preview: String, truncated: bool },
    MetadataOnly,
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .referer(false)
        .timeout(Duration::from_secs(45))
        .build()?)
}

impl RemoteFile {
    pub async fn read(&self, client: &Client) -> Result<Attachment> {
        ensure!(!self.url.is_empty(), "企微未提供文件下载地址，请重新发送文件");
        let mut response = client.get(&self.url).send().await
            .map_err(|e| e.without_url()).context("企微文件下载失败")?
            .error_for_status().map_err(|e| e.without_url()).context("企微文件下载失败，请重新发送")?;
        let name = response.headers().get(CONTENT_DISPOSITION)
            .and_then(|h| std::str::from_utf8(h.as_bytes()).ok()).and_then(disposition_filename)
            .or_else(|| self.filename.clone()).unwrap_or_default();
        // Account for WeCom's transport padding even at the plaintext limit.
        let limit = MAX_BYTES + 32;
        ensure!(response.content_length().is_none_or(|n| n <= limit as u64), "单个附件最多支持 32 MiB");
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            ensure!(chunk.len() <= limit - bytes.len(), "单个附件最多支持 32 MiB");
            bytes.extend_from_slice(&chunk);
        }
        let key = self.aeskey.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(key) = key.filter(|s| !s.is_empty()) {
                decrypt(&mut bytes, &key)?;
            }
            ensure!(bytes.len() <= MAX_BYTES, "单个附件最多支持 32 MiB");
            Attachment::inspect(&name, bytes)
        }).await?
    }
}

fn disposition_filename(header: &str) -> Option<String> {
    let mut plain = None;
    let mut quoted = false;
    let parameters = header.split(|ch| {
        if ch == '"' { quoted = !quoted; }
        ch == ';' && !quoted
    });
    for part in parameters.skip(1) {
        let Some((key, value)) = part.trim().split_once('=') else { continue };
        let value = value.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("filename*") {
            if let Some(encoded) = value.splitn(3, '\'').nth(2).filter(|s| !s.is_empty()) {
                if let Ok(decoded) = percent_decode_str(encoded).decode_utf8() {
                    return Some(decoded.into_owned());
                }
            }
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(percent_decode_str(value).decode_utf8_lossy().into_owned());
        }
    }
    plain
}

fn decrypt(data: &mut Vec<u8>, key: &str) -> Result<()> {
    let key = STANDARD.decode(key).or_else(|_| STANDARD_NO_PAD.decode(key))
        .ok().filter(|k| k.len() == 32).context("企微附件密钥格式无效")?;
    let cipher = cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &key[..16])?;
    cipher.decrypt_padded_mut::<NoPadding>(data).map_err(|_| anyhow!("企微附件数据不完整"))?;
    // WeCom pads to 32 bytes, independently of the AES block size.
    let pad = data.last().copied().unwrap_or(0) as usize;
    ensure!((1..=32).contains(&pad) && pad <= data.len()
        && data[data.len()-pad..].iter().all(|&b| b as usize == pad), "企微附件解密失败");
    data.truncate(data.len() - pad);
    Ok(())
}

impl Attachment {
    fn inspect(filename: &str, bytes: Vec<u8>) -> Result<Self> {
        let size = bytes.len();
        let filename = filename.rsplit(['/', '\\']).next().unwrap_or("").trim();
        let name: String = filename.chars().filter(|c| !c.is_control()).take(255).collect();
        let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
        let contents = if ext == "zip" || (ext.is_empty() &&
            (bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06"))) {
            let mut archive = ZipIterable::try_new(Cursor::new(&bytes), Default::default())
                .context("无法读取 ZIP 目录，文件可能损坏或是分卷压缩包")?;
            let total_entries = archive.len();
            let mut entries = Vec::new();
            let mut used = 0;
            for entry in archive.files()?.take(MAX_ENTRIES) {
                let entry = entry.context("ZIP 目录不完整")?;
                let name = member_name(&entry)?;
                used += name.len();
                if used > PREVIEW_BYTES { break; }
                entries.push(name.into_owned());
            }
            Contents::ZipDirectory { total_entries, entries, archive: Arc::new(bytes) }
        } else if matches!(ext.as_str(), "txt" | "md" | "csv" | "json" | "log" | "yaml" | "yml" | "xml") {
            match std::str::from_utf8(&bytes) {
                Ok(s) => {
                    let end = s.floor_char_boundary(PREVIEW_BYTES.min(s.len()));
                    Contents::Text { preview: s[..end].to_owned(), truncated: end < s.len() }
                }
                Err(_) => Contents::MetadataOnly,
            }
        } else {
            Contents::MetadataOnly
        };
        Ok(Self {
            name: if name.is_empty() { "未命名附件".into() } else { name },
            bytes: size, contents,
        })
    }

    pub fn receipt(&self) -> String {
        match &self.contents {
            Contents::ZipDirectory { total_entries, entries, .. } => {
                let scope = if entries.len() < *total_entries {
                    format!("，已读取前 {} 项", entries.len())
                } else { String::new() };
                format!("已读取「{}」的 ZIP 目录，共 {total_entries} 项{scope}。可以查看文件清单，也可以指定文本文件名继续提问。", self.name)
            }
            Contents::Text { truncated, .. } => {
                let scope = if *truncated { "前 12 KB 文本" } else { "文本" };
                format!("已读取「{}」的{scope}，可以继续提问。", self.name)
            }
            Contents::MetadataOnly => format!("已收到「{}」（{} 字节）。此格式目前仅支持查看文件名和大小。", self.name, self.bytes),
        }
    }

    pub fn archive(&self) -> Option<&Arc<Vec<u8>>> {
        match &self.contents {
            Contents::ZipDirectory { archive, .. } => Some(archive),
            _ => None,
        }
    }
}

fn member_name<'a>(entry: &'a zip::read::ZipFileEntry<'_>) -> Result<Cow<'a, str>> {
    let raw = entry.name_raw();
    if let Ok(text) = std::str::from_utf8(raw) {
        return Ok(text.into());
    }
    if let Some(text) = encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(raw) {
        return Ok(text);
    }
    Ok(entry.name()?)
}

pub async fn read_requested_member(archive: Option<&Arc<Vec<u8>>>, args: &Value) -> Result<Value> {
    let archive = archive.context("当前会话没有可读取的 ZIP，请先发送文件")?.clone();
    let path = args["path"].as_str().context("请指定 ZIP 中的文件路径")?.to_owned();
    let offset = args.get("offset").map(|n| n.as_u64().context("续读位置必须是非负整数"))
        .transpose()?.unwrap_or(0);
    tokio::task::spawn_blocking(move || read_member(&archive, &path, usize::try_from(offset)?)).await?
}

fn read_member(bytes: &[u8], path: &str, offset: usize) -> Result<Value> {
    let mut archive = ZipIterable::try_new(Cursor::new(bytes), Default::default())?;
    let mut selected = None;
    for entry in archive.files()? {
        let entry = entry?;
        if member_name(&entry)? == path {
            ensure!(selected.is_none(), "ZIP 内有多个完全相同的路径，请重命名后重新发送");
            selected = Some(entry);
        }
    }
    let entry = selected.context("当前 ZIP 中找不到此路径，请使用目录中的完整文件名")?;
    ensure!(entry.is_file() && !entry.is_symlink(), "只能读取 ZIP 内的普通文件");
    ensure!(!entry.encrypted(), "该条目已加密，请发送解密后的文件");
    ensure!(entry.size() <= MAX_MEMBER_BYTES as u64, "包内单个文本文件最多支持 1 MiB");
    let mut cursor = Cursor::new(bytes);
    let file = entry.with_reader(&mut cursor, zip::ZipReadOptions::new().enforce_header_consistency(true))
        .context("无法打开 ZIP 条目，请检查压缩方式和文件完整性")?;
    let mut data = Vec::new();
    file.take(MAX_MEMBER_BYTES as u64 + 1).read_to_end(&mut data).context("无法读取 ZIP 条目")?;
    ensure!(data.len() <= MAX_MEMBER_BYTES, "包内单个文本文件最多支持 1 MiB");
    let text = if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(&data) {
        encoding.decode_without_bom_handling_and_without_replacement(&data[bom..])
    } else if let Ok(text) = std::str::from_utf8(&data) {
        Some(Cow::Borrowed(text))
    } else {
        encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(&data)
    }.context("该文件无法解码为文本")?;
    ensure!(!text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')), "该文件不是可读取的纯文本");
    ensure!(text.is_char_boundary(offset), "续读位置无效，请使用上次返回的 next_offset");
    let end = text.floor_char_boundary((offset + PREVIEW_BYTES).min(text.len()));
    Ok(json!({
        "path": path, "text": &text[offset..end],
        "next_offset": (end < text.len()).then_some(end),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn read_zip_text_by_path_and_continue_at_character_boundaries() -> Result<()> {
        let text = format!("a{}尾", "中".repeat(5_000));
        let gbk = encoding_rs::GBK.encode("另一份说明").0;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in [
            ("甲/说明.txt", text.as_bytes()),
            ("乙/说明.txt", gbk.as_ref()),
            ("空.txt", b"".as_slice()),
            ("图.bin", b"\0\x01"),
        ] {
            writer.start_file(name, options)?;
            writer.write_all(data)?;
        }
        writer.start_file("超大.txt", options)?;
        writer.write_all(&vec![b'x'; MAX_MEMBER_BYTES + 1])?;
        let archive = writer.finish()?.into_inner();
        let first = read_member(&archive, "甲/说明.txt", 0)?;
        let offset = first["next_offset"].as_u64().unwrap() as usize;
        let rest = read_member(&archive, "甲/说明.txt", offset)?;
        assert!(rest["next_offset"].is_null());
        assert_eq!(format!("{}{}", first["text"].as_str().unwrap(), rest["text"].as_str().unwrap()), text);
        assert_eq!(read_member(&archive, "乙/说明.txt", 0)?["text"], "另一份说明");
        assert_eq!(read_member(&archive, "空.txt", 0)?["text"], "");
        for path in ["说明.txt", "图.bin", "超大.txt"] {
            assert!(read_member(&archive, path, 0).is_err());
        }
        assert!(read_member(&archive, "甲/说明.txt", 2).is_err());
        Ok(())
    }

    #[test]
    fn attachment_previews_respect_format_and_size() -> Result<()> {
        let content = "a中".repeat(3_100);
        let file = Attachment::inspect("说明.md", content.as_bytes().to_vec())?;
        let Contents::Text { preview, truncated } = file.contents else {
            panic!("expected text preview");
        };
        assert!(truncated && preview.len() <= PREVIEW_BYTES && content.starts_with(&preview));
        assert!(Attachment::inspect("坏文件.zip", b"not a zip".to_vec()).is_err());
        assert!(matches!(Attachment::inspect("demo.pdf", b"%PDF".to_vec())?.contents, Contents::MetadataOnly));
        assert_eq!(
            disposition_filename("attachment; filename=\"a;b.zip\"").as_deref(),
            Some("a;b.zip")
        );
        Ok(())
    }
}
