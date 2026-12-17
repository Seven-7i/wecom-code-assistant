# 企微代码助手

用 Rust 编写的 Windows 托盘程序。它接收企业微信机器人私聊消息，调用本机已登录的 Codex，并读取你在设置里添加的项目目录。

## 使用

1. 在 Windows 打开 Codex 桌面端并登录。
2. 双击 `wecom-code-assistant.exe`，填写已启用长连接的企微机器人 Bot ID 和 Secret。
3. 添加一个本地项目，选择目录并保存设置。默认使用本机 Codex 配置。自动查找失败时，可以在设置里选择已安装的 `codex.exe`。
4. 点击「启动服务」。显示「企微已连接」后，把绑定命令复制到机器人私聊中发送。绑定后机器人只接收该账号的私聊文本消息。

关掉设置窗口后，可从系统托盘重新打开设置、停止服务或选择「退出」。退出时程序会先停止服务。运行时修改的设置会在下次启动时生效。

如果另一套服务已使用同一个企微机器人，先停止那套服务再启动本程序，避免长连接互相替换。

## 企微命令

直接发消息可以查本地代码。代码列表、行号读取和搜索在程序内完成，查询 Git 历史需要系统能找到 `git.exe`。

| 命令 | 用途 |
| --- | --- |
| `/帮助` | 显示当前项目和可用命令 |
| `/项目` | 查看已配置的项目 |
| `/项目 项目名` | 切换项目 |
| `/新会话` | 开始当前项目的新会话 |
| `/停止` | 中止当前问答 |
| `/建单 标题` | 在当前项目建单，可换行后附正文。需要单独启用 |

## Issue 设置

每个项目默认关闭 Issue。可选 **GitHub** 或 **GitLab**，并填写对应的仓库全名和访问令牌。在 GitLab 模式下，还需要填 HTTPS 站点地址。启用后可以通过企微询问当前项目的 Issue。需要创建时，另外勾选「允许在企微创建 Issue」，并在私聊中发 `/建单` 命令。

GitHub 的细粒度令牌应限定到目标仓库。查询需要 Issues 读权限，创建需要写权限。访问令牌由 EXE 通过 HTTPS 请求发送给所配置的 Issue 平台。[GitHub Issues API](https://docs.github.com/en/rest/issues/issues) · [GitLab Issues API](https://docs.gitlab.com/api/issues/)

## 本地数据

设置、机器人绑定和会话关联保存在 `%LOCALAPPDATA%\WeComCodeAssistant`。`config.json` 中的 Secret 和访问令牌经 Windows DPAPI 加密，保存后在设置窗口留空可继续使用。如果改换机器人或 Issue 服务，重新填写对应的凭据。

## 构建

在 Windows 上安装 Rust 的 MSVC 工具链和 Visual Studio C++ Build Tools。项目使用 Cargo，运行 EXE 无需安装 Node.js 或 Rust。

```powershell
cargo test --locked
cargo build --release --locked
```

编译产物位于 `target\release\wecom-code-assistant.exe`。
