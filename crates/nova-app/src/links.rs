//! 回复里的链接。文字来自模型、网页或别人，系统又会照着链接打开任何东西，
//! 包括本机的程序和别人电脑上的文件，所以只留下网页和邮箱地址。

use gpui_kit::component::{text::TextView, tooltip::Tooltip};
use url::Url;

pub trait SafeLinks {
    /// 不能打开的链接显示成普通文字；鼠标放上去能看到会去哪里。
    fn safe_links(self) -> Self;
}

impl SafeLinks for TextView {
    fn safe_links(self) -> Self {
        self.link(|link, _| Some(link.clone().url(openable(&link.url)?)))
            .link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx))
    }
}

/// 可以交给系统打开的网址，写法也统一过。
pub fn openable(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    match url.scheme() {
        "http" | "https" => url.has_host().then(|| url.into()),
        // 只要收件人：后面还能带正文和附件，有的邮件程序会照做。
        "mailto" => {
            let address = url.path();
            let plain = |c: char| c.is_alphanumeric() || "._+-@".contains(c);
            (address.contains('@') && address.chars().all(plain))
                .then(|| format!("mailto:{address}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::openable;

    #[test]
    fn only_websites_and_mail_addresses_open() {
        for (url, opened) in [
            ("https://a.com/b?c=d", Some("https://a.com/b?c=d")),
            ("HTTP://A.com", Some("http://a.com/")),
            ("mailto:a@b.com?attach=c:\\d", Some("mailto:a@b.com")),
            ("mailto:\"x\" /y@b.com", None),
            ("file:///C:/Windows/System32/calc.exe", None),
            ("\\\\1.2.3.4\\share\\a.exe", None),
            ("//1.2.3.4/share/a.exe", None),
            ("C:\\Windows\\System32\\calc.exe", None),
            ("calc.exe", None),
            ("ms-settings:", None),
            ("search-ms:query=a", None),
            ("javascript:alert(1)", None),
            ("data:text/html,a", None),
        ] {
            assert_eq!(openable(url).as_deref(), opened, "{url}");
        }
    }
}
