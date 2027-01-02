//! 安装前从安装包里读出它是谁。
//!
//! 包的系列名由名字和发布者算出来，Windows 安装时又会核对发布者和数字签名一致，
//! 所以系列名对得上，装进去的就是那家公司签过名的应用。

use std::{fs::File, io::Read as _, path::Path};

use sha2::{Digest as _, Sha256};
use zip::ZipArchive;

#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub family: String,
    pub version: [u16; 4],
}

pub fn identity(path: &Path) -> Option<Identity> {
    let mut archive = ZipArchive::new(File::open(path).ok()?).ok()?;
    let mut manifest = String::new();
    archive
        .by_name("AppxManifest.xml")
        .ok()?
        .take(4 << 20)
        .read_to_string(&mut manifest)
        .ok()?;
    parse(&manifest)
}

fn parse(manifest: &str) -> Option<Identity> {
    // 注释里可能有另一个 Identity，先去掉。
    let mut text = String::new();
    let mut rest = manifest;
    while let Some((before, after)) = rest.split_once("<!--") {
        text.push_str(before);
        rest = after.split_once("-->")?.1;
    }
    text.push_str(rest);
    let tag = text.split_once("<Identity")?.1;
    if !tag.starts_with(char::is_whitespace) || tag.contains("<Identity ") {
        return None;
    }
    let attribute = |name: &str| {
        let value = tag.match_indices(name).find_map(|(at, _)| {
            let separate = tag[..at].ends_with(char::is_whitespace);
            let value = tag[at + name.len()..].trim_start().strip_prefix('=')?;
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            separate.then(|| value[1..].split(quote).next()).flatten()
        })?;
        Some(
            value
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        )
    };
    let version: Vec<u16> = attribute("Version")?
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    Some(Identity {
        family: format!(
            "{}_{}",
            attribute("Name")?,
            publisher_id(&attribute("Publisher")?)
        ),
        version: version.try_into().ok()?,
    })
}

/// 发布者名称的哈希，取前 8 个字节，按 5 位一组写成 13 个字符。
fn publisher_id(publisher: &str) -> String {
    let bytes: Vec<u8> = publisher
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let digest = Sha256::digest(&bytes);
    let mut number = [0; 8];
    number.copy_from_slice(&digest[..8]);
    // 64 位后面补一个 0，正好 65 位。
    let bits = u128::from(u64::from_be_bytes(number)) << 1;
    (0..13)
        .rev()
        .map(|i| b"0123456789abcdefghjkmnpqrstvwxyz"[(bits >> (i * 5)) as usize & 31] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_the_family_name() {
        let manifest = r#"<?xml version="1.0"?><Package><!-- <Identity Name="Fake" /> -->
            <Identity Name="Microsoft.WindowsStore" ProcessorArchitecture="x64"
              Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
              Version="22.1.0.7" /><Properties/></Package>"#;
        let identity = parse(manifest).unwrap();
        assert_eq!(identity.family, "Microsoft.WindowsStore_8wekyb3d8bbwe");
        assert_eq!(identity.version, [22, 1, 0, 7]);
        assert_eq!(parse("<Package/>"), None);
        let twice = manifest.replace("<Properties/>", "<Identity Name=\"a\"/>");
        assert_eq!(parse(&twice), None);
    }
}
