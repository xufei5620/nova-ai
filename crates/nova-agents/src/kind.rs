use std::{ffi::OsString, fmt};

use serde_json::{Value, json};

/// 代替智能体自己账号的模型服务。
#[derive(Clone, PartialEq, Eq)]
pub struct Gateway {
    /// 服务的根地址，不带 `/v1`。
    pub url: String,
    pub key: String,
}

/// 密钥不进入调试输出。
impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateway")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// 支持的工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
    Grok,
    DeepSeek,
}

impl AgentKind {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Grok, Self::DeepSeek];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Grok => "Grok Build",
            Self::DeepSeek => "DeepSeek",
        }
    }

    /// 存进数据库的名字。
    pub fn key(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::DeepSeek => "deepseek",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// 每次改文件和运行命令都先询问的模式。两个适配器自己的默认值都会自动放行一部分
    /// 操作，所以新会话必须显式切到这里。
    pub fn ask_mode(self) -> &'static str {
        match self {
            // 后两个没有这个选项，由 Nova 代管，见 `adapt.rs`。
            Self::Claude | Self::Grok | Self::DeepSeek => "default",
            Self::Codex => "read-only",
        }
    }

    /// 能不能临时改用别的模型服务。其余的只能用它们自己的登录或密钥。
    pub fn takes_gateway(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    /// `providers/set` 的参数。只对这个适配器进程有效，不改用户自己的配置文件。
    pub(crate) fn gateway_params(self, gateway: &Gateway) -> Option<Value> {
        let Gateway { url, key } = gateway;
        Some(match self {
            // Claude Code 总会自己带上 Authorization，填在那里的密钥会被盖掉。
            Self::Claude => json!({
                "providerId": "main", "apiType": "anthropic",
                "baseUrl": url, "headers": {"x-api-key": key},
            }),
            Self::Codex => json!({
                "providerId": "openai", "apiType": "openai",
                "baseUrl": format!("{url}/v1"),
                "headers": {"Authorization": format!("Bearer {key}")},
            }),
            Self::Grok | Self::DeepSeek => return None,
        })
    }

    /// 走模型服务时额外的环境变量。适配器用环境变量把密钥交给 Codex，而 Codex 默认会把
    /// 环境变量写进磁盘上的快照，也会传给它运行的命令，所以都关掉。
    pub(crate) fn gateway_env(self) -> Option<(OsString, OsString)> {
        let config = json!({
            "features": {"shell_snapshot": false},
            "shell_environment_policy": {"exclude": ["CODEX_ACP_PROVIDER_HEADER_*"]},
        });
        (self == Self::Codex).then(|| ("CODEX_CONFIG".into(), config.to_string().into()))
    }

    /// 各家的权限方式对应哪一档。没有准确对应的返回 `None`，界面会显示它自己的名字和说明，
    /// 不能把它归到更严的档位里。
    pub fn approval(self, mode: &str) -> Option<Approval> {
        Some(match (self, mode) {
            (Self::Claude | Self::Grok | Self::DeepSeek, "default")
            | (Self::Codex, "read-only") => Approval::Ask,
            (Self::Claude | Self::Grok | Self::DeepSeek, "acceptEdits") => Approval::Edits,
            (Self::Claude, "auto") | (Self::Codex, "agent") => Approval::Judged,
            (Self::Claude | Self::Grok | Self::DeepSeek, "bypassPermissions")
            | (Self::Codex, "agent-full-access") => Approval::Everything,
            _ => return None,
        })
    }

    /// 第一次使用大约要下载多少 MB。`reuse` 表示沿用电脑上已有的命令行程序。
    pub fn download_size(self, reuse: bool) -> u32 {
        let tool = self.tool();
        if reuse { tool.size.1 } else { tool.size.0 }
    }

    /// 怎么下载和启动。新接一家工具时，在这里加一项，再加上名字和权限方式就能用。
    pub(crate) fn tool(self) -> Tool {
        match self {
            Self::Claude => Tool {
                package: "@agentclientprotocol/claude-agent-acp",
                version: "0.120.1",
                script: "dist/index.js",
                args: &[],
                env: &[],
                native: false,
                node: |version| version[0] >= 22,
                cli: Some(Cli {
                    name: "claude",
                    minimum: [2, 1, 327],
                    variable: "CLAUDE_CODE_EXECUTABLE",
                }),
                size: (500, 90),
            },
            Self::Codex => Tool {
                package: "@agentclientprotocol/codex-acp",
                version: "2.18.0",
                script: "dist/index.js",
                args: &[],
                env: &[],
                native: false,
                node: |version| version[0] >= 22,
                cli: Some(Cli {
                    name: "codex",
                    minimum: [0, 166, 0],
                    variable: "CODEX_PATH",
                }),
                size: (500, 20),
            },
            // 直接装各系统的程序包。外层的 @xai-official/grok 会改动用户自己装在 ~/.grok 的程序。
            Self::Grok => Tool {
                package: GROK_PACKAGE,
                version: "1.0.122",
                script: if cfg!(windows) {
                    "bin/grok.exe.br"
                } else {
                    "bin/grok.br"
                },
                args: &[
                    "--permission-mode",
                    "default",
                    "agent",
                    "--no-leader",
                    "--plugin-dir",
                    GUARD,
                    "stdio",
                ],
                env: &[
                    ("GROK_DISABLE_AUTOUPDATER", "1"),
                    // 不沿用用户以前选过的“始终允许”。
                    ("GROK_REMEMBER_TOOL_APPROVALS", "0"),
                ],
                native: true,
                node: |version| version[0] >= 22,
                cli: None,
                size: (65, 65),
            },
            Self::DeepSeek => Tool {
                package: "@deepseek-ai/dsh",
                version: "0.4.0-rc.2",
                script: "lib/bin.js",
                args: &["--profile", "acp", "--patch", GUARD],
                env: &[("DSH_PERMISSION_MODE", "read-only")],
                native: false,
                node: |version| {
                    (version[0] == 24 && version >= [24, 22, 3]) || version >= [26, 13, 1]
                },
                cli: None,
                size: (390, 390),
            },
        }
    }
}

/// 启动参数里代表规则文件位置的占位，见 `guard.rs`。
pub(crate) const GUARD: &str = "{guard}";

const GROK_PACKAGE: &str = if cfg!(all(windows, target_arch = "aarch64")) {
    "@xai-official/grok-win32-arm64"
} else if cfg!(windows) {
    "@xai-official/grok-win32-x64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "@xai-official/grok-darwin-arm64"
} else if cfg!(target_os = "macos") {
    "@xai-official/grok-darwin-x64"
} else if cfg!(target_arch = "aarch64") {
    "@xai-official/grok-linux-arm64"
} else {
    "@xai-official/grok-linux-x64"
};

/// 统一的审批档位，从严到松。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// 改文件、运行命令都先问。
    Ask,
    /// 改文件不用问，运行命令先问。
    Edits,
    /// 由它判断，有风险的才问。
    Judged,
    /// 全部自动，什么都不问。
    Everything,
}

/// 一个 npm 包，里面的程序用 ACP 对话。
pub(crate) struct Tool {
    pub package: &'static str,
    /// 锁定的版本。升级前要重新核对权限方式的名称和审批行为。
    pub version: &'static str,
    /// 包里要运行的脚本，和它的参数。
    pub script: &'static str,
    pub args: &'static [&'static str],
    pub env: &'static [(&'static str, &'static str)],
    /// `script` 是用 brotli 压缩的程序，安装时解压，运行时不需要 Node.js。
    pub native: bool,
    /// 能用哪些版本的 Node.js。
    pub node: fn([u32; 3]) -> bool,
    /// 可以沿用的本机命令行程序，这时不再下载自带的那一份。
    pub cli: Option<Cli>,
    /// 下载大小，单位 MB：完整的，沿用本机程序的。
    pub size: (u32, u32),
}

pub(crate) struct Cli {
    pub name: &'static str,
    pub minimum: [u32; 3],
    /// 告诉适配器程序位置的环境变量。
    pub variable: &'static str,
}
