# 企微助手

Rust 编写的 Windows 托盘应用，通过企业微信私聊连接本机 Codex，提供问答和只读查询。

## 使用

1. 打开 `wecom-code-assistant.exe`。在「助手指令」里写下你希望助手遵循的行为和回答方式，也可以留空直接聊天。
2. 在「连接设置」填写已启用长连接的企微机器人 Bot ID 和 Secret，并选择模型来源。
3. 如需查询本地资料或 Issue，在「助手指令」里声明所需的目录或仓库。没有资料时，仍可以正常聊天。
4. 保存设置，在「服务概览」启动服务。显示「已连接」后，将绑定命令发给企微机器人。绑定后，助手可以接收该账号发来的私聊文字和文件。

关掉窗口会收回到系统托盘。托盘菜单可以启动、停止服务或退出程序。设置在下次启动时生效。如果同一个机器人已经连接到另一套服务，先停止那套服务。

「连接设置」中的开机自启默认开启。登录 Windows 后，应用会在托盘启动。企微和模型配置完整时，会自动启动服务。本机 Codex 模式会等待本机 Codex 就绪。

「概览」底部显示当前版本。点击「检查更新」可查询 [GitHub Releases](https://github.com/Seven-7i/wecom-code-assistant/releases) 的最新正式版。发现新版时可打开发布页下载。发布新版时，先更新 `Cargo.toml` 的版本号，再用同版本的 `vX.Y.Z` 标签创建 GitHub Release 并附上 EXE。

## 连接本机 Codex

打开并登录 Codex 桌面端。程序会自动查找本机 Codex App Server，也可以在高级连接选项里手动选择 `codex.exe`。点击「读取本机模型」可选模型和它支持的思考强度。选择「跟随模型默认」沿用 Codex 的设置。

## 只读资料

在企微私聊里发送 ZIP，可以问「这里面是什么」，也可以追问「说明.txt 里写了什么」。不同子目录里有同名文件时，可以直接指定包内路径，例如 `交付/说明.txt`。助手从内存中按需打开文本条目，根据实际正文回答。

单个附件上限为 32 MiB。ZIP 目录预览最多展示前 200 个条目、合计 12,000 字节的路径。包内单个文本文件解压后上限为 1 MiB，支持 UTF-8、GBK 和带 BOM 的 UTF-16，长文本分段读取。独立发送的 UTF-8 文本附件（如 TXT、Markdown、CSV、JSON）仍提供前 12,000 字节，其他格式提供文件名和大小。

追问默认使用最近收到的附件。发送新文件会替换当前附件，发送 `/新会话` 或重启服务会清除内存中的附件资料。助手不会把下载的原件写入资料目录。

从仅支持目录的版本升级后，已有问答可继续。首次就新上传的 ZIP 提问时，助手会开启具备文件读取工具的模型会话。

在助手指令里写行为说明，然后按需另起一行声明每项资料。多项声明可以放在同一段指令里。

```text
用中文回答，引用资料时给出文件路径。
目录 产品文档 = D:\docs
GitHub 反馈 = owner/repo
GitLab 内部反馈 = https://gitlab.example.com | group/project
```

`目录` 支持普通文件夹和 Git 仓库。查看 Git 历史需要系统能找到 `git.exe`。Issue 支持查询公开仓库，私有仓库可以沿用已保存的令牌或本机 `gh`、`glab` 的登录。资料声明由程序在本机解析。只有从资料里查到的内容才会作为工具结果交给模型。

| 企微命令 | 用途 |
| --- | --- |
| `/帮助` | 查看可用命令 |
| `/资料` | 查看已配置的资料 |
| `/新会话` | 开始新的对话 |
| `/停止` | 中止当前问答 |

## 本地数据

设置、机器人绑定和会话关联保存在 `%LOCALAPPDATA%\WeComCodeAssistant`。Bot Secret 和从旧配置保留的 Issue 令牌经 Windows DPAPI 加密。更换 Bot ID 时需要重新填写 Bot Secret。

## 从源码构建

在 Windows 安装 Rust MSVC 工具链及 Visual Studio C++ Build Tools。

```powershell
cargo test --locked
cargo run --release --locked
```

EXE 位于 `target\release\wecom-code-assistant.exe`，运行时无需安装 Node.js 或 Rust。
