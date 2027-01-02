//! 网页。Windows 上用系统自带的 WebView2 显示在右侧栏里，其他系统交给浏览器。

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    prelude::*,
    *,
};
use nova_core::tr;
use url::Url;

pub enum WebEvent {
    /// 地址或标题变了。
    Changed,
}

impl EventEmitter<WebEvent> for WebPage {}

pub struct WebPage {
    url: String,
    title: String,
    address: Entity<InputState>,
    /// 只放一个视频，不显示地址栏。
    player: bool,
    #[cfg(windows)]
    view: windows::View,
    _subscription: Subscription,
}

fn address_label() -> &'static str {
    tr("输入网址", "Enter an address")
}

/// 把用户输入的内容变成网址。看不懂的返回 `None`。
fn address(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    if text.contains("://") {
        return allowed(text).then(|| text.into());
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    // 自己电脑上的网页一般没有加密。
    let local = name == "localhost" || name.parse::<std::net::Ipv4Addr>().is_ok();
    if !local && !name.contains('.') {
        return None;
    }
    let url = Url::parse(&format!(
        "{}://{text}",
        if local { "http" } else { "https" }
    ))
    .ok()?;
    url.has_host().then(|| url.into())
}

/// 只显示网页，不让网页启动电脑上的其他程序。
fn allowed(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        matches!(
            url.scheme(),
            "http" | "https" | "file" | "about" | "blob" | "data"
        )
    })
}

impl WebPage {
    pub fn new(url: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(address_label())
                .default_value(url.clone())
        });
        let subscription = cx.subscribe_in(&address, window, |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(url) = self::address(&input.read(cx).value())
            {
                this.open(url, window, cx);
            }
        });
        let mut this = Self {
            url: String::new(),
            title: String::new(),
            address,
            player: false,
            #[cfg(windows)]
            view: Default::default(),
            _subscription: subscription,
        };
        if url.is_empty() {
            this.address
                .update(cx, |address, cx| address.focus(window, cx));
        } else {
            this.open(url, window, cx);
        }
        this
    }

    /// 只用来播放一个视频文件。
    pub fn player(url: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            player: true,
            ..Self::new(url, window, cx)
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |address, cx| {
            address.set_placeholder(address_label(), window, cx)
        });
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn label(&self) -> Option<&str> {
        (!self.title.is_empty()).then_some(&self.title)
    }

    fn open(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_url(url, window, cx);
        #[cfg(windows)]
        self.load(window, cx);
    }

    fn set_url(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.address
            .update(cx, |address, cx| address.set_value(url.clone(), window, cx));
        self.url = url;
        cx.emit(WebEvent::Changed);
        cx.notify();
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border);
        #[cfg(windows)]
        let bar = self.render_navigation(bar, cx);
        let url = self.url.clone();
        bar.child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&self.address).small()),
        )
        .child(
            Button::new("open-in-browser")
                .ghost()
                .small()
                .icon(Icon::new(gpui_kit::assets::IconName::ExternalLink))
                .tooltip(tr("用浏览器打开", "Open in browser"))
                .disabled(url.is_empty())
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
    }

    fn render_empty(cx: &App) -> AnyElement {
        super::hint(
            tr(
                "在上面输入网址，例如 localhost:3000 或 example.com。",
                "Enter an address above, such as localhost:3000 or example.com.",
            ),
            cx,
        )
    }

    #[cfg(not(windows))]
    fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.url.is_empty() {
            return Self::render_empty(cx);
        }
        if self.player {
            let text = tr(
                "这个系统上不能在这里播放，请点上面的“用播放器打开”。",
                "Videos cannot be played here on this system. Use “Open in player” above.",
            );
            return super::hint(text, cx);
        }
        super::hint(
            tr(
                "这个系统上不能在这里显示网页，请点右上角用浏览器打开。",
                "Pages cannot be shown here on this system. Use the button above to open a browser.",
            ),
            cx,
        )
    }
}

impl Render for WebPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .children((!self.player).then(|| self.render_bar(cx)))
            .child(div().flex_1().min_h_0().child(self.render_page(cx)))
    }
}

/// 网页是盖在窗口上的系统控件，不跟着界面一起隐藏。放在界面最后画：
/// 这一次没有画到的网页都藏起来，弹出对话框时也藏起来，免得挡住。
pub fn hide_covered_pages() -> impl IntoElement {
    #[cfg(windows)]
    return windows::hide_covered_pages();
    #[cfg(not(windows))]
    return div();
}

#[cfg(windows)]
mod windows {
    use std::{cell::Cell, rc::Rc};

    use futures_channel::mpsc::unbounded;
    use futures_util::StreamExt as _;
    use gpui_kit::component::WindowExt as _;
    use gpui_webview::WebView;
    use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
    use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

    use super::*;

    #[derive(Default)]
    pub struct View {
        page: Option<Entity<WebView>>,
        failed: Option<SharedString>,
        /// 正在创建。丢弃即取消。
        creating: Option<Task<()>>,
        /// 网页发来的消息。
        events: Option<Task<()>>,
    }

    enum PageEvent {
        Title(String),
        Arrived(String),
        /// 网页想开新窗口，改为在原处打开。
        NewWindow(String),
    }

    /// 所有打开的网页，以及这一次有没有画到。
    #[derive(Default)]
    struct Pages(Vec<(WeakEntity<WebView>, Rc<Cell<bool>>)>);

    impl Global for Pages {}

    struct Parent(RawWindowHandle);

    impl HasWindowHandle for Parent {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY：句柄来自 Nova 的主窗口，它关闭时程序随之退出。
            Ok(unsafe { WindowHandle::borrow_raw(self.0) })
        }
    }

    impl WebPage {
        pub(super) fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            if let Some(page) = &self.view.page {
                let url = self.url.clone();
                page.update(cx, |page, _| page.load_url(&url));
                return;
            }
            let Ok(parent) = HasWindowHandle::window_handle(window) else {
                return;
            };
            let parent = Parent(parent.as_raw());
            self.view.failed = None;
            let (url, window) = (self.url.clone(), Window::window_handle(window));
            let (events, mut inbox) = unbounded();
            self.view.creating = Some(cx.spawn(async move |this, cx| {
                // 创建时系统会处理窗口消息，所以不能在更新界面的过程中创建。
                let data = crate::data_dir().map(|dir| dir.join("webview"));
                let mut context = WebContext::new(data);
                let (titles, arrivals, windows) = (events.clone(), events.clone(), events);
                let built = WebViewBuilder::new_with_web_context(&mut context)
                    .with_url(url)
                    .with_visible(false)
                    .with_focused(false)
                    .with_devtools(false)
                    .with_navigation_handler(|url| allowed(&url))
                    .with_new_window_req_handler(move |url, _| {
                        let _ = windows.unbounded_send(PageEvent::NewWindow(url));
                        NewWindowResponse::Deny
                    })
                    .with_document_title_changed_handler(move |title| {
                        let _ = titles.unbounded_send(PageEvent::Title(title));
                    })
                    .with_on_page_load_handler(move |event, url| {
                        if matches!(event, PageLoadEvent::Started) {
                            let _ = arrivals.unbounded_send(PageEvent::Arrived(url));
                        }
                    })
                    .build_as_child(&parent);
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        match built {
                            Ok(page) => {
                                let page = cx.new(|cx| WebView::new(page, window, cx));
                                this.view.page = Some(page);
                            }
                            Err(error) => {
                                let title = tr(
                                    "显示不了网页，可以用浏览器打开",
                                    "Cannot show this page here. Open it in a browser instead",
                                );
                                this.view.failed = Some(format!("{title}: {error}").into());
                            }
                        }
                        cx.notify();
                    })
                });
            }));
            self.view.events = Some(cx.spawn(async move |this, cx| {
                while let Some(event) = inbox.next().await {
                    let done = window.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.on_page_event(event, window, cx))
                    });
                    if !matches!(done, Ok(Ok(()))) {
                        return;
                    }
                }
            }));
        }

        fn on_page_event(&mut self, event: PageEvent, window: &mut Window, cx: &mut Context<Self>) {
            match event {
                PageEvent::Title(title) => {
                    self.title = title;
                    cx.emit(WebEvent::Changed);
                    cx.notify();
                }
                PageEvent::Arrived(url) => self.set_url(url, window, cx),
                // 新窗口由网页说了算，只能是网页，不能是本机或别人电脑上的文件。
                PageEvent::NewWindow(url) => {
                    if url.starts_with("http") && crate::links::openable(&url).is_some() {
                        self.open(url, window, cx);
                    }
                }
            }
        }

        pub(super) fn render_navigation(&self, bar: Div, cx: &mut Context<Self>) -> Div {
            let ready = self.view.page.is_some();
            let button = |id: &'static str, icon: gpui_kit::assets::IconName, tip: &'static str| {
                Button::new(id)
                    .ghost()
                    .small()
                    .icon(Icon::new(icon))
                    .tooltip(tip)
                    .disabled(!ready)
            };
            use gpui_kit::assets::IconName;
            bar.child(
                button("web-back", IconName::ArrowLeft, tr("后退", "Back")).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(page) = &this.view.page {
                            page.update(cx, |page, _| drop(page.back()));
                        }
                    },
                )),
            )
            .child(
                button("web-forward", IconName::ArrowRight, tr("前进", "Forward")).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(page) = &this.view.page {
                            page.update(cx, |page, _| drop(page.forward()));
                        }
                    }),
                ),
            )
            .child(
                button("web-reload", IconName::RotateCw, tr("刷新", "Reload")).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(page) = &this.view.page {
                            let _ = page.read(cx).raw().reload();
                        }
                    }),
                ),
            )
        }

        pub(super) fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
            if let Some(reason) = &self.view.failed {
                return super::super::hint(reason.clone(), cx);
            }
            let Some(page) = self.view.page.clone() else {
                return if self.url.is_empty() {
                    Self::render_empty(cx)
                } else {
                    super::super::hint(tr("正在打开…", "Opening…"), cx)
                };
            };
            let pages = cx.default_global::<Pages>();
            pages.0.retain(|(known, _)| known.upgrade().is_some());
            let known = pages.0.iter().find(|(known, _)| *known == page.downgrade());
            let drawn = match known {
                Some((_, drawn)) => drawn.clone(),
                None => {
                    let drawn = Rc::new(Cell::new(false));
                    pages.0.push((page.downgrade(), drawn.clone()));
                    drawn
                }
            };
            let covered = page.clone();
            div()
                .size_full()
                .relative()
                .child(
                    // 先让它能显示，后面的元素才会摆放它。
                    canvas(
                        move |_, window, cx| {
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            drawn.set(true);
                            covered.update(cx, |page, _| {
                                if !page.visible() {
                                    page.show();
                                }
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(page)
                .into_any_element()
        }
    }

    pub fn hide_covered_pages() -> impl IntoElement {
        canvas(
            |_, _, _| {},
            |_, _, _, cx| {
                let Some(pages) = cx.try_global::<Pages>() else {
                    return;
                };
                let covered: Vec<_> = pages
                    .0
                    .iter()
                    .filter(|(_, drawn)| !drawn.replace(false))
                    .filter_map(|(page, _)| page.upgrade())
                    .collect();
                for page in covered {
                    page.update(cx, |page, _| {
                        if page.visible() {
                            page.hide();
                        }
                    });
                }
            },
        )
        .absolute()
        .size_0()
    }
}

#[cfg(test)]
mod tests {
    use super::{address, allowed};

    #[test]
    fn understands_what_people_type() {
        let cases = [
            ("example.com", Some("https://example.com/")),
            (" localhost:3000/a ", Some("http://localhost:3000/a")),
            ("127.0.0.1:8080", Some("http://127.0.0.1:8080/")),
            ("http://a.cn/b", Some("http://a.cn/b")),
            ("天气 东京", None),
            ("hello", None),
            ("ms-settings://x", None),
            ("", None),
        ];
        for (typed, url) in cases {
            assert_eq!(address(typed).as_deref(), url, "{typed}");
        }
        assert!(!allowed("javascript:alert(1)") && !allowed("calculator:"));
        assert!(allowed("about:blank"));
    }
}
