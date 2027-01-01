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

/// 支持的编程智能体。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
}

impl AgentKind {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    /// 存进数据库的名字。
    pub fn key(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// 每次改文件和运行命令都先询问的模式。两个适配器自己的默认值都会自动放行一部分
    /// 操作，所以新会话必须显式切到这里。
    pub(crate) fn ask_mode(self) -> &'static str {
        match self {
            Self::Claude => "default",
            Self::Codex => "read-only",
        }
    }

    /// `providers/set` 的参数。只对这个适配器进程有效，不改用户自己的配置文件。
    pub(crate) fn gateway_params(self, gateway: &Gateway) -> Value {
        let Gateway { url, key } = gateway;
        match self {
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
        }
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

    pub(crate) fn package(self) -> &'static str {
        match self {
            Self::Claude => "@agentclientprotocol/claude-agent-acp",
            Self::Codex => "@agentclientprotocol/codex-acp",
        }
    }

    /// 锁定的适配器版本。升级前要重新核对模式名称和审批行为。
    pub(crate) fn package_version(self) -> &'static str {
        match self {
            Self::Claude => "0.120.1",
            Self::Codex => "2.18.0",
        }
    }

    /// 可以复用的本机命令行程序：名字、最低版本、告诉适配器位置的环境变量。
    pub(crate) fn cli(self) -> (&'static str, [u32; 3], &'static str) {
        match self {
            Self::Claude => ("claude", [2, 1, 327], "CLAUDE_CODE_EXECUTABLE"),
            Self::Codex => ("codex", [0, 166, 0], "CODEX_PATH"),
        }
    }
}
