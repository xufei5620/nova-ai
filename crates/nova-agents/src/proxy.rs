//! Node.js 和命令行程序只认环境变量里的代理，不看系统设置。用户在系统里开了代理时替它们设好，
//! 否则浏览器能上网，Claude Code 却连不上。

use std::ffi::OsString;

/// 要加给子进程的环境变量。用户自己设过代理变量时不改。
pub(crate) fn environment() -> Vec<(OsString, OsString)> {
    let chosen = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    let Some((server, bypass)) = system().filter(|_| !chosen) else {
        return Vec::new();
    };
    from_settings(&server, &bypass)
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

/// 系统设置里的代理地址和不走代理的地址。
#[cfg(windows)]
fn system() -> Option<(String, String)> {
    let key = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    if key.get_u32("ProxyEnable").ok()? == 0 {
        return None;
    }
    let bypass = key.get_string("ProxyOverride").unwrap_or_default();
    Some((key.get_string("ProxyServer").ok()?, bypass))
}

#[cfg(not(windows))]
fn system() -> Option<(String, String)> {
    None
}

/// `server` 可能是 `主机:端口`，也可能按协议分开写成 `http=…;https=…`。
fn from_settings(server: &str, bypass: &str) -> Vec<(&'static str, String)> {
    let find = |scheme: &str| {
        server.split(';').find_map(|part| {
            let address = match part.trim().split_once('=') {
                Some((name, address)) if name.eq_ignore_ascii_case(scheme) => address,
                Some(_) => return None,
                None => part,
            };
            let address = address.trim();
            (!address.is_empty()).then(|| {
                if address.contains("://") {
                    address.to_string()
                } else {
                    format!("http://{address}")
                }
            })
        })
    };
    let (http, https) = (find("http"), find("https"));
    let mut variables = Vec::new();
    variables.extend(http.map(|address| ("HTTP_PROXY", address)));
    variables.extend(https.map(|address| ("HTTPS_PROXY", address)));
    if variables.is_empty() {
        return variables;
    }
    let mut direct = vec!["localhost", "127.0.0.1", "::1"];
    for host in bypass.split(';').map(str::trim) {
        // `*.example.com` 在环境变量里写成 `.example.com`，其他通配写法没有对应的形式。
        let host = host.strip_prefix('*').unwrap_or(host);
        if !host.is_empty() && !host.contains(['*', '<']) && !direct.contains(&host) {
            direct.push(host);
        }
    }
    variables.push(("NO_PROXY", direct.join(",")));
    variables
}

#[cfg(test)]
mod tests {
    use super::from_settings;

    #[test]
    fn turns_system_settings_into_variables() {
        assert_eq!(
            from_settings("127.0.0.1:7890", "localhost;127.*;*.corp.cn;<local>"),
            [
                ("HTTP_PROXY", "http://127.0.0.1:7890".to_string()),
                ("HTTPS_PROXY", "http://127.0.0.1:7890".to_string()),
                ("NO_PROXY", "localhost,127.0.0.1,::1,.corp.cn".to_string()),
            ]
        );
        let split = from_settings("https=p:1;ftp=q:2", "");
        assert_eq!(split[0], ("HTTPS_PROXY", "http://p:1".to_string()));
        assert_eq!(split.len(), 2);
        assert!(from_settings("socks=p:1", "").is_empty());
    }
}
