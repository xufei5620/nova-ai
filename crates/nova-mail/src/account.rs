//! 邮箱账号：收信和发信的地址，以及各家怎样拿到能用的密码。

use nova_core::tr;
use serde::{Deserialize, Serialize};

/// 一个邮箱。密码不在这里，它只存在系统的凭据管理器里。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub address: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// 不加密，只在测试里用，不会存下来。
    #[serde(skip)]
    pub plain: bool,
}

/// 几乎所有邮箱都不让别的程序用登录密码，要另外生成一个。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Help {
    /// 这个密码在那家叫什么。
    pub secret: &'static str,
    pub how: &'static str,
    pub link: &'static str,
}

struct Service {
    domains: &'static [&'static str],
    imap: &'static str,
    smtp: (&'static str, u16),
    help: Option<fn() -> Help>,
}

fn code(how: &'static str, link: &'static str) -> Help {
    Help {
        secret: tr("授权码", "Authorization code"),
        how,
        link,
    }
}

fn app_password(how: &'static str, link: &'static str) -> Help {
    Help {
        secret: tr("应用专用密码", "App password"),
        how,
        link,
    }
}

const SERVICES: &[Service] = &[
    Service {
        domains: &["qq.com", "foxmail.com", "vip.qq.com"],
        imap: "imap.qq.com",
        smtp: ("smtp.qq.com", 465),
        help: Some(|| {
            code(
                tr(
                    "打开 QQ 邮箱网页版，在“设置 → 账号”里打开 IMAP/SMTP 服务，再生成授权码。",
                    "In QQ Mail on the web, open Settings → Account, turn on IMAP/SMTP and generate an authorization code.",
                ),
                "https://mail.qq.com/",
            )
        }),
    },
    Service {
        domains: &["163.com"],
        imap: "imap.163.com",
        smtp: ("smtp.163.com", 465),
        help: Some(|| netease("https://mail.163.com/")),
    },
    Service {
        domains: &["126.com"],
        imap: "imap.126.com",
        smtp: ("smtp.126.com", 465),
        help: Some(|| netease("https://mail.126.com/")),
    },
    Service {
        domains: &["yeah.net"],
        imap: "imap.yeah.net",
        smtp: ("smtp.yeah.net", 465),
        help: Some(|| netease("https://mail.yeah.net/")),
    },
    Service {
        domains: &["gmail.com", "googlemail.com"],
        imap: "imap.gmail.com",
        smtp: ("smtp.gmail.com", 465),
        help: Some(|| {
            app_password(
                tr(
                    "先给 Google 账号打开两步验证，再打开下面的页面，新建一个应用专用密码。",
                    "Turn on 2-Step Verification for your Google account, then create an app password on this page.",
                ),
                "https://myaccount.google.com/apppasswords",
            )
        }),
    },
    Service {
        domains: &["icloud.com", "me.com", "mac.com"],
        imap: "imap.mail.me.com",
        smtp: ("smtp.mail.me.com", 587),
        help: Some(|| {
            app_password(
                tr(
                    "登录 Apple 账户网页，在“登录与安全 → App 专用密码”里生成一个。",
                    "Sign in to your Apple Account, open Sign-In and Security → App-Specific Passwords and create one.",
                ),
                "https://account.apple.com/",
            )
        }),
    },
    Service {
        domains: &["yahoo.com", "ymail.com"],
        imap: "imap.mail.yahoo.com",
        smtp: ("smtp.mail.yahoo.com", 465),
        help: Some(|| {
            app_password(
                tr(
                    "打开 Yahoo 账号的安全页面，生成应用专用密码。",
                    "Open the security page of your Yahoo account and generate an app password.",
                ),
                "https://login.yahoo.com/account/security",
            )
        }),
    },
    Service {
        domains: &["yahoo.co.jp"],
        imap: "imap.mail.yahoo.co.jp",
        smtp: ("smtp.mail.yahoo.co.jp", 465),
        help: None,
    },
    Service {
        domains: &["sina.com", "sina.cn"],
        imap: "imap.sina.com",
        smtp: ("smtp.sina.com", 465),
        help: None,
    },
    Service {
        domains: &["139.com"],
        imap: "imap.139.com",
        smtp: ("smtp.139.com", 465),
        help: None,
    },
    Service {
        domains: &["aliyun.com"],
        imap: "imap.aliyun.com",
        smtp: ("smtp.aliyun.com", 465),
        help: None,
    },
];

fn netease(link: &'static str) -> Help {
    code(
        tr(
            "打开网页版，在“设置 → POP3/SMTP/IMAP”里打开 IMAP/SMTP 服务，按提示拿到授权码。",
            "In the web version, open Settings → POP3/SMTP/IMAP, turn on IMAP/SMTP and get the authorization code.",
        ),
        link,
    )
}

fn domain(address: &str) -> Option<String> {
    let (name, domain) = address.trim().rsplit_once('@')?;
    let fine = !name.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !address.trim().contains(char::is_whitespace);
    fine.then(|| domain.to_lowercase())
}

fn service(address: &str) -> Option<&'static Service> {
    let domain = domain(address)?;
    SERVICES
        .iter()
        .find(|service| service.domains.contains(&domain.as_str()))
}

impl Account {
    /// 从地址猜出服务器。认识的直接能用，不认识的按最常见的写法猜，用户可以改。
    pub fn guess(address: &str) -> Option<Self> {
        let domain = domain(address)?;
        let known = service(address);
        Some(Self {
            address: address.trim().into(),
            imap_host: known.map_or(format!("imap.{domain}"), |known| known.imap.into()),
            imap_port: 993,
            smtp_host: known.map_or(format!("smtp.{domain}"), |known| known.smtp.0.into()),
            smtp_port: known.map_or(465, |known| known.smtp.1),
            plain: false,
        })
    }

    /// 服务器地址是确定的，不用给用户看。
    pub fn is_known(address: &str) -> bool {
        service(address).is_some()
    }

    /// 微软的邮箱只能用浏览器登录，密码和应用密码都不行。
    pub fn is_microsoft(address: &str) -> bool {
        domain(address).is_some_and(|domain| {
            let name = domain.split('.').next().unwrap_or_default();
            ["outlook", "hotmail", "live", "msn"].contains(&name)
        })
    }

    pub fn help(address: &str) -> Option<Help> {
        Some(service(address)?.help?())
    }

    /// 在凭据管理器里的名字。服务器换了要重新填密码，不会把旧密码发给新地址。
    pub fn secret_name(&self) -> String {
        format!("mail:{}@{}", self.address.to_lowercase(), self.imap_host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_common_mailboxes() {
        let account = Account::guess(" Me@QQ.com ").unwrap();
        assert_eq!(
            (account.address.as_str(), account.imap_host.as_str()),
            ("Me@QQ.com", "imap.qq.com")
        );
        assert!(Account::help("me@gmail.com").is_some());
        let account = Account::guess("me@corp.example").unwrap();
        assert_eq!(account.smtp_host, "smtp.corp.example");
        assert!(!Account::is_known("me@corp.example"));
        for address in ["me", "@qq.com", "me@qq", "a b@qq.com"] {
            assert_eq!(Account::guess(address), None, "{address}");
        }
        assert!(Account::is_microsoft("me@hotmail.co.jp") && !Account::is_microsoft("me@qq.com"));
    }
}
