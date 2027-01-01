# Nova AI

纯 Rust 编写的 AI 桌面应用，界面使用 [GPUI Kit](https://github.com/longbridge/gpui-kit)，先支持 Windows。

## 功能

- 连接 DeepSeek、OpenAI、Anthropic 和其他 OpenAI 兼容接口，随时切换。
- 填好密钥后自动列出它可以使用的聊天模型，查不到时可以手动填写。
- 流式回复、停止、重新生成、编辑后重发，可以展开思考过程。
- 添加图片和文本文件：点“+”选择、拖进窗口，或直接粘贴截图。
- 让 Claude Code 或 Codex 在选定的文件夹里干活：默认每次改文件、运行命令前都要你批准，改动可以按文件查看、撤销、逐行批注。
- 会话保存在本机，可以搜索、重命名和删除。
- 明暗主题，中文和英文界面。
- 自动更新：后台下载，重启后生效；可以选正式版或测试版。
- 全局快捷键唤起窗口，默认 Ctrl+Shift+Space。

## 运行

需要 Rust（版本见 `rust-toolchain.toml`）和 Visual Studio 的“使用 C++ 的桌面开发”组件。

```powershell
cargo run --release -p nova-app
```

首次启动会打开设置页，填写 API 密钥后即可使用。设置环境变量 `NOVA_DEMO=1` 可以改用本地的演示内容，不联网。

### Claude Code 和 Codex

在输入框左下角的“聊天”里改选 Claude Code 或 Codex，再选工作文件夹。

- 不需要自己准备 Node.js 和 Git。第一次使用时点一下下载，应用会从 npm 下载官方的 [ACP](https://agentclientprotocol.com/) 适配器；电脑上没有合适的 Node.js 时，也会从官网下载一份放在自己的文件夹里。
- 电脑上已有够新的 Claude Code 或 Codex 命令行程序时直接使用，否则一起下载。使用你自己的账号登录，应用不经手登录信息。
- 模型、思考强度和审批方式在输入框底部，随时可以换。“+”里有文件、计划模式、目标、技能和命令，内容以它们实际提供的为准。
- 工作期间可以继续补充要求。中途换另一家时会开一个新会话，把之前的要求和结果放进输入框，由你看过再发。
- 改动可以逐个文件查看和撤销。文件夹不必是 Git 仓库，已有的仓库也不会被改动。
- 它们以你的身份运行，应用不提供额外的隔离。请只选信任的文件夹，放宽审批前想清楚。

### 几个 AI 分工

在同一个位置改选“几个 AI 分工”，再选工作文件夹。

- 可以自动分工：主 AI 先拆任务，几个 AI 同时做，最后由另一家的 AI 检查。也可以自己组队，写清谁负责什么、谁来检查。只有一家可用时也能做，但会说明检查的人和做的人是同一家。
- 每个 AI 都在自己的一份副本里改，做完自动合到一起。两个 AI 改了同一处时，由后完成的那个处理。全程不需要 Git。
- 你的文件夹在点“放进我的文件夹”之前不会变，放进去之后也可以撤回。
- 在副本里改普通文件不再逐个询问，运行命令等其他操作仍然要你同意。
- 被 `.gitignore` 忽略的文件和超过 32 MB 的文件不会放进副本，用到它们的检查可能做不了。

Linux 上编译还需要 OpenSSL、xkbcommon、Wayland 和 XCB 的开发包。

## 安装包和发布

安装包和更新用 [Velopack](https://docs.velopack.io) 生成，需要 .NET SDK：

```powershell
dotnet tool install -g vpk --version 1.2.161
installer\pack.ps1 -Version 0.2.0-alpha.1 -Channel beta
```

每次推送后，GitHub Actions 也会生成安装包 `nova-ai-setup`，并真实地试一遍安装、从 0.1 换过来、更新、更新失败和卸载（`installer/test.ps1`）。安装包没有数字签名，Windows 会提示发布者未知。卸载不会删除会话和密钥。

发布新版本：

1. 改 `Cargo.toml` 里的 `version` 和 `RELEASE_NOTES.md`。有必须更新的问题时，再把 `installer/min-version.txt` 改成最低可用版本。
2. 推送标签。`v0.2.0-beta.1` 发给测试版用户，`v0.2.0` 发给所有人。

GitHub Releases 里名为“更新清单”的 `feed` 是程序检查更新时读的，不要删除。测试更新时，可以用环境变量 `NOVA_UPDATE_URL` 换成本地服务器。

## 数据

- 会话、附件和设置：`%LOCALAPPDATA%\nova-ai\nova.db`，未加密。
- Claude Code、Codex 的适配器和 Node.js：`%LOCALAPPDATA%\nova-ai\agents`。
- 审阅用的文件快照：`%LOCALAPPDATA%\nova-ai\snapshots`，删除会话时一起删除。
- 分工时各个 AI 用的副本：`%LOCALAPPDATA%\nova-ai\teams`，删除会话时一起删除。
- API 密钥：Windows 凭据管理器，按接口地址分开保存。

## 结构

- `crates/nova-core`：会话状态和后端接口，不依赖界面。
- `crates/nova-providers`：模型接口。
- `crates/nova-agents`：连接 Claude Code 和 Codex，记录文件快照。
- `crates/nova-team`：几个 AI 分工的流程、提示词和副本的合并，不依赖界面。
- `crates/nova-store`：本地存储和密钥。
- `crates/nova-update`：自动更新。
- `crates/nova-app`：界面。
- `installer`：打包和安装测试脚本。

## 商标

界面里的公司标志属于各公司，来源和用途见 `crates/nova-app/assets/brands/README.md`。
