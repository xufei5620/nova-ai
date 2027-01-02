# Nova AI

纯 Rust 编写的 AI 桌面应用，界面使用 [GPUI Kit](https://github.com/longbridge/gpui-kit)，先支持 Windows。

## 功能

- Nova 账号：用邮箱登录后直接使用模型，左下角显示余额，铃铛里看公告和消息。
- 也可以用自己的密钥连接 DeepSeek、OpenAI、Anthropic 和其他 OpenAI 兼容接口，随时切换。
- 填好密钥后自动列出它可以使用的聊天模型，查不到时可以手动填写。
- 流式回复、停止、重新生成、编辑后重发，可以展开思考过程。
- 图片：在左侧“图片”页面按文字或参考图生成图片，可以选厂商、模型、比例、张数，圈出一块来改。在聊天里说“画一张……”也可以。需要接口提供画图模型。
- 视频：在左侧“视频”页面按文字、首帧、尾帧或参考图生成视频。需要接口提供视频模型。
- 添加图片、文本、PDF、Word、Excel 和 PPT 文件：点“+”选择、拖进窗口，或直接粘贴截图。文档在本机读出文字，不需要安装 Office；扫描件和图片里的字也在本机识别（纯 Rust，不联网），哪个模型都能用。
- 长文件整份读完：模型按问题在全文里查找、翻页，表格由本机对全部行筛选和计算。旧版 `.doc`、`.ppt` 还不能读。
- 让 Claude Code、Codex、Grok Build、DeepSeek、WorkBuddy 或 Antigravity 在选定的文件夹里干活：默认每次改文件、运行命令前都要你批准，改动可以按文件查看、撤回、逐行批注。
- 右侧栏不分是哪家 AI，样子都一样：进度、改动、文件、终端、网页，还有不打断主对话的侧边聊天。网页在 Windows 上用系统自带的 WebView2 显示。
- 会话保存在本机，可以搜索、重命名和删除。
- 明暗主题，中文和英文界面。
- 自动更新：后台下载，重启后生效；可以选正式版或测试版。
- 全局快捷键唤起窗口，默认 Ctrl+Shift+Space。

## 运行

需要 Rust（版本见 `rust-toolchain.toml`）和 Visual Studio 的“使用 C++ 的桌面开发”组件。

```powershell
cargo run --release -p nova-app
```

首次启动会打开设置页，填写 API 密钥后即可使用。编译时设置了账号服务时，改为打开登录页，也可以跳过登录、用自己的密钥。设置环境变量 `NOVA_DEMO=1` 可以改用本地的演示内容，不联网。

### Nova 账号

编译时用环境变量 `NOVA_SERVICE_URL` 填写账号服务的根地址，例如 `http://127.0.0.1:8088`。没有设置时，应用里不会出现登录和消息。换域名时，把新地址写在前面，以前的地址用空格隔开写在后面，已经登录的用户就不用重新登录。

- 登录后，发给模型的内容会经过 Nova 的服务，再交给提供模型的第三方公司处理。
- Claude Code 和 Codex 默认也用这个账号，可以在设置里改回它们各自的登录。两种方式都不会改动它们原有的设置。

### Claude Code、Codex 和其他工具

在输入框左下角的“聊天”里改选 Claude Code、Codex、Grok Build、DeepSeek、WorkBuddy 或 Antigravity，再选工作文件夹。

- 不需要自己准备 Node.js 和 Git。第一次使用时点一下下载，应用会从官方来源下载要用的程序或 [ACP](https://agentclientprotocol.com/) 适配器；电脑上没有合适的 Node.js 时，也会从官网下载一份放在自己的文件夹里。
- 电脑上已有够新的 Claude Code 或 Codex 命令行程序时直接使用，否则一起下载。没有使用 Nova 账号时，用你自己的账号登录，应用不经手登录信息。
- Grok Build 用官方程序包 `@xai-official/grok-*`，单独放在 Nova 的文件夹里，不动你自己装的 Grok；登录状态两边共用。
- DeepSeek 用官方的 DeepSeek Harness（`@deepseek-ai/dsh`，预发布版，约 390 MB）。它没有登录，用你在设置里为 DeepSeek 填的密钥；它在只读沙箱里工作，要改动时先申请。
- WorkBuddy 用官方的 CodeBuddy Code（`@tencent-ai/codebuddy-code`，下载约 115 MB，装好约 430 MB），登录时选国内版或国际版。它带后台会话的命令（如 `/bg`）不受审批约束，在 Nova 里不能用；文件夹里自带的 WorkBuddy 设置也不读取。
- Antigravity 用谷歌官方的命令行程序 `agy`（约 340 MB），从谷歌的地址下载并核对，不改动它。它在 Nova 里用单独的设置和会话记录，不带上你在别处配置的规则和 MCP。文件夹里的 `.agents/hooks.json` 会被它直接运行，不会先问，所以不要用它打开来路不明的文件夹。
- 以上四个工具的权限方式由 Nova 代管。就算你在它们或 Claude Code 自己的设置里打开过自动放行，在 Nova 里默认仍然每次都问。
- 模型、思考强度和审批方式在输入框底部，随时可以换。“+”里有文件、计划模式、目标、技能和命令，内容以它们实际提供的为准。
- 工作期间可以继续补充要求。中途换另一家时会开一个新会话，把之前的要求和结果放进输入框，由你看过再发。
- 每一轮改完都写明改了几个文件，可以一键撤回这一轮，或回到更早的一轮之前；你后来自己改的内容会留下，撤回了也能再恢复。命令改的文件也算在内，但命令在文件夹外面做的事撤不回。被 `.gitignore` 忽略的小文件（例如 `.env`）也会在本机留一份，删除对话时一起清掉；被忽略的文件夹和超过 32 MB 的文件不留。
- 改动也可以逐个文件查看和撤回。文件夹不必是 Git 仓库，已有的仓库也不会被改动。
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
installer\pack.ps1 -Version 0.3.0-alpha.1 -Channel beta
```

每次推送后，GitHub Actions 也会生成安装包 `nova-ai-setup`，并真实地试一遍安装、从 0.1 换过来、更新、更新失败和卸载（`installer/test.ps1`）。安装包没有数字签名，Windows 会提示发布者未知。卸载不会删除会话和密钥。

第一次公开发布是 0.3.0。之后不管功能大小，都只加最后一位：0.3.1、0.3.2……还没公开发布时不涨版本号，每次推送生成的安装包用 `-alpha.` 后面的编号区分先后。

发布新版本：

1. 改 `Cargo.toml` 里的 `version` 和 `RELEASE_NOTES.md`。有必须更新的问题时，再把 `installer/min-version.txt` 改成最低可用版本。
2. 推送标签。`v0.3.0-beta.1` 发给测试版用户，`v0.3.0` 发给所有人。

GitHub Releases 里名为“更新清单”的 `feed` 是程序检查更新时读的，不要删除。测试更新时，可以用环境变量 `NOVA_UPDATE_URL` 换成本地服务器。

设了仓库变量 `NOVA_UPDATE_PUBLIC_KEY` 后，发布时还会把文件复制到 Cloudflare R2 和腾讯云 COS（`.github/mirror.sh`），没设某一家的桶就跳过它。程序依次试 R2、COS 和 GitHub。两个镜像上的更新清单带 Ed25519 签名，程序核对不过就换下一处。复制失败时，单独重跑 `mirror` 里失败的那一项。想不发布就检查镜像能不能用，推送 `verify-mirror-1` 这样的标签，只会试传一份小样本。

## 数据

- 会话、附件和设置：`%LOCALAPPDATA%\nova-ai\nova.db`，未加密。
- 各个工具的程序、Node.js 和 Antigravity 的会话记录：`%LOCALAPPDATA%\nova-ai\agents`。
- 审阅用的文件快照：`%LOCALAPPDATA%\nova-ai\snapshots`，删除会话时一起删除。
- 分工时各个 AI 用的副本：`%LOCALAPPDATA%\nova-ai\teams`，删除会话时一起删除。
- API 密钥和 Nova 账号的登录：Windows 凭据管理器，按接口地址分开保存。

## 结构

- `crates/nova-core`：会话状态和后端接口，不依赖界面。
- `crates/nova-documents`：读出 PDF、Office、CSV 和长文本里的文字。
- `crates/nova-ocr`：识别图片里的文字，模型来源见 `crates/nova-ocr/models/README.md`。
- `crates/nova-providers`：模型接口，以及模型查文件、算表格用的工具。
- `crates/nova-agents`：连接 Claude Code、Codex、Grok Build、DeepSeek、WorkBuddy 和 Antigravity，记录文件快照。
- `crates/nova-figure`：可编辑的矢量图，示意图和数据图，不依赖界面。
- `crates/nova-team`：几个 AI 分工的流程、提示词和副本的合并，不依赖界面。
- `crates/nova-harness`：试验中的 Nova 执行器，第一个功能是“看懂一篇论文”。
- `crates/nova-research`：科研和论文的功能，例如不用 AI 的论文检查。
- `crates/nova-store`：本地存储和密钥。
- `crates/nova-tools`：安装、打开独立的 AI 工具，切换它们的官方账号和 Nova。还没有接到界面上。
- `crates/nova-update`：自动更新。
- `crates/nova-app`：界面。
- `installer`：打包和安装测试脚本。

## 商标

界面里的公司标志属于各公司，来源和用途见 `crates/nova-app/assets/brands/README.md`。
