use crate::choice::Choice as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        select::{SearchableVec, Select, SelectEvent, SelectState},
    },
    prelude::*,
    *,
};
use nova_core::tr;
use nova_providers::{ModelList, ProviderConfig, RequestError, list_models};
use nova_store::{Store, delete_api_key, load_api_key, save_api_key};

use crate::{
    account,
    hotkey::{HotkeyChoice, Hotkeys},
    language::LanguageChoice,
    model::{Provider, SharedModels},
    theme::ThemeChoice,
    tools_view::ToolsView,
};

const PROVIDER: &str = "provider";
/// 画图用的提供商和模型，中间用 `/` 隔开。
const DRAWING: &str = "drawing";
const THEME: &str = "theme";
const LANGUAGE: &str = "language";
const HOTKEY: &str = "hotkey";
/// Claude Code 和 Codex 不用 Nova 账号时存为 `off`。
const AGENTS: &str = "nova.agents";
/// 只支持一个接口时用的设置名，只读不写。
const OLD_BASE_URL: &str = "base_url";
const OLD_MODEL: &str = "model";

pub enum SettingsEvent {
    /// 启动时读完了已存的设置。
    Loaded,
    Saved,
    LanguageChanged,
    /// 查到了某个提供商可用的模型。
    ModelsListed,
    /// Claude Code 和 Codex 改用或不再用 Nova 账号。
    AgentLoginChanged,
}

/// 表单里的接口和密钥可以使用哪些模型。
enum Listing {
    /// 还没有密钥可以用来查询。
    Idle,
    Loading,
    Ready(ModelList),
    Failed(RequestError),
}

/// 密钥输入停顿这么久后开始查询。
const TYPING_PAUSE: Duration = Duration::from_millis(800);

type ModelSelect = SelectState<SearchableVec<SharedString>>;

#[derive(Clone)]
struct Saved {
    url: String,
    model: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Tools,
}

/// 窗口比这窄时，页面的切换放到上面，把宽度留给内容。
const WIDE: Pixels = px(1000.);

pub struct SettingsView {
    page: Page,
    /// 一直留着，离开设置后下载也继续。
    tools: Entity<ToolsView>,
    store: Store,
    models: SharedModels,
    /// 表单正在编辑的提供商，不一定是正在使用的。
    provider: Provider,
    saved: BTreeMap<Provider, Saved>,
    /// 用户选择了直连、不走系统代理的提供商。
    direct: BTreeSet<Provider>,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    /// 可用模型的下拉框。选中后写入 `model`，保存时只看 `model`。
    model_select: Entity<ModelSelect>,
    listing: Listing,
    /// 有列表时也手动填写模型名称。
    manual: bool,
    /// 正在进行的查询，换成新的会取消旧的。
    lookup: Option<Task<()>>,
    theme: ThemeChoice,
    language: LanguageChoice,
    hotkey: HotkeyChoice,
    hotkeys: Hotkeys,
    hotkey_taken: bool,
    saving: bool,
    error: Option<SharedString>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

pub fn direct_key(provider: Provider) -> String {
    format!("{}.direct", provider.key())
}

pub fn model_key(provider: Provider) -> String {
    format!("{}.model", provider.key())
}

/// 直连之前要让用户知道的事。
pub fn direct_warning() -> &'static str {
    tr(
        "直连不经过 VPN 或代理，模型服务会看到你的真实网络地址。",
        "A direct connection skips your VPN or proxy, so the service sees your real network address.",
    )
}

fn key_placeholder(saved: bool) -> &'static str {
    match saved {
        true => tr(
            "已经存好，留空就继续用它",
            "Saved. Leave blank to keep using it",
        ),
        false => tr("把密钥粘贴到这里", "Paste your key here"),
    }
}

fn key_unreadable(error: impl std::fmt::Display) -> String {
    format!(
        "{}: {error}",
        tr("读不出已存的密钥", "Cannot read the saved key")
    )
}

pub async fn read(store: &Store, key: &str) -> Option<String> {
    store.setting(key).await.ok().and_then(Result::ok).flatten()
}

impl SettingsView {
    /// 正在装 AI 工具，这时不要自动重启。
    pub fn is_installing(&self, cx: &App) -> bool {
        self.tools.read(cx).is_busy()
    }

    fn open_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        if page == Page::Tools {
            self.tools.update(cx, |tools, cx| tools.refresh(cx));
        }
        cx.notify();
    }

    fn pages(&self, wide: bool, cx: &mut Context<Self>) -> Div {
        let pages = [
            (
                Page::General,
                IconName::Settings,
                tr("常规和模型", "General"),
            ),
            (
                Page::Tools,
                IconName::LayoutDashboard,
                tr("AI 工具", "AI tools"),
            ),
        ];
        div()
            .flex()
            .gap_1()
            .map(|this| match wide {
                true => this.flex_col().w(px(150.)).flex_none().pt_8().pl_4(),
                // 内容从下面滚过去，要有一条线隔开。
                false => this
                    .flex_none()
                    .py_3()
                    .px_8()
                    .border_b_1()
                    .border_color(cx.theme().border),
            })
            .children(pages.map(|(page, icon, label)| {
                Button::new(("settings-page", page as usize))
                    .ghost()
                    .justify_start()
                    .selected(self.page == page)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(icon).small())
                            .child(label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_page(page, cx)))
            }))
    }

    pub fn new(
        store: Store,
        models: SharedModels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let provider = Provider::default();
        let folder = crate::data_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("nova-ai"))
            .join("tools");
        let mut this = Self {
            page: Page::General,
            tools: cx.new(|cx| ToolsView::new(folder, cx)),
            store,
            models,
            provider,
            saved: BTreeMap::new(),
            direct: BTreeSet::new(),
            base_url: cx
                .new(|cx| InputState::new(window, cx).default_value(provider.default_url())),
            model: cx.new(|cx| InputState::new(window, cx).default_value(provider.default_model())),
            api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(key_placeholder(false))
            }),
            model_select: cx.new(|cx| {
                SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
            }),
            listing: Listing::Idle,
            manual: false,
            lookup: None,
            theme: ThemeChoice::default(),
            language: LanguageChoice::default(),
            hotkey: HotkeyChoice::default(),
            hotkeys: Hotkeys::default(),
            hotkey_taken: false,
            saving: false,
            error: None,
        };
        this.watch_form(window, cx);
        this.load(window, cx);
        if let Some(account) = account::get(cx) {
            cx.observe(&account, |_, _, cx| cx.notify()).detach();
        }
        cx.observe_window_appearance(window, |this, window, cx| this.theme.apply(window, cx))
            .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if this.page == Page::Tools && window.is_window_active() {
                this.tools.update(cx, |tools, cx| tools.look_again(cx));
            }
        })
        .detach();
        this
    }

    fn watch_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(
            &self.api_key,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::Change if !input.read(cx).value().trim().is_empty() => {
                    this.look_up(TYPING_PAUSE, window, cx)
                }
                _ => {}
            },
        )
        .detach();
        // 地址要填完才查询，否则密钥会发到没写完的地址。
        cx.subscribe_in(
            &self.base_url,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.lookup = None;
                    this.listing = Listing::Idle;
                    cx.notify();
                }
                InputEvent::Blur | InputEvent::PressEnter { .. }
                    if matches!(this.listing, Listing::Idle) =>
                {
                    this.look_up(Duration::ZERO, window, cx)
                }
                _ => {}
            },
        )
        .detach();
        cx.subscribe_in(
            &self.model_select,
            window,
            |this, _, SelectEvent::Confirm(model), window, cx| {
                if let Some(model) = model.clone() {
                    this.model
                        .update(cx, |input, cx| input.set_value(model, window, cx));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    fn form_url(&self, cx: &App) -> String {
        let url = self.base_url.read(cx).value();
        url.trim().trim_end_matches('/').to_string()
    }

    /// 用表单里的接口和密钥查询可用的模型。没有新填密钥时用已存的。
    fn look_up(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.provider;
        let url = self.form_url(cx);
        let typed = self.api_key.read(cx).value().trim().to_string();
        self.lookup = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let is_saved = typed.is_empty();
            let key = if is_saved {
                let url = url.clone();
                cx.background_spawn(async move { load_api_key(&url).ok().flatten() })
                    .await
            } else {
                Some(typed)
            };
            let Some(key) = key.filter(|_| !url.is_empty()) else {
                let _ = this.update(cx, |this, cx| {
                    this.listing = Listing::Idle;
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.listing = Listing::Loading;
                cx.notify();
            });
            let Ok(direct) = this.read_with(cx, |this, _| this.direct.contains(&provider)) else {
                return;
            };
            let result = list_models(provider.protocol(), &url, &key, direct).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(models) => {
                        if is_saved && this.saved.get(&provider).is_some_and(|s| s.url == url) {
                            this.set_available(provider, models.clone(), cx);
                        }
                        this.show_models(models, window, cx);
                    }
                    Err(error) => this.listing = Listing::Failed(error),
                }
                cx.notify();
            });
        }));
    }

    fn set_available(&self, provider: Provider, models: ModelList, cx: &mut Context<Self>) {
        self.models.borrow_mut().available.insert(provider, models);
        cx.emit(SettingsEvent::ModelsListed);
    }

    fn show_models(&mut self, models: ModelList, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx).value();
        // 还没保存过时，表单里是预填的模型。这个密钥不能用它就先选最新的，用户可以再换。
        if let Some(newest) = models.chat.first()
            && !self.saved.contains_key(&self.provider)
            && !self.manual
            && !models.chat.iter().any(|m| *m == *model)
        {
            self.model
                .update(cx, |input, cx| input.set_value(newest.clone(), window, cx));
        }
        let items: Vec<SharedString> = models.chat.iter().map(Into::into).collect();
        self.model_select.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(items), window, cx)
        });
        self.listing = Listing::Ready(models);
        self.select_model(window, cx);
    }

    /// 让下拉框跟上表单里的模型。
    fn select_model(&self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx).value();
        self.model_select.update(cx, |select, cx| {
            select.set_selected_value(&model, window, cx)
        });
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

            let (mut saved, mut direct) = (BTreeMap::new(), BTreeSet::new());
            for provider in Provider::ALL {
                if read(&store, &direct_key(provider)).await.as_deref() == Some("true") {
                    direct.insert(provider);
                }
                if let (Some(url), Some(model)) = (
                    read(&store, &format!("{}.url", provider.key())).await,
                    read(&store, &model_key(provider)).await,
                ) {
                    saved.insert(provider, Saved { url, model });
                }
            }
            let own_agent_login = read(&store, AGENTS).await.as_deref() == Some("off");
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
            let drawing = read(&store, DRAWING).await;
            let drawing = drawing.as_deref().and_then(|choice| choice.split_once('/'));
            let drawing = drawing
                .and_then(|(key, model)| Some((Provider::from_key(key)?, model.to_string())));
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
                    models.own_agent_login = own_agent_login;
                    models.drawing_choice = drawing;
                    for (provider, key) in keys {
                        let Saved { url, model } = &saved[&provider];
                        match key {
                            Ok(Some(key)) => {
                                if let Ok(config) =
                                    ProviderConfig::new(provider.protocol(), url, model, &key)
                                {
                                    let config = config.with_direct(direct.contains(&provider));
                                    models.ready.insert(provider, config);
                                }
                            }
                            Ok(None) => {}
                            Err(error) => this.error = Some(key_unreadable(error).into()),
                        }
                    }
                }
                this.saved = saved;
                this.direct = direct;
                this.show_provider(active, window, cx);
                this.list_others(active, cx);
                cx.emit(SettingsEvent::Loaded);
            });
        })
        .detach();
    }

    /// 启动时查询其他已配置的提供商，供聊天页的菜单使用。查不到就只显示已选的模型。
    fn list_others(&self, active: Provider, cx: &mut Context<Self>) {
        let ready: Vec<_> = self.models.borrow().ready.keys().copied().collect();
        for provider in ready.into_iter().filter(|p| *p != active) {
            // Nova 账号的模型由账号自己查询。
            let Some(url) = self.saved.get(&provider).map(|saved| saved.url.clone()) else {
                continue;
            };
            let direct = self.direct.contains(&provider);
            cx.spawn(async move |this, cx| {
                let key_url = url.clone();
                let key = cx.background_spawn(async move { load_api_key(&key_url).ok().flatten() });
                let Some(key) = key.await else { return };
                let Ok(models) = list_models(provider.protocol(), &url, &key, direct).await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.saved.get(&provider).is_some_and(|s| s.url == url) {
                        this.set_available(provider, models, cx);
                    }
                });
            })
            .detach();
        }
    }

    /// 在表单里显示一个提供商，不影响正在使用的模型。
    fn show_provider(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        // Nova 账号不用填地址和密钥。
        let provider = match provider {
            Provider::Nova => self.provider,
            provider => provider,
        };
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
        self.label_key_field(window, cx);
        self.manual = false;
        self.lookup = None;
        let known = self.models.borrow().available.get(&provider).cloned();
        match known {
            Some(models) => self.show_models(models, window, cx),
            None => {
                self.listing = Listing::Idle;
                self.look_up(Duration::ZERO, window, cx);
            }
        }
        cx.notify();
    }

    fn set_theme(&mut self, theme: ThemeChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = theme;
        theme.apply(window, cx);
        drop(self.store.set_setting(THEME, theme.key().into()));
        cx.notify();
    }

    fn label_key_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = key_placeholder(self.has_key());
        self.api_key
            .update(cx, |input, cx| input.set_placeholder(text, window, cx));
    }

    fn apply_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.language.apply(cx);
        self.label_key_field(window, cx);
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

    /// 某个提供商改为直连，或改回跟随系统代理。立即生效。
    pub fn set_direct(
        &mut self,
        provider: Provider,
        direct: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let (Provider::Nova, Some(account)) = (provider, account::get(cx)) {
            return account.update(cx, |account, cx| account.set_direct(direct, cx));
        }
        if direct {
            self.direct.insert(provider);
        } else {
            self.direct.remove(&provider);
        }
        if let Some(config) = self.models.borrow_mut().ready.get_mut(&provider) {
            *config = config.clone().with_direct(direct);
        }
        drop(
            self.store
                .set_setting(&direct_key(provider), direct.to_string()),
        );
        if provider == self.provider {
            self.look_up(Duration::ZERO, window, cx);
        }
        cx.notify();
    }

    /// 换成另一个已经配置好的模型。
    pub fn activate(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        self.models.borrow_mut().active = provider;
        drop(self.store.set_setting(PROVIDER, provider.key().into()));
        self.show_provider(provider, window, cx);
    }

    /// 换成一个已配置好的提供商的另一个模型。
    pub fn choose(
        &mut self,
        provider: Provider,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(config) = self.models.borrow_mut().ready.get_mut(&provider) {
            *config = config.with_model(model);
        }
        if let Some(saved) = self.saved.get_mut(&provider) {
            saved.model = model.into();
        }
        drop(self.store.set_setting(&model_key(provider), model.into()));
        self.activate(provider, window, cx);
    }

    /// 换一个画图用的模型。
    pub fn choose_drawing(&self, provider: Provider, model: &str) {
        drop(
            self.store
                .set_setting(DRAWING, format!("{}/{model}", provider.key())),
        );
        self.models.borrow_mut().drawing_choice = Some((provider, model.into()));
    }

    /// 表单里的提供商已经存了密钥，正在使用。
    fn has_key(&self) -> bool {
        self.saved.contains_key(&self.provider)
            && self.models.borrow().ready.contains_key(&self.provider)
    }

    fn ask_remove_key(this: &WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let Ok(provider) = this.read_with(cx, |this, _| this.provider) else {
            return;
        };
        let this = this.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(format!(
                    "{}“{}”{}",
                    tr("删除", "Remove the key for "),
                    provider.label(),
                    tr("的密钥？", "?")
                ))
                .description(tr(
                    "会从这台电脑上删掉，对话记录不受影响。想再用时重新填一次密钥。",
                    "It is removed from this computer. Your chats are kept. Enter the key again to use it later.",
                ))
                .show_cancel(true)
                .cancel_text(tr("取消", "Cancel"))
                .ok_text(tr("删除", "Remove"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.remove_key(provider, window, cx));
                    true
                })
        });
    }

    fn remove_key(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.saved.get(&provider).map(|saved| saved.url.clone()) else {
            return;
        };
        (self.saving, self.error) = (true, None);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let key_url = url.clone();
            let result = cx
                .background_spawn(async move { delete_api_key(&key_url) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(()) => this.forget_key(provider, &url, window, cx),
                    Err(error) => {
                        let text = tr("密钥没有删掉", "The key was not removed");
                        this.error = Some(format!("{text}: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 密钥删掉之后：不再用它，正在用的换成另一个配置好的。
    fn forget_key(
        &mut self,
        provider: Provider,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = {
            let mut models = self.models.borrow_mut();
            // 密钥跟着地址走，填了同一个地址的提供商也用不了了。
            for (provider, _) in self.saved.iter().filter(|(_, saved)| saved.url == url) {
                models.ready.remove(provider);
                models.available.remove(provider);
            }
            let lost = !models.ready.contains_key(&models.active);
            models.ready.keys().next().copied().filter(|_| lost)
        };
        if let Some(next) = next {
            self.models.borrow_mut().active = next;
            drop(self.store.set_setting(PROVIDER, next.key().into()));
        }
        self.show_provider(provider, window, cx);
        cx.emit(SettingsEvent::ModelsListed);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.provider;
        let url = self.form_url(cx);
        let model = self.model.read(cx).value().trim().to_string();
        let typed = self.api_key.read(cx).value().trim().to_string();
        (self.saving, self.error) = (true, None);
        cx.notify();
        let direct = self.direct.contains(&provider);
        cx.spawn_in(window, async move |this, cx| {
            let (key_url, key_model) = (url.clone(), model.clone());
            let result = cx
                .background_spawn(async move {
                    let key = if typed.is_empty() {
                        load_api_key(&key_url).map_err(key_unreadable)?
                    } else {
                        Some(typed.clone())
                    };
                    let key = key.ok_or_else(|| {
                        tr(
                            "这个接口地址还没有存过密钥，请填写 API 密钥",
                            "No key is saved for this address yet. Enter an API key",
                        )
                        .to_string()
                    })?;
                    let config =
                        ProviderConfig::new(provider.protocol(), &key_url, &key_model, &key)
                            .map_err(|e| e.to_string())?;
                    if !typed.is_empty() {
                        save_api_key(&key_url, &typed).map_err(|e| {
                            format!("{}: {e}", tr("密钥没有存上", "The key was not saved"))
                        })?;
                    }
                    Ok::<_, String>(config.with_direct(direct))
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
                        // 换了密钥或地址后，旧的列表不再可信。
                        match &this.listing {
                            Listing::Ready(models) => {
                                this.set_available(provider, models.clone(), cx)
                            }
                            _ => {
                                this.models.borrow_mut().available.remove(&provider);
                            }
                        }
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

impl SettingsView {
    /// 登录后才有：Claude Code 和 Codex 用不用这个账号，以及怎么联网。
    fn account_section(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let account = account::get(cx)?;
        let email = account.read(cx).email()?.to_string();
        let own_login = self.models.borrow().own_agent_login;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().text_xl().child(tr("Nova 账号", "Nova account")))
                .child(email)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            Checkbox::new("nova-for-agents")
                                .label(tr(
                                    "Claude Code 和 Codex 也用这个账号",
                                    "Use this account for Claude Code and Codex too",
                                ))
                                .checked(!own_login)
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    this.set_own_agent_login(!*on, cx)
                                })),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(
                                    "关掉后，它们改用各自登录的 Claude 或 ChatGPT 账号。两种方式都不会改动它们原有的设置。",
                                    "When off, they use the Claude or ChatGPT accounts they are signed in to. Their own settings stay as they are either way.",
                                )),
                        ),
                )
                .child(self.network_field(Provider::Nova, cx)),
        )
    }

    fn set_own_agent_login(&mut self, own_login: bool, cx: &mut Context<Self>) {
        self.models.borrow_mut().own_agent_login = own_login;
        let value = if own_login { "off" } else { "on" };
        drop(self.store.set_setting(AGENTS, value.into()));
        cx.emit(SettingsEvent::AgentLoginChanged);
        cx.notify();
    }

    /// 走系统代理还是直连。代理用不了时给出一键切换。
    fn network_field(&self, provider: Provider, cx: &mut Context<Self>) -> impl IntoElement {
        let current = match (provider, account::get(cx)) {
            (Provider::Nova, Some(account)) => account.read(cx).is_direct(),
            _ => self.direct.contains(&provider),
        };
        let options = [
            (false, tr("跟随系统代理", "Use the system proxy")),
            (true, tr("直连", "Connect directly")),
        ];
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(tr("网络", "Network"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(options.map(|(direct, label)| {
                        Button::new(SharedString::from(format!("{}-direct-{direct}", provider.key())))
                            .label(label)
                            .picked(direct == current, cx)
                            .disabled(self.saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_direct(provider, direct, window, cx)
                            }))
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if current {
                        direct_warning()
                    } else {
                        tr(
                            "开着 VPN 或代理软件时通过它连接，没开就直接连接。",
                            "Goes through your VPN or proxy when one is on, and connects directly otherwise.",
                        )
                    }),
            )
    }

    fn model_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = tr("模型", "Model");
        let model = self.model.read(cx).value();
        let models = match &self.listing {
            Listing::Ready(models) if !models.chat.is_empty() => Some(&models.chat),
            _ => None,
        };
        let mut warn = false;
        let hint: SharedString = match &self.listing {
            Listing::Idle => tr(
                "填好密钥后，会自动列出它可以使用的模型。",
                "Once a key is filled in, the models it can use are listed here.",
            )
            .into(),
            Listing::Loading => tr(
                "正在查询这个密钥可以使用的模型…",
                "Looking up the models this key can use…",
            )
            .into(),
            Listing::Failed(error) if error.proxy => {
                warn = true;
                format!(
                    "{}。{}",
                    error.reason,
                    tr(
                        "可以打开它再试，或者在上面改为直连",
                        "Turn it on and retry, or switch to a direct connection above"
                    )
                )
                .into()
            }
            Listing::Failed(error) => {
                warn = true;
                let error = &error.reason;
                format!(
                    "{}: {error}",
                    tr(
                        "没有查到模型，可以手动填写",
                        "Could not list the models; type a name instead"
                    )
                )
                .into()
            }
            Listing::Ready(models) if models.chat.is_empty() => tr(
                "没有找到可以聊天的模型，可以手动填写。",
                "No chat models found. Type a name instead.",
            )
            .into(),
            Listing::Ready(models)
                if !model.is_empty() && !models.chat.iter().any(|m| *m == *model) =>
            {
                warn = true;
                format!(
                    "{model} {}",
                    tr(
                        "不在这个密钥可以使用的模型里。",
                        "is not among the models this key can use."
                    )
                )
                .into()
            }
            Listing::Ready(models) => format!(
                "{}: {}",
                tr("这个密钥可以使用的聊天模型", "Chat models this key can use"),
                models.chat.len()
            )
            .into(),
        };
        let input = match models {
            Some(_) if !self.manual => Select::new(&self.model_select)
                .placeholder(if model.is_empty() {
                    tr("请选择模型", "Choose a model").into()
                } else {
                    model
                })
                .search_placeholder(tr("搜索模型", "Search models"))
                .accessibility_label(label)
                .disabled(self.saving)
                .into_any_element(),
            _ => Input::new(&self.model).aria_label(label).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(input))
                    .children(models.map(|_| {
                        Button::new("manual-model")
                            .label(if self.manual {
                                tr("从列表选择", "Use the list")
                            } else {
                                tr("手动填写", "Type a name")
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.manual = !this.manual;
                                this.select_model(window, cx);
                                cx.notify();
                            }))
                    }))
                    .child(
                        Button::new("refresh-models")
                            .icon(IconName::RefreshCw)
                            .accessibility_label(tr("重新查询模型", "Look up models again"))
                            .tooltip(tr("重新查询模型", "Look up models again"))
                            .loading(matches!(self.listing, Listing::Loading))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.look_up(Duration::ZERO, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(if warn {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(hint),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = window.viewport_size().width >= WIDE;
        let content = match self.page {
            Page::General => self.general(cx).into_any_element(),
            Page::Tools => self.tools.clone().into_any_element(),
        };
        // 每页各记各的滚动位置。
        let scroll = div()
            .id(("settings-scroll", self.page as usize))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .child(content);
        div()
            .size_full()
            .flex()
            .when(!wide, |this| this.flex_col())
            .child(self.pages(wide, cx))
            .child(scroll)
    }
}

impl SettingsView {
    fn general(&self, cx: &mut Context<Self>) -> Div {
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
        div()
            .p_8()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(560.))
            .children(self.account_section(cx))
            .child(heading(match account::get(cx) {
                Some(_) => tr("用自己的 API 密钥", "Use your own API key"),
                None => tr("模型", "Model"),
            }))
            .child(
                choices().children(Provider::OWN_KEY.into_iter().map(|provider| {
                    Button::new(provider.key())
                        .icon(provider.icon())
                        .label(provider.label())
                        .picked(provider == self.provider, cx)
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
            .child(self.network_field(self.provider, cx))
            .child(self.model_field(cx))
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(cx.theme().danger).child(error)),
            )
            .child(
                div().flex().gap_2().child(
                    Button::new("save-settings")
                        .primary()
                        .label(if self.saving {
                            tr("正在保存…", "Saving…")
                        } else {
                            tr("保存并使用", "Save and use")
                        })
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                )
                .when(self.has_key(), |this| {
                    let view = cx.entity().downgrade();
                    this.child(
                        Button::new("remove-key")
                            .ghost()
                            .label(tr("删除密钥", "Remove key"))
                            .disabled(self.saving)
                            .on_click(move |_, window, cx| Self::ask_remove_key(&view, window, cx)),
                    )
                }),
            )
            .child(heading(tr("外观", "Appearance")))
            .child(
                choices().children(ThemeChoice::ALL.into_iter().map(|theme| {
                    Button::new(("theme", theme as usize))
                        .label(theme.label())
                        .picked(theme == self.theme, cx)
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
                        .picked(language == self.language, cx)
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
                        .picked(hotkey == self.hotkey, cx)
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
            )
            .children(crate::update::get(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        io::{Read as _, Write as _},
        net::TcpListener,
        rc::Rc,
        time::Duration,
    };

    use gpui_kit::{AppContext as _, TestAppContext, base::Root};
    use nova_store::Store;

    use super::{Listing, Provider, SettingsEvent, SettingsView, TYPING_PAUSE};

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

    /// 填好密钥后自动列出模型；预填的模型用不了时让用户自己选。
    #[gpui_kit::test]
    fn lists_models_for_a_typed_key(cx: &mut TestAppContext) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let body = r#"{"data":[{"id":"model-a"},{"id":"model-b"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{body}").unwrap();
        });
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Store::in_memory().unwrap();
        let mut view = None;
        let loaded = Rc::new(Cell::new(false));
        let seen = loaded.clone();
        let window = cx.add_window(|window, cx| {
            let settings = cx.new(|cx| SettingsView::new(store, Default::default(), window, cx));
            cx.subscribe(&settings, move |_, _, event, _| {
                if matches!(event, SettingsEvent::Loaded) {
                    seen.set(true);
                }
            })
            .detach();
            view = Some(settings.clone());
            Root::new(settings, window, cx)
        });
        let view = view.unwrap();
        // 等启动时的读取结束，以免它重填表单。
        for _ in 0..1000 {
            cx.run_until_parked();
            if loaded.get() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loaded.get(), "启动时的读取没有结束");
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.base_url
                        .update(cx, |input, cx| input.set_value(url.clone(), window, cx));
                    view.api_key
                        .update(cx, |input, cx| input.set_value("test-key", window, cx));
                    view.look_up(TYPING_PAUSE, window, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(TYPING_PAUSE);
        for _ in 0..200 {
            cx.run_until_parked();
            if view.read_with(cx, |view, _| matches!(view.listing, Listing::Ready(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        view.read_with(cx, |view, cx| {
            assert!(matches!(&view.listing, Listing::Ready(m) if m.chat == ["model-a", "model-b"]));
            assert_eq!(view.model.read(cx).value(), "model-a");
            assert!(view.models.borrow().available.is_empty(), "还没有保存");
        });
        // 删掉密钥后：同一个地址的都不能用了，换成另一个配置好的。
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    let add = [
                        (Provider::DeepSeek, url.as_str()),
                        (Provider::Custom, url.as_str()),
                        (Provider::OpenAi, "https://other.example"),
                    ];
                    for (provider, url) in add {
                        let config =
                            super::ProviderConfig::new(provider.protocol(), url, "m", "test-key")
                                .unwrap();
                        view.models.borrow_mut().ready.insert(provider, config);
                        let (url, model) = (url.to_string(), "m".to_string());
                        view.saved.insert(provider, super::Saved { url, model });
                    }
                    view.models.borrow_mut().active = Provider::DeepSeek;
                    view.provider = Provider::DeepSeek;
                    assert!(view.has_key());
                    view.forget_key(Provider::DeepSeek, &url, window, cx);
                    assert!(!view.has_key());
                    let models = view.models.borrow();
                    assert_eq!(models.active, Provider::OpenAi);
                    assert!(models.ready.keys().eq([&Provider::OpenAi]));
                })
            })
            .unwrap();
    }
}
