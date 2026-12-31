use anyhow::{Context, Result, bail, ensure};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    os::windows::process::CommandExt,
    path::{Component, Path, PathBuf},
};

const NO_WINDOW: u32 = 0x0800_0000;
const MAX_FILE_BYTES: u64 = 1_000_000;

pub fn edit_text(root: &Path, relative: &Path, before: Option<&str>, after: &str) -> Result<()> {
    use std::{io::Write, os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}}};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, ReplaceFileW,
    };

    ensure!(visible(relative) && relative.file_name().is_some(), "文件路径不允许");
    ensure!(after.len() <= MAX_FILE_BYTES as usize && !after.contains('\0'), "只支持不超过 1 MB 的文本");
    let root = root.canonicalize()?;
    let parent = root.join(relative.parent().context("缺少文件目录")?);
    let mut directory_handles = Vec::new();
    for dir in parent.ancestors().take_while(|d| d.starts_with(&root)) {
        let handle = fs::File::options().read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir).context("请选择项目中已存在的目录")?;
        let meta = handle.metadata()?;
        ensure!(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0, "不能通过目录链接修改文件");
        directory_handles.push(handle);
    }
    let file = relative.file_name().unwrap();
    let path = parent.join(file);
    let mut temp = tempfile::NamedTempFile::new_in(&parent)?;
    let Some(before) = before else {
        temp.write_all(after.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&path).context("新建失败，文件可能已经存在")?;
        return Ok(());
    };
    use std::io::Read;
    let original = fs::File::options().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let meta = original.metadata()?;
    ensure!(meta.is_file() && meta.len() <= MAX_FILE_BYTES && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "只支持项目内不超过 1 MB 的普通文件");
    let mut content = String::new();
    (&original).read_to_string(&mut content)?;
    ensure!(!content.contains('\0'), "只支持 UTF-8 文本");
    let offset = content.find(before).context("原文已改变，请重新读取")?;
    ensure!((!before.is_empty() || content.is_empty()) && Some(offset) == content.rfind(before), "请提供唯一的原文片段");
    content.replace_range(offset..offset + before.len(), after);
    ensure!(content.len() <= MAX_FILE_BYTES as usize, "修改后的文件超过 1 MB");
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let src = wide(&temp);
    let dst = wide(&path);
    if unsafe { ReplaceFileW(dst.as_ptr(), src.as_ptr(), std::ptr::null(), 0, std::ptr::null(), std::ptr::null()) } == 0 {
        return Err(std::io::Error::last_os_error()).context("无法替换项目文件");
    }
    Ok(())
}

pub(crate) fn visible(path: &Path) -> bool {
    path.components().all(|component| {
        let Component::Normal(part) = component else {
            return false;
        };
        let part = part.to_string_lossy().to_lowercase();
        !part.ends_with(['.', ' '])
            && !part.contains(':')
            && !matches!(
                part.as_str(),
                ".git"
                    | ".codex"
                    | ".local"
                    | ".aws"
                    | ".ssh"
                    | "node_modules"
                    | "credentials.json"
                    | "auth.json"
            )
            && part != ".env"
            && !part.starts_with(".env.")
            && ![".pem", ".key", ".pfx", ".p12"]
                .iter()
                .any(|extension| part.ends_with(extension))
    })
}

fn safe_file(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        !relative.as_os_str().is_empty() && visible(relative),
        "文件路径不允许"
    );
    let real = root.join(relative).canonicalize().context("找不到文件")?;
    ensure!(
        real.strip_prefix(root).is_ok_and(visible),
        "文件超出项目范围"
    );
    let metadata = fs::metadata(&real)?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_FILE_BYTES,
        "只支持不超过 1 MB 的文本文件"
    );
    Ok(real)
}

fn files(root: &Path) -> impl Iterator<Item = PathBuf> {
    let root = root.to_path_buf();
    let filter_root = root.clone();
    WalkBuilder::new(&root)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .filter_entry(move |entry| entry.path().strip_prefix(&filter_root).is_ok_and(visible))
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(move |entry| entry.path().strip_prefix(&root).ok().map(Path::to_owned))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Arguments {
    file: String,
    prefix: String,
    query: String,
    start_line: Option<usize>,
    lines: Option<usize>,
}

pub fn run(folder: &Path, tool: &str, args: Value) -> Result<Value> {
    let root = folder.canonicalize().context("无法打开项目目录")?;
    let args: Arguments = serde_json::from_value(args).context("代码工具参数无效")?;
    match tool {
        "code_list_files" => Ok(json!(
            files(&root)
                .map(|file| file.to_string_lossy().replace('\\', "/"))
                .filter(|file| file.starts_with(&args.prefix))
                .take(1000)
                .collect::<Vec<_>>()
        )),
        "code_read_file" => {
            let first = args.start_line.unwrap_or(1);
            let count = args.lines.unwrap_or(150);
            ensure!(
                (1..=300).contains(&count) && (1..=1_000_001).contains(&first),
                "读取行号或行数无效"
            );
            let text = fs::read_to_string(safe_file(&root, Path::new(&args.file))?)
                .context("文件不是 UTF-8 文本")?;
            ensure!(!text.contains('\0'), "不支持二进制文件");
            let lines: Vec<_> = text
                .lines()
                .enumerate()
                .skip(first - 1)
                .take(count)
                .map(|(index, line)| {
                    format!(
                        "{}: {}",
                        index + 1,
                        line.chars().take(800).collect::<String>()
                    )
                })
                .collect();
            Ok(json!(lines.join("\n")))
        }
        "code_search" => search(&root, &args.query),
        "code_history" => {
            if !args.file.is_empty() {
                safe_file(&root, Path::new(&args.file))?;
            }
            let scope = if args.file.is_empty() {
                "."
            } else {
                &args.file
            };
            let output = std::process::Command::new("git.exe")
                .creation_flags(NO_WINDOW)
                .current_dir(&root)
                .args([
                    "--no-pager",
                    "log",
                    "-12",
                    "--date=iso-strict",
                    "--format=%h %ad %s",
                    "--",
                    scope,
                ])
                .output()
                .context("无法执行 Git，请确认 git.exe 在 PATH 上")?;
            ensure!(
                output.status.success(),
                "无法读取 Git 历史，请确认目录是 Git 仓库"
            );
            Ok(json!(String::from_utf8_lossy(&output.stdout)))
        }
        _ => bail!("未知代码工具"),
    }
}

fn search(root: &Path, query: &str) -> Result<Value> {
    ensure!(
        !query.is_empty() && query.chars().count() <= 300 && !query.contains(['\r', '\n']),
        "请输入 1–300 字的单行搜索词"
    );
    let mut result = Vec::new();
    for file in files(root) {
        let Ok(path) = safe_file(root, &file) else {
            continue;
        };
        let Ok(handle) = fs::File::open(&path) else {
            continue;
        };
        let mut matches = 0;
        for (index, line) in BufReader::new(handle).lines().enumerate() {
            let Ok(line) = line else {
                break;
            };
            if line.contains('\0') {
                break;
            }
            if !line.contains(query) {
                continue;
            }
            result.push(json!({ "file": file, "line": index + 1, "text": line.chars().take(700).collect::<String>() }));
            if result.len() >= 80 {
                return Ok(json!(result));
            }
            matches += 1;
            if matches >= 5 {
                break;
            }
        }
    }
    Ok(json!(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_searches_only_visible_project_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let folder = temp.path().join("sample");
        fs::create_dir(&folder)?;
        fs::write(folder.join("guide.md"), "first\nneedle\n")?;
        fs::write(folder.join(".env"), "needle\n")?;
        fs::write(temp.path().join("other.md"), "needle\n")?;
        assert!(run(&folder, "code_read_file", json!({ "file": "../other.md" })).is_err());
        assert!(run(&folder, "code_read_file", json!({ "file": ".env" })).is_err());
        assert_eq!(
            run(&folder, "code_search", json!({ "query": "needle" }))?
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            run(
                &folder,
                "code_read_file",
                json!({ "file": "guide.md", "startLine": 2 })
            )?,
            json!("2: needle")
        );
        Ok(())
    }
}
