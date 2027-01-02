//! 没发出去的文字：停下来就存，关掉程序再打开还在。附件不存。

use std::time::Duration;

use gpui_kit::{component::input::TextareaState, *};
use nova_store::Store;

/// 连续打字时不写盘，停顿这么久才写。
const PAUSE: Duration = Duration::from_millis(300);

/// 还没发过消息的对话共用一份，它们的编号每次打开都不同。
pub const NEW_CHAT: &str = "draft-new";
pub const NEW_TASK: &str = "draft-new-task";

/// 和会话一起删除，见 [`Store::delete_session`]。
pub fn key(session: &str) -> String {
    format!("draft-{session}")
}

/// 填回上次留下的文字，取 `keys` 里第一份不空的。
pub fn restore(
    input: &Entity<TextareaState>,
    store: &Store,
    keys: Vec<String>,
    window: &Window,
    cx: &App,
) {
    let (store, input) = (store.clone(), input.downgrade());
    window
        .spawn(cx, async move |cx| {
            for key in keys {
                let saved = store.setting(&key).await.ok().and_then(Result::ok);
                let Some(text) = saved.flatten().filter(|text| !text.is_empty()) else {
                    continue;
                };
                // 填回去以后由 `remember` 重新存，可能换了名字。
                drop(store.set_setting(&key, String::new()));
                let _ = input.update_in(cx, |input, window, cx| {
                    // 读取期间用户已经开始打字，就不要盖掉。
                    if input.value().is_empty() {
                        let end = text.len();
                        input.set_value(text, window, cx);
                        input.set_selected_range(end..end, cx);
                    }
                });
                return;
            }
        })
        .detach();
}

/// 记住 `input` 里的文字。`key_of` 说明现在该存在哪个名字下，`None` 表示先不存。
pub fn remember<T: 'static>(
    input: &Entity<TextareaState>,
    store: Store,
    key_of: impl Fn(&T) -> Option<String> + 'static,
    cx: &mut Context<T>,
) {
    let mut known: Option<(String, SharedString)> = None;
    // 换成新的任务时，旧的会被取消。
    let mut saving: Option<Task<()>> = None;
    cx.observe(input, move |this, input, cx| {
        let Some(key) = key_of(this) else { return };
        let text = input.read(cx).value();
        let same = |(old, before): &(String, SharedString)| *old == key && *before == text;
        if known.as_ref().map_or(text.is_empty(), same) {
            return;
        }
        // 发出第一条消息后名字会变，旧的那份不再需要。
        if let Some((old, _)) = known.replace((key.clone(), text.clone()))
            && old != key
        {
            drop(store.set_setting(&old, String::new()));
        }
        if text.is_empty() {
            // 发出去了或清空了，马上忘掉。
            saving.take();
            drop(store.set_setting(&key, String::new()));
            return;
        }
        let store = store.clone();
        saving.replace(cx.background_spawn({
            let pause = cx.background_executor().timer(PAUSE);
            async move {
                pause.await;
                drop(store.set_setting(&key, text.to_string()));
            }
        }));
    })
    .detach();
}
