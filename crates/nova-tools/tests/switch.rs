//! 在临时文件夹里走一遍切换，不碰真实的设置。

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};

use nova_tools::{
    Choice, Endpoint, Error, LoginState, Machine, Mode, Rival, Service, Settings, apply, status,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const ACCOUNT: &str =
    r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"official"}}"#;

struct Pc {
    machine: Machine,
    _folder: TempDir,
}

impl Pc {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().to_path_buf();
        fs::create_dir(home.join(".codex")).unwrap();
        fs::create_dir(home.join(".claude")).unwrap();
        let machine = Machine {
            local: home.join("local"),
            store: home.join("local/nova-ai/tools"),
            home,
            env: BTreeMap::new(),
            running: Arc::new(|_| Vec::new()),
        };
        Self {
            machine,
            _folder: folder,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.machine.home.join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn codex(&self, choice: &Choice) -> LoginState {
        apply(&self.machine, Settings::Codex, choice, None)
            .unwrap()
            .login
    }

    fn claude(&self, choice: &Choice) {
        apply(&self.machine, Settings::ClaudeCode, choice, None).unwrap();
    }

    fn claude_env(&self) -> Value {
        serde_json::from_str::<Value>(&self.read(".claude/settings.json")).unwrap()["env"].clone()
    }

    /// 电脑上一共有几份官方登录。
    fn logins(&self) -> usize {
        fn count(folder: &std::path::Path) -> usize {
            fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|path| match path.is_dir() {
                    true => count(&path),
                    false => {
                        usize::from(fs::read_to_string(path).unwrap().contains("access_token"))
                    }
                })
                .sum()
        }
        count(&self.machine.home)
    }
}

fn nova(key: &str) -> Choice {
    Choice::Nova(Endpoint {
        base_url: "https://nova.example/v1/".into(),
        key: key.into(),
        model: None,
    })
}

#[test]
fn codex_goes_to_nova_and_back_without_a_trace() {
    let pc = Pc::new();
    let config =
        "# 我的设置\r\nmodel = \"gpt-5.5\"  # 常用\r\n\r\n[mcp_servers.a]\r\ncommand = \"x\"\r\n";
    pc.write(".codex/config.toml", config);
    pc.write(".codex/auth.json", ACCOUNT);

    assert_eq!(pc.codex(&nova("sk-1")), LoginState::KeptByNova);
    let changed = pc.read(".codex/config.toml");
    assert!(changed.contains("openai_base_url = \"https://nova.example/v1\""));
    assert!(changed.contains("model = \"gpt-5.5\"  # 常用"));
    // 换服务名称会让旧会话从列表里消失。
    assert!(!changed.contains("model_provider"));
    let auth = pc.read(".codex/auth.json");
    assert!(auth.contains("sk-1") && !auth.contains("official"));
    assert_eq!(pc.logins(), 1);
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!((now.mode, now.service), (Mode::Nova, Service::Nova));
    assert!(now.changed.is_empty() && !now.exposed && !now.interrupted);

    // 换一把密钥，再来回切。
    pc.codex(&nova("sk-2"));
    assert!(pc.read(".codex/auth.json").contains("sk-2"));
    assert_eq!(pc.codex(&Choice::Official), LoginState::Account);
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
    assert_eq!(pc.read(".codex/config.toml"), config);
    pc.codex(&nova("sk-2"));
    assert_eq!(pc.codex(&Choice::Keep), LoginState::Account);
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
    assert_eq!(pc.read(".codex/config.toml"), config);
    assert_eq!(pc.logins(), 1);
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!((now.mode, now.service), (Mode::Keep, Service::Official));
}

#[test]
fn a_new_computer_ends_up_empty_again() {
    let pc = Pc::new();
    pc.codex(&nova("sk-1"));
    pc.claude(&nova("sk-1"));
    assert_eq!(pc.codex(&Choice::Keep), LoginState::Missing);
    pc.claude(&Choice::Keep);
    for name in [
        ".codex/config.toml",
        ".codex/auth.json",
        ".claude/settings.json",
    ] {
        assert!(!pc.path(name).exists(), "{name}");
    }
}

#[test]
fn takes_over_a_third_party_service_and_gives_it_back() {
    let pc = Pc::new();
    let config = r#"model_provider = "custom"
model = "deepseek-v4"

[model_providers.custom]
name = "custom"
base_url = "https://other.example/v1"
experimental_bearer_token = "sk-other"
http_headers = { "x-secret" = "other" }
"#;
    let auth = r#"{"OPENAI_API_KEY":"sk-other"}"#;
    pc.write(".codex/config.toml", config);
    pc.write(".codex/auth.json", auth);
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!(
        now.service,
        Service::Other("https://other.example/v1".into())
    );

    pc.codex(&nova("sk-1"));
    let changed = pc.read(".codex/config.toml");
    // 服务名称不变，原来那家的密钥不会发给 Nova。
    assert!(changed.contains("model_provider = \"custom\""));
    assert!(changed.contains("https://nova.example/v1"));
    assert!(
        !changed.contains("other\"") && !changed.contains("deepseek"),
        "{changed}"
    );

    assert_eq!(pc.codex(&Choice::Official), LoginState::Missing);
    let changed = pc.read(".codex/config.toml");
    assert!(!changed.contains("model_provider ="), "{changed}");
    assert_eq!(
        status(&pc.machine, Settings::Codex).unwrap().service,
        Service::Official
    );
    // 在官方状态下登录，恢复原样时不能和第三方地址放在一起。
    pc.write(".codex/auth.json", ACCOUNT);
    pc.codex(&Choice::Keep);
    assert_eq!(pc.read(".codex/config.toml"), config);
    assert_eq!(pc.read(".codex/auth.json"), auth);
    assert_eq!(pc.logins(), 1);
    assert_eq!(pc.codex(&Choice::Official), LoginState::Account);
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
}

#[test]
fn refuses_while_codex_is_open() {
    let mut pc = Pc::new();
    pc.write(".codex/auth.json", ACCOUNT);
    pc.machine.running = Arc::new(|_| vec!["ChatGPT".into()]);
    let result = apply(&pc.machine, Settings::Codex, &nova("sk-1"), None);
    assert!(matches!(result, Err(Error::Running(_))));
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
    assert!(!pc.path(".codex/config.toml").exists());
    // 没有要改的，就不用让用户退出。
    pc.codex(&Choice::Keep);
}

#[test]
fn reports_changes_made_by_others_and_repairs_on_request() {
    let pc = Pc::new();
    pc.write(".codex/config.toml", "model = \"gpt-5.5\"\n");
    pc.write(".codex/auth.json", ACCOUNT);
    pc.codex(&nova("sk-1"));

    // 别的软件只加了自己的内容，不算改掉 Nova 的。
    let ours = pc.read(".codex/config.toml");
    pc.write(
        ".codex/config.toml",
        &format!("{ours}\n[projects.a]\ntrust_level = \"trusted\"\n"),
    );
    assert!(
        status(&pc.machine, Settings::Codex)
            .unwrap()
            .changed
            .is_empty()
    );

    let other = ours.replace("https://nova.example/v1", "http://127.0.0.1:15721/v1");
    pc.write(
        ".codex/config.toml",
        &format!("{other}\n[projects.a]\ntrust_level = \"trusted\"\n"),
    );
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!(now.changed, ["openai_base_url"]);
    assert!(matches!(now.service, Service::Local(_)));
    assert_eq!(now.rivals.managing, Some(Rival::CcSwitch));

    pc.codex(&nova("sk-1"));
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert!(now.changed.is_empty());
    // 恢复原样时，别人改的和加的都留着，但官方登录不跟着交出去。
    assert_eq!(pc.codex(&Choice::Keep), LoginState::KeptByNova);
    let text = pc.read(".codex/config.toml");
    assert!(
        text.contains("15721") && text.contains("[projects.a]"),
        "{text}"
    );
    assert!(!text.contains("nova.example"));
    assert!(!pc.path(".codex/auth.json").exists());
    assert_eq!(pc.codex(&Choice::Official), LoginState::Account);
    assert!(!pc.read(".codex/config.toml").contains("15721"));
    assert_eq!(pc.logins(), 1);
}

#[test]
fn warns_when_the_user_signs_in_again_while_on_nova() {
    let pc = Pc::new();
    pc.write(".codex/auth.json", ACCOUNT);
    pc.codex(&nova("sk-1"));
    let newer = ACCOUNT.replace("chatgpt\",", "chatgpt\",\"last_refresh\":\"new\",");
    pc.write(".codex/auth.json", &newer);
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert!(now.exposed);
    assert_eq!(now.changed, ["auth.json"]);
    pc.codex(&nova("sk-1"));
    assert!(!status(&pc.machine, Settings::Codex).unwrap().exposed);
    // 放回去的是后来那次登录。
    pc.codex(&Choice::Official);
    assert_eq!(pc.read(".codex/auth.json"), newer);
}

#[test]
fn a_login_in_the_credential_store_is_left_there() {
    let pc = Pc::new();
    let config = "cli_auth_credentials_store = \"keyring\"\n";
    pc.write(".codex/config.toml", config);
    pc.codex(&nova("sk-1"));
    assert!(
        pc.read(".codex/config.toml")
            .contains("cli_auth_credentials_store = \"file\"")
    );
    assert_eq!(pc.codex(&Choice::Official), LoginState::Keyring);
    assert_eq!(pc.read(".codex/config.toml"), config);
    assert!(!pc.path(".codex/auth.json").exists());
}

#[test]
fn rolls_back_when_the_settings_cannot_be_written() {
    let pc = Pc::new();
    pc.write(".codex/auth.json", ACCOUNT);
    // 占住临时文件的名字，写设置时就会失败。
    let blocker = pc.path(&format!(".codex/config.toml.nova-{}", std::process::id()));
    fs::create_dir(&blocker).unwrap();
    let result = apply(&pc.machine, Settings::Codex, &nova("sk-1"), None);
    assert!(matches!(result, Err(Error::Io(_))));
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
    fs::remove_dir(&blocker).unwrap();
    let now = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!((now.mode, now.interrupted), (Mode::Keep, false));
}

#[test]
fn recovers_after_being_killed_halfway() {
    let pc = Pc::new();
    pc.write(".codex/config.toml", "model = \"gpt-5.5\"\n");
    pc.write(".codex/auth.json", ACCOUNT);
    pc.codex(&nova("sk-1"));
    // 登录已经收好，设置还没写，程序就被结束了。
    let state = pc.machine.store.join("codex-state.json");
    let text = fs::read_to_string(&state).unwrap();
    fs::write(
        &state,
        text.replace("\"pending\": false", "\"pending\": true"),
    )
    .unwrap();
    pc.write(".codex/config.toml", "model = \"gpt-5.5\"\n");
    fs::remove_file(pc.path(".codex/auth.json")).unwrap();
    assert!(status(&pc.machine, Settings::Codex).unwrap().interrupted);
    assert_eq!(pc.codex(&Choice::Keep), LoginState::Account);
    assert_eq!(pc.read(".codex/config.toml"), "model = \"gpt-5.5\"\n");
}

#[test]
fn language_works_without_switching_the_service() {
    let pc = Pc::new();
    pc.write(".codex/auth.json", ACCOUNT);
    apply(&pc.machine, Settings::Codex, &Choice::Keep, Some("zh-CN")).unwrap();
    assert!(
        pc.read(".codex/config.toml")
            .contains("localeOverride = \"zh-CN\"")
    );
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
    apply(&pc.machine, Settings::Codex, &nova("sk-1"), Some("zh-CN")).unwrap();
    assert!(pc.read(".codex/config.toml").contains("zh-CN"));
    pc.codex(&Choice::Keep);
    assert!(!pc.path(".codex/config.toml").exists());
    assert_eq!(pc.read(".codex/auth.json"), ACCOUNT);
}

#[test]
fn claude_code_keeps_everything_else() {
    let mut pc = Pc::new();
    let settings = "{\n    \"permissions\": {\"allow\": [\"Bash(ls)\"]},\n    \"env\": {\"FOO\": \"1\"},\n    \"model\": \"opus\"\n}";
    pc.write(".claude/settings.json", settings);
    pc.write(".claude/.credentials.json", "official login");
    pc.machine
        .env
        .insert("ANTHROPIC_API_KEY".into(), "sk-ant-system".into());
    pc.claude(&nova("sk-1"));
    assert_eq!(
        pc.claude_env(),
        json!({
            "FOO": "1",
            "ANTHROPIC_BASE_URL": "https://nova.example",
            "ANTHROPIC_AUTH_TOKEN": "sk-1",
            // 不写成空的，系统里的官方密钥会一起发给 Nova。
            "ANTHROPIC_API_KEY": "",
            "ANTHROPIC_CUSTOM_HEADERS": "",
        })
    );
    assert!(
        pc.read(".claude/settings.json")
            .contains("\"model\": \"opus\"")
    );
    let now = status(&pc.machine, Settings::ClaudeCode).unwrap();
    assert_eq!(now.service, Service::Nova);
    assert_eq!(now.variables, ["ANTHROPIC_API_KEY"]);
    pc.claude(&Choice::Keep);
    assert_eq!(pc.read(".claude/settings.json"), settings);
    assert_eq!(pc.read(".claude/.credentials.json"), "official login");
}

#[test]
fn claude_code_returns_to_official_from_another_service() {
    let mut pc = Pc::new();
    let settings = json!({
        "env": {
            "ANTHROPIC_AUTH_TOKEN": "sk-other",
            "ANTHROPIC_MODEL": "glm-5",
            "ANTHROPIC_DEFAULT_OPUS_MODEL": "claude-opus-5-6",
            "KEEP": "1",
        },
        "apiKeyHelper": "other",
    });
    pc.write(".claude/settings.json", &settings.to_string());
    pc.machine
        .env
        .insert("ANTHROPIC_BASE_URL".into(), "https://other.example".into());
    pc.claude(&Choice::Official);
    // 地址是系统里设置的，删不掉，只能写成空的盖住。
    assert_eq!(
        pc.claude_env(),
        json!({
            "ANTHROPIC_DEFAULT_OPUS_MODEL": "claude-opus-5-6",
            "KEEP": "1",
            "ANTHROPIC_BASE_URL": "",
        })
    );
    let now = status(&pc.machine, Settings::ClaudeCode).unwrap();
    assert_eq!(now.service, Service::Official);
    pc.claude(&Choice::Keep);
    assert_eq!(pc.read(".claude/settings.json"), settings.to_string());
}

#[test]
fn leaves_broken_files_and_unsafe_addresses_alone() {
    let pc = Pc::new();
    pc.write(".claude/settings.json", "{ broken");
    let result = apply(&pc.machine, Settings::ClaudeCode, &nova("sk-1"), None);
    assert!(matches!(result, Err(Error::Unreadable { .. })));
    assert_eq!(pc.read(".claude/settings.json"), "{ broken");
    for (url, key) in [
        ("http://nova.example", "sk-1"),
        ("https://nova.example?a=1", "sk-1"),
        ("nova.example", "sk-1"),
        ("https://nova.example", "sk 1"),
        ("https://nova.example", ""),
    ] {
        let choice = Choice::Nova(Endpoint {
            base_url: url.into(),
            key: key.into(),
            model: None,
        });
        let result = apply(&pc.machine, Settings::Codex, &choice, None);
        assert!(matches!(result, Err(Error::Endpoint)), "{url}");
    }
}

#[test]
fn notices_cc_switch() {
    let pc = Pc::new();
    pc.write(
        ".cc-switch/live-state.json",
        r#"{"version":1,"apps":{"claude":{"mode":"proxy","attached":true},"codex":{"mode":"direct"}}}"#,
    );
    pc.write(".cc-switch/codex-login-stash.json", "{}");
    let codex = status(&pc.machine, Settings::Codex).unwrap();
    assert_eq!(codex.rivals.present, [Rival::CcSwitch]);
    assert_eq!(codex.rivals.managing, None);
    assert_eq!(codex.login, LoginState::KeptByCcSwitch);
    let claude = status(&pc.machine, Settings::ClaudeCode).unwrap();
    assert_eq!(claude.rivals.managing, Some(Rival::CcSwitch));
}
