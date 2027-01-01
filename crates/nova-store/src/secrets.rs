use keyring::{Entry, Error, Result};

const SERVICE: &str = "nova-ai";

/// 密钥与接口地址绑定：换了地址就要重新填写，不会把旧密钥发给新地址。
fn entry(base_url: &str) -> Result<Entry> {
    Entry::new(SERVICE, base_url)
}

pub fn load_api_key(base_url: &str) -> Result<Option<String>> {
    match entry(base_url)?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn save_api_key(base_url: &str, key: &str) -> Result<()> {
    entry(base_url)?.set_password(key)
}

pub fn delete_api_key(base_url: &str) -> Result<()> {
    match entry(base_url)?.delete_credential() {
        Err(Error::NoEntry) => Ok(()),
        result => result,
    }
}

// Linux 的自动测试环境没有密钥服务，所以只在 Windows 上测真实的凭据管理器。
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn keys_are_separate_per_url() {
        let (a, b) = ("https://test-a.invalid", "https://test-b.invalid");
        save_api_key(a, "test-key").unwrap();
        assert_eq!(load_api_key(a).unwrap().as_deref(), Some("test-key"));
        assert_eq!(load_api_key(b).unwrap(), None);
        delete_api_key(a).unwrap();
        delete_api_key(a).unwrap();
        assert_eq!(load_api_key(a).unwrap(), None);
    }
}
