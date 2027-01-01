use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    prelude::*,
    *,
};
use nova_providers::{ConfigError, ProviderConfig};
use nova_store::{Store, load_api_key, save_api_key};

use crate::{model::SharedConfig, theme::ThemeChoice};

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
const DEFAULT_MODEL: &str = "deepseek-flash";
const BASE_URL: &str = "base_url";
const MODEL: &str = "model";
const THEME: &str = "theme";

pub enum SettingsEvent {
    /// 启动时读完了已存的设置，`true` 表示可以直接使用。
    Loaded(bool),
    Saved,
}

pub struct SettingsView {
    store: Store,
    config: SharedConfig,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    theme: ThemeChoice,
    saving: bool,
    error: Option<SharedString>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        store: Store,
        config: SharedConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self {
            store,
            config,
            base_url: cx.new(|cx| InputState::new(window, cx).default_value(DEFAULT_BASE_URL)),
            model: cx.new(|cx| InputState::new(window, cx).default_value(DEFAULT_MODEL)),
            api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("已保存过的可以留空")
            }),
            theme: ThemeChoice::default(),
            saving: false,
            error: None,
        };
        this.load(window, cx);
        cx.observe_window_appearance(window, |this, window, cx| this.theme.apply(window, cx))
            .detach();
        this
    }

    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (url, model) = (self.store.setting(BASE_URL), self.store.setting(MODEL));
        let theme = self.store.setting(THEME);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(key))) = theme.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.theme = ThemeChoice::from_key(&key);
                    this.theme.apply(window, cx);
                });
            }
            let url = url.await.ok().and_then(Result::ok).flatten();
            let model = model.await.ok().and_then(Result::ok).flatten();
            let (url, model) = (
                url.unwrap_or_else(|| DEFAULT_BASE_URL.into()),
                model.unwrap_or_else(|| DEFAULT_MODEL.into()),
            );
            let key_url = url.clone();
            let key = cx
                .background_spawn(async move { load_api_key(&key_url) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.base_url
                    .update(cx, |input, cx| input.set_value(url.clone(), window, cx));
                this.model
                    .update(cx, |input, cx| input.set_value(model.clone(), window, cx));
                match key {
                    Ok(Some(key)) => {
                        *this.config.borrow_mut() = ProviderConfig::new(&url, &model, &key).ok();
                    }
                    Ok(None) => {}
                    Err(error) => this.error = Some(format!("读不出已存的密钥：{error}").into()),
                }
                cx.emit(SettingsEvent::Loaded(this.config.borrow().is_some()));
                cx.notify();
            });
        })
        .detach();
    }

    fn set_theme(&mut self, theme: ThemeChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = theme;
        theme.apply(window, cx);
        drop(self.store.set_setting(THEME, theme.key().into()));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                        load_api_key(&key_url).map_err(|e| format!("读不出已存的密钥：{e}"))?
                    } else {
                        Some(typed.clone())
                    };
                    let key = key.ok_or_else(|| ConfigError::EmptyKey.to_string())?;
                    let config = ProviderConfig::new(&key_url, &key_model, &key)
                        .map_err(|e| e.to_string())?;
                    if !typed.is_empty() {
                        save_api_key(&key_url, &typed).map_err(|e| format!("密钥没有存上：{e}"))?;
                    }
                    Ok::<_, String>(config)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(config) => {
                        *this.config.borrow_mut() = Some(config);
                        drop(this.store.set_setting(BASE_URL, url));
                        drop(this.store.set_setting(MODEL, model));
                        // 输入框里不留密钥。
                        this.api_key
                            .update(cx, |input, cx| input.set_value("", window, cx));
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
        let content = div()
            .p_8()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(560.))
            .child(div().text_xl().child("外观"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(ThemeChoice::ALL.into_iter().map(|theme| {
                        Button::new(theme.key())
                            .label(theme.label())
                            .selected(theme == self.theme)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_theme(theme, window, cx)
                            }))
                    })),
            )
            .child(div().text_xl().child("模型设置"))
            .child(field("接口地址", Input::new(&self.base_url)))
            .child(field("模型名称", Input::new(&self.model)))
            .child(field("API 密钥", Input::new(&self.api_key)))
            .child(
                div().text_sm().text_color(cx.theme().muted_foreground).child(
                    "默认使用 DeepSeek，也可以填其他 OpenAI 兼容接口。密钥只存在系统凭据管理器里。",
                ),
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
                        .label(if self.saving { "正在保存…" } else { "保存" })
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            );
        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(content)
    }
}
