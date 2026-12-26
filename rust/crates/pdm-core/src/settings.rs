//! 自定义属性配置（远程 `setting.dat`，`attr01=...` ~ `attr10=...`）。

use crate::remote::RemoteFs;

pub const SETTINGS_FILE: &str = "setting.dat";
pub const ATTR_COUNT: usize = 10;

pub type CustomAttrs = [String; ATTR_COUNT];

fn settings_path(base_dir: &str) -> String {
    format!("{}/{}", base_dir.trim_end_matches('/'), SETTINGS_FILE)
}

fn attr_key(index: usize) -> String {
    format!("attr{:02}", index + 1)
}

/// 解析 setting.dat：忽略空行、`#` 注释、历史 `api_base_url`/`token` 与未知键。
///
/// 同一 `attrNN` 多次出现时只取第一次（新内容在前），避免旧版 SFTP 未截断写入在文件
/// 末尾残留的旧行覆盖当前设置。
pub fn parse_settings(raw: &str) -> CustomAttrs {
    let mut attrs: CustomAttrs = Default::default();
    let mut seen = [false; ATTR_COUNT];
    for line in raw.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if let Some(num) = key.strip_prefix("attr") {
            if let Ok(idx) = num.parse::<usize>() {
                if (1..=ATTR_COUNT).contains(&idx) && !seen[idx - 1] {
                    seen[idx - 1] = true;
                    attrs[idx - 1] = value.trim().to_string();
                }
            }
        }
    }
    attrs
}

/// 序列化为与原版一致的 10 行文本（CRLF）。
pub fn serialize_settings(attrs: &CustomAttrs) -> String {
    let mut out = String::new();
    for (i, value) in attrs.iter().enumerate() {
        out.push_str(&format!("{}={}\r\n", attr_key(i), value));
    }
    out
}

/// 加载设置；不存在时自动创建默认文件（与原版一致）。
pub fn load_settings(fs: &dyn RemoteFs, base_dir: &str) -> Result<CustomAttrs, String> {
    let path = settings_path(base_dir);
    let data = match fs.download(&path)? {
        Some(d) => d,
        None => {
            let base = base_dir.trim_end_matches('/');
            fs.ensure_dir(base)?;
            let default_attrs: CustomAttrs = Default::default();
            let content = serialize_settings(&default_attrs);
            fs.upload(&path, content.as_bytes())?;
            return Ok(default_attrs);
        }
    };
    Ok(parse_settings(&String::from_utf8_lossy(&data)))
}

pub fn save_settings(fs: &dyn RemoteFs, base_dir: &str, attrs: &CustomAttrs) -> Result<(), String> {
    let payload = serialize_settings(attrs);
    fs.upload(&settings_path(base_dir), payload.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::MemoryFs;

    #[test]
    fn parses_known_keys_and_ignores_legacy() {
        let raw = "# comment\r\napi_base_url=http://x\r\ntoken=abc\r\nattr01=零件名称\r\nattr02=零件图号\r\nATTR10=料品形态\r\nunknown=1\r\n";
        let attrs = parse_settings(raw);
        assert_eq!(attrs[0], "零件名称");
        assert_eq!(attrs[1], "零件图号");
        assert_eq!(attrs[9], "料品形态");
        assert_eq!(attrs[2], "");
    }

    #[test]
    fn duplicate_keys_keep_first_occurrence() {
        let raw = "attr01=新值\r\nattr02=新2\r\nattr01=旧残留\r\n";
        let attrs = parse_settings(raw);
        assert_eq!(attrs[0], "新值");
        assert_eq!(attrs[1], "新2");
    }

    #[test]
    fn roundtrip_serialization() {
        let mut attrs: CustomAttrs = Default::default();
        attrs[0] = "零件名称".into();
        attrs[9] = "料品形态".into();
        let text = serialize_settings(&attrs);
        assert!(text.starts_with("attr01=零件名称\r\n"));
        assert!(text.contains("attr10=料品形态\r\n"));
        assert_eq!(parse_settings(&text), attrs);
    }

    #[test]
    fn creates_default_setting_file_when_missing() {
        let fs = MemoryFs::new();
        let attrs = load_settings(&fs, "/data/PDMtools").unwrap();
        assert_eq!(attrs, CustomAttrs::default());
        let saved = fs.download("/data/PDMtools/setting.dat").unwrap().unwrap();
        assert!(String::from_utf8(saved).unwrap().contains("attr01=\r\n"));
    }

    #[test]
    fn saves_and_reloads() {
        let fs = MemoryFs::new();
        let mut attrs: CustomAttrs = Default::default();
        attrs[3] = "生产目的".into();
        save_settings(&fs, "/data/PDMtools", &attrs).unwrap();
        assert_eq!(load_settings(&fs, "/data/PDMtools").unwrap(), attrs);
    }
}
