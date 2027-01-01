/// 支持的工具。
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
    pub fn ask_mode(self) -> &'static str {
        match self {
            Self::Claude => "default",
            Self::Codex => "read-only",
        }
    }

    /// 各家的权限方式对应哪一档。没有准确对应的返回 `None`，界面会显示它自己的名字和说明，
    /// 不能把它归到更严的档位里。
    pub fn approval(self, mode: &str) -> Option<Approval> {
        Some(match (self, mode) {
            (Self::Claude, "default") | (Self::Codex, "read-only") => Approval::Ask,
            (Self::Claude, "acceptEdits") => Approval::Edits,
            (Self::Claude, "auto") | (Self::Codex, "agent") => Approval::Judged,
            (Self::Claude, "bypassPermissions") | (Self::Codex, "agent-full-access") => {
                Approval::Everything
            }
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
                node: |version| version[0] >= 22,
                cli: Some(Cli {
                    name: "codex",
                    minimum: [0, 166, 0],
                    variable: "CODEX_PATH",
                }),
                size: (500, 20),
            },
        }
    }
}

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

/// 一个 npm 包，里面的脚本用 ACP 对话。
pub(crate) struct Tool {
    pub package: &'static str,
    /// 锁定的版本。升级前要重新核对权限方式的名称和审批行为。
    pub version: &'static str,
    /// 包里要运行的脚本，和它的参数。
    pub script: &'static str,
    pub args: &'static [&'static str],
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
