# Nova AI

纯 Rust 编写的 AI 桌面应用，界面使用 [GPUI Kit](https://github.com/longbridge/gpui-kit)，先支持 Windows。

目前可以连接 DeepSeek 或其他 OpenAI 兼容接口聊天，支持重新生成、编辑后重发、代码高亮、会话搜索和明暗主题。会话保存在本机。

## 运行

需要 Rust（版本见 `rust-toolchain.toml`）和 Visual Studio 的“使用 C++ 的桌面开发”组件。

```powershell
cargo run --release -p nova-app
```

首次启动会打开设置页，填写 API 密钥后即可使用。设置环境变量 `NOVA_DEMO=1` 可以改用本地演示模型，不联网。

Linux 上编译还需要 OpenSSL、xkbcommon、Wayland 和 XCB 的开发包。

## 数据

- 会话和设置：`%LOCALAPPDATA%\nova-ai\nova.db`，未加密。
- API 密钥：Windows 凭据管理器，按接口地址分开保存。

## 结构

- `crates/nova-core`：会话状态和后端接口，不依赖界面。
- `crates/nova-providers`：模型接口。
- `crates/nova-store`：本地存储和密钥。
- `crates/nova-app`：界面。
