# Nova AI

纯 Rust 编写的 AI 桌面应用，界面使用 [GPUI Kit](https://github.com/longbridge/gpui-kit)，先支持 Windows。

## 功能

- 用一个 Nova 密钥聊天和编程，不用另外登录 Claude 或 ChatGPT 账号。
- 也可以连接 DeepSeek、OpenAI、Anthropic 和其他 OpenAI 兼容接口，随时切换。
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

首次启动会打开设置页，填写 API 密钥后即可使用。设置环境变量 `NOVA_DEMO=1` 可以改用本地演示模型和演示智能体，不联网。

### 自有服务

设置里的“Nova”指一个自有的模型服务，它要在同一个地址下提供 `/v1/models`、`/v1/chat/completions`、`/v1/messages`（Claude Code 用）和 `/v1/responses`（Codex 用）。地址和显示名称在编译时用环境变量填入，代码里不写：

```powershell
$env:NOVA_SERVICE_URL = "https://example.com"
$env:NOVA_SERVICE_NAME = "Nova"
cargo build --release -p nova-app
```

没填地址时，用户在设置里自己填写。GitHub Actions 读取仓库里同名的变量（Settings → Secrets and variables → Actions → Variables）。

### 智能体

点“新智能体任务”，选 Claude Code 或 Codex，再选工作文件夹。

- 需要 [Node.js](https://nodejs.org/) 22 或更新的版本。第一次使用时，应用会征得同意后从 npm 下载官方的 [ACP](https://agentclientprotocol.com/) 适配器。
- 电脑上已有够新的 Claude Code 或 Codex 命令行程序时直接使用，否则一起下载。设置里填了 Nova 密钥时默认用它，密钥只交给当次启动的适配器，不写进 Claude Code 或 Codex 的配置文件；没填或关掉后，用你自己的账号登录，应用不经手登录信息。
- 审阅和撤销改动需要 [Git](https://git-scm.com/)。文件夹本身不必是 Git 仓库，已有的仓库也不会被改动。
- 智能体以你的身份运行，应用不提供额外的隔离。请只选信任的文件夹，放宽权限前想清楚。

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
- 智能体适配器：`%LOCALAPPDATA%\nova-ai\agents`。
- 审阅用的文件快照：`%LOCALAPPDATA%\nova-ai\snapshots`，删除会话时一起删除。
- API 密钥：Windows 凭据管理器，按接口地址分开保存。

## 结构

- `crates/nova-core`：会话状态和后端接口，不依赖界面。
- `crates/nova-providers`：模型接口。
- `crates/nova-agents`：连接 Claude Code 和 Codex，记录文件快照。
- `crates/nova-store`：本地存储和密钥。
- `crates/nova-update`：自动更新。
- `crates/nova-app`：界面。
- `installer`：打包和安装测试脚本。

## 商标

界面里的公司标志属于各公司，来源和用途见 `crates/nova-app/assets/brands/README.md`。
