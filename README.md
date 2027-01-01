# Nova AI

纯 Rust 编写的 AI 桌面应用，界面使用 [GPUI Kit](https://github.com/longbridge/gpui-kit)，先支持 Windows。

目前处于技术验证阶段：只有一个最小聊天窗口，回复来自本地演示模型，不连接任何服务。

## 运行

需要 Rust（版本见 `rust-toolchain.toml`）和 Visual Studio 的“使用 C++ 的桌面开发”组件。

```powershell
cargo run --release -p nova-app
```

## 验收项

- 用微软拼音输入中文：候选窗位置正确，按 Enter 上屏时不会误发送。
- 发送一条消息，长回复流式显示时滚动不卡，向上滚动后不会被拉回底部。
- 点“载入 1000 条消息”，快速滚动不卡。

## 结构

- `crates/nova-core`：会话状态和后端接口，不依赖界面。
- `crates/nova-app`：界面。
