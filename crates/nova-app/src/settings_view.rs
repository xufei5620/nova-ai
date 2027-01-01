use std::collections::BTreeMap;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_providers::{ConfigError, ProviderConfig};
use nova_store::{Store, load_api_key, save_api_key};

use crate::{
    hotkey::{HotkeyChoice, Hotkeys},
    language::LanguageChoice,
    model::{Provider, SharedModels},
    theme::ThemeChoice,
};

const PROVIDER: &str = "provider";
const THEME: &str = "theme";
const LANGUAGE: &str = "language";
const HOTKEY: &str = "hotkey";
/// 只支持一个接口时用的设置名，只读不写。
const OLD_BASE_URL: &str = "base_url";
const OLD_MODEL: &str = "model";

pub enum SettingsEvent {
    /// 启动时读完了已存的设置，`true` 表示可以直接使用。
    Loaded(bool),
    Saved,
    LanguageChanged,
}

#[derive(Clone)]
struct Saved {
    url: String,
    model: String,
}

pub struct SettingsView {
    store: Store,
    models: SharedModels,
    /// 表单正在编辑的提供商，不一定是正在使用的。
    provider: Provider,
    saved: BTreeMap<Provider, Saved>,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    theme: ThemeChoice,
    language: LanguageChoice,
    hotkey: HotkeyChoice,
    hotkeys: Hotkeys,
    hotkey_taken: bool,
    saving: bool,
    error: Option<SharedString>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

fn key_placeholder() -> &'static str {
    tr("已保存过的可以留空", "Leave blank to keep the saved key")
}

fn key_unreadable(error: impl std::fmt::Display) -> String {
    format!(
        "{}: {error}",
        tr("读不出已存的密钥", "Cannot read the saved key")
    )
}

async fn read(store: &Store, key: &str) -> Option<String> {
    store.setting(key).await.ok().and_then(Result::ok).flatten()
}

impl SettingsView {
    pub fn new(
        store: Store,
        models: SharedModels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let provider = Provider::default();
        let this = Self {
            store,
            models,
            provider,
            saved: BTreeMap::new(),
            base_url: cx
                .new(|cx| InputState::new(window, cx).default_value(provider.default_url())),
            model: cx.new(|cx| InputState::new(window, cx).default_value(provider.default_model())),
            api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(key_placeholder())
            }),
            theme: ThemeChoice::default(),
            language: LanguageChoice::default(),
            hotkey: HotkeyChoice::default(),
            hotkeys: Hotkeys::default(),
            hotkey_taken: false,
            saving: false,
            error: None,
        };
        this.load(window, cx);
        cx.observe_window_appearance(window, |this, window, cx| this.theme.apply(window, cx))
            .detach();
        this
    }

    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let theme = ThemeChoice::from_key(&read(&store, THEME).await.unwrap_or_default());
            let language =
                LanguageChoice::from_key(&read(&store, LANGUAGE).await.unwrap_or_default());
            let hotkey = HotkeyChoice::from_key(&read(&store, HOTKEY).await.unwrap_or_default());
            let _ = this.update_in(cx, |this, window, cx| {
                this.theme = theme;
                theme.apply(window, cx);
                this.language = language;
                this.apply_language(window, cx);
                this.hotkey = hotkey;
                this.hotkey_taken = !this.hotkeys.set(hotkey);
            });

            let mut saved = BTreeMap::new();
            for provider in Provider::ALL {
                if let (Some(url), Some(model)) = (
                    read(&store, &format!("{}.url", provider.key())).await,
                    read(&store, &format!("{}.model", provider.key())).await,
                ) {
                    saved.insert(provider, Saved { url, model });
                }
            }
            let mut active = read(&store, PROVIDER)
                .await
                .and_then(|key| Provider::from_key(&key));
            if active.is_none()
                && let (Some(url), Some(model)) = (
                    read(&store, OLD_BASE_URL).await,
                    read(&store, OLD_MODEL).await,
                )
            {
                let provider = if url == Provider::DeepSeek.default_url() {
                    Provider::DeepSeek
                } else {
                    Provider::Custom
                };
                saved.insert(provider, Saved { url, model });
                active = Some(provider);
            }
            let to_load = saved.clone();
            let keys = cx
                .background_spawn(async move {
                    to_load
                        .into_iter()
                        .map(|(provider, saved)| (provider, load_api_key(&saved.url)))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let active = active.unwrap_or_default();
                {
                    let mut models = this.models.borrow_mut();
                    models.active = active;
                    for (provider, key) in keys {
                        let Saved { url, model } = &saved[&provider];
                        match key {
                            Ok(Some(key)) => {
                                if let Ok(config) =
                                    ProviderConfig::new(provider.protocol(), url, model, &key)
                                {
                                    models.ready.insert(provider, config);
                                }
                            }
                            Ok(None) => {}
                            Err(error) => this.error = Some(key_unreadable(error).into()),
                        }
                    }
                }
                this.saved = saved;
                this.show_provider(active, window, cx);
                let ready = this.models.borrow().ready.contains_key(&active);
                cx.emit(SettingsEvent::Loaded(ready));
            });
        })
        .detach();
    }

    /// 在表单里显示一个提供商，不影响正在使用的模型。
    fn show_provider(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        self.provider = provider;
        let (url, model) = match self.saved.get(&provider) {
            Some(saved) => (saved.url.clone(), saved.model.clone()),
            None => (
                provider.default_url().into(),
                provider.default_model().into(),
            ),
        };
        for (input, value) in [
            (&self.base_url, url),
            (&self.model, model),
            (&self.api_key, String::new()),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    fn set_theme(&mut self, theme: ThemeChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = theme;
        theme.apply(window, cx);
        drop(self.store.set_setting(THEME, theme.key().into()));
        cx.notify();
    }

    fn apply_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.language.apply(cx);
        self.api_key.update(cx, |input, cx| {
            input.set_placeholder(key_placeholder(), window, cx)
        });
        cx.emit(SettingsEvent::LanguageChanged);
    }

    fn set_language(
        &mut self,
        language: LanguageChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language = language;
        self.error = None;
        self.apply_language(window, cx);
        drop(self.store.set_setting(LANGUAGE, language.key().into()));
    }

    fn set_hotkey(&mut self, hotkey: HotkeyChoice, cx: &mut Context<Self>) {
        self.hotkey = hotkey;
        self.hotkey_taken = !self.hotkeys.set(hotkey);
        drop(self.store.set_setting(HOTKEY, hotkey.key().into()));
        cx.notify();
    }

    /// 换成另一个已经配置好的模型。
    pub fn activate(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        self.models.borrow_mut().active = provider;
        drop(self.store.set_setting(PROVIDER, provider.key().into()));
        self.show_provider(provider, window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.provider;
        let url = self
            .base_url
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let model = self.model.read(cx).value().trim().to_string();
        let typed = self.api_key.read(cx).value().trim().to_string();
        (self.saving, self.error) = (true, None);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (key_url, key_model) = (url.clone(), model.clone());
            let result = cx
                .background_spawn(async move {
                    let key = if typed.is_empty() {
                        load_api_key(&key_url).map_err(key_unreadable)?
                    } else {
                        Some(typed.clone())
                    };
                    let key = key.ok_or_else(|| ConfigError::EmptyKey.to_string())?;
                    let config =
                        ProviderConfig::new(provider.protocol(), &key_url, &key_model, &key)
                            .map_err(|e| e.to_string())?;
                    if !typed.is_empty() {
                        save_api_key(&key_url, &typed).map_err(|e| {
                            format!("{}: {e}", tr("密钥没有存上", "The key was not saved"))
                        })?;
                    }
                    Ok::<_, String>(config)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(config) => {
                        this.models.borrow_mut().ready.insert(provider, config);
                        for (name, value) in [("url", &url), ("model", &model)] {
                            let key = format!("{}.{name}", provider.key());
                            drop(this.store.set_setting(&key, value.clone()));
                        }
                        this.saved.insert(provider, Saved { url, model });
                        // 重新填表，输入框里不留密钥。
                        this.activate(provider, window, cx);
                        cx.emit(SettingsEvent::Saved);
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, input: Input| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label)
                .child(input.aria_label(label))
        };
        let heading = |text: &'static str| div().text_xl().child(text);
        let choices = || div().flex().flex_wrap().gap_2();
        let content = div()
            .p_8()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(560.))
            .child(heading(tr("模型", "Model")))
            .child(
                choices().children(Provider::ALL.into_iter().map(|provider| {
                    Button::new(provider.key())
                        .label(provider.label())
                        .selected(provider == self.provider)
                        .disabled(self.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.error = None;
                            this.show_provider(provider, window, cx)
                        }))
                })),
            )
            .child(field(
                tr("接口地址", "API address"),
                Input::new(&self.base_url),
            ))
            .child(field(tr("模型名称", "Model name"), Input::new(&self.model)))
            .child(field(tr("API 密钥", "API key"), Input::new(&self.api_key)))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.provider == Provider::Custom {
                        tr(
                            "可以填任何 OpenAI 兼容接口。密钥只存在系统凭据管理器里。",
                            "Any OpenAI-compatible API works. Keys are stored only in the system credential manager.",
                        )
                    } else {
                        tr(
                            "密钥只存在系统凭据管理器里。",
                            "Keys are stored only in the system credential manager.",
                        )
                    }),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
            )
            .child(
                div().child(
                    Button::new("save-settings")
                        .primary()
                        .label(if self.saving {
                            tr("正在保存…", "Saving…")
                        } else {
                            tr("保存并使用", "Save and use")
                        })
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            )
            .child(heading(tr("外观", "Appearance")))
            .child(
                choices().children(ThemeChoice::ALL.into_iter().map(|theme| {
                    Button::new(("theme", theme as usize))
                        .label(theme.label())
                        .selected(theme == self.theme)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_theme(theme, window, cx)
                        }))
                })),
            )
            .child(heading(tr("语言", "Language")))
            .child(
                choices().children(LanguageChoice::ALL.into_iter().map(|language| {
                    Button::new(("language", language as usize))
                        .label(language.label())
                        .selected(language == self.language)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_language(language, window, cx)
                        }))
                })),
            )
            .child(heading(tr("全局快捷键", "Global shortcut")))
            .child(
                choices().children(HotkeyChoice::ALL.into_iter().map(|hotkey| {
                    Button::new(("hotkey", hotkey as usize))
                        .label(hotkey.label())
                        .selected(hotkey == self.hotkey)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_hotkey(hotkey, cx)))
                })),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(if self.hotkey_taken {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(if self.hotkey_taken {
                        tr(
                            "这个快捷键已被其他程序占用，请换一个。",
                            "Another app already uses this shortcut. Pick a different one.",
                        )
                    } else {
                        tr(
                            "Nova AI 运行时，在任何程序里按下都能唤起窗口，再按一次收起。",
                            "While Nova AI is running, press it in any app to show the window, and again to hide it.",
                        )
                    }),
            );
        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext, base::Root};
    use nova_store::Store;

    use super::{Provider, SettingsView};

    /// 上一版只有一个接口，升级后要还在，并且仍是当前模型。
    #[gpui_kit::test]
    fn keeps_the_old_single_provider_settings(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Store::in_memory().unwrap();
        drop(store.set_setting("base_url", "https://example.invalid/v1".into()));
        drop(store.set_setting("model", "旧模型".into()));
        let mut view = None;
        cx.add_window(|window, cx| {
            let settings = cx.new(|cx| SettingsView::new(store, Default::default(), window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, cx)
        });
        let view = view.unwrap();
        for _ in 0..200 {
            cx.run_until_parked();
            if view.read_with(cx, |view, _| !view.saved.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        view.read_with(cx, |view, cx| {
            assert_eq!(view.provider, Provider::Custom);
            assert_eq!(view.models.borrow().active, Provider::Custom);
            assert_eq!(view.model.read(cx).value(), "旧模型");
        });
    }
}
