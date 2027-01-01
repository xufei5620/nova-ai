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
