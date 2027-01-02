use serde_json::{Map, Value};
use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value as TomlValue};

/// 一份设置文件。只改指定的几项，注释、顺序和不认识的内容都保留。
#[derive(Clone)]
pub enum Document {
    Toml { doc: Box<DocumentMut>, crlf: bool },
    Json { root: Value, crlf: bool },
}

impl Document {
    pub fn toml(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}');
        Ok(Self::Toml {
            doc: Box::new(text.parse::<DocumentMut>().map_err(|e| e.to_string())?),
            crlf: text.contains("\r\n"),
        })
    }

    pub fn json(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}');
        let root: Value = if text.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(text).map_err(|e| e.to_string())?
        };
        if !root.is_object() {
            return Err("expected an object".into());
        }
        Ok(Self::Json {
            root,
            crlf: text.contains("\r\n"),
        })
    }

    pub fn get(&self, path: &[String]) -> Option<Value> {
        match self {
            Self::Toml { doc, .. } => {
                let (last, parents) = path.split_last()?;
                let mut table: &dyn TableLike = doc.as_table();
                for key in parents {
                    table = table.get(key)?.as_table_like()?;
                }
                to_json(table.get(last)?)
            }
            Self::Json { root, .. } => path
                .iter()
                .try_fold(root, |value, key| value.get(key))
                .cloned(),
        }
    }

    pub fn text(&self, path: &[&str]) -> Option<String> {
        let path: Vec<_> = path.iter().map(|key| key.to_string()).collect();
        self.get(&path)?
            .as_str()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    /// `None` 表示删掉这一项。上层不是表时不动，返回 `false`。
    pub fn set(&mut self, path: &[String], value: Option<&Value>) -> bool {
        let Some((last, parents)) = path.split_last() else {
            return false;
        };
        match self {
            Self::Toml { doc, .. } => {
                let mut table: &mut dyn TableLike = doc.as_table_mut();
                for key in parents {
                    if !table.contains_key(key) {
                        if value.is_none() {
                            return true;
                        }
                        let mut new = Table::new();
                        new.set_implicit(true);
                        table.insert(key, Item::Table(new));
                    }
                    match table.get_mut(key).and_then(Item::as_table_like_mut) {
                        Some(child) => table = child,
                        None => return false,
                    }
                }
                match value {
                    None => {
                        table.remove(last);
                    }
                    Some(value) => {
                        let Some(mut new) = to_toml(value) else {
                            return false;
                        };
                        // 换值时留下同一行的注释。
                        match table.get_mut(last).and_then(Item::as_value_mut) {
                            Some(old) => {
                                *new.decor_mut() = old.decor().clone();
                                *old = new;
                            }
                            None => {
                                table.insert(last, Item::Value(new));
                            }
                        }
                    }
                }
            }
            Self::Json { root, .. } => {
                let mut target = root;
                for key in parents {
                    let Some(object) = target.as_object_mut() else {
                        return false;
                    };
                    if !object.contains_key(key) {
                        if value.is_none() {
                            return true;
                        }
                        object.insert(key.clone(), Value::Object(Map::new()));
                    }
                    target = &mut object[key];
                }
                let Some(object) = target.as_object_mut() else {
                    return false;
                };
                match value {
                    // 普通的 remove 会打乱其他项的顺序。
                    None => drop(object.shift_remove(last)),
                    Some(value) => drop(object.insert(last.clone(), value.clone())),
                }
            }
        }
        true
    }

    pub fn render(&self) -> String {
        let (text, crlf) = match self {
            Self::Toml { doc, crlf } => (doc.to_string(), *crlf),
            Self::Json { root, crlf } => {
                let text = serde_json::to_string_pretty(root).unwrap_or_default();
                (text + "\n", *crlf)
            }
        };
        if crlf {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text
        }
    }
}

fn to_json(item: &Item) -> Option<Value> {
    if let Some(table) = item.as_table_like() {
        let entries = table
            .iter()
            .map(|(key, item)| Some((key.to_string(), to_json(item)?)));
        return Some(Value::Object(entries.collect::<Option<_>>()?));
    }
    Some(match item.as_value()? {
        TomlValue::String(text) => text.value().as_str().into(),
        TomlValue::Integer(number) => (*number.value()).into(),
        TomlValue::Float(number) => (*number.value()).into(),
        TomlValue::Boolean(flag) => (*flag.value()).into(),
        TomlValue::Array(values) => values
            .iter()
            .map(|value| to_json(&Item::Value(value.clone())))
            .collect::<Option<Vec<_>>>()?
            .into(),
        // 会改到的几项里没有日期。
        _ => return None,
    })
}

fn to_toml(value: &Value) -> Option<TomlValue> {
    Some(match value {
        Value::String(text) => text.as_str().into(),
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match number.as_i64() {
            Some(number) => number.into(),
            None => number.as_f64()?.into(),
        },
        Value::Array(values) => TomlValue::Array(
            values
                .iter()
                .map(to_toml)
                .collect::<Option<toml_edit::Array>>()?,
        ),
        Value::Object(entries) => {
            let mut table = InlineTable::new();
            for (key, value) in entries {
                table.insert(key, to_toml(value)?);
            }
            TomlValue::InlineTable(table)
        }
        Value::Null => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn path(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|key| key.to_string()).collect()
    }

    #[test]
    fn toml_edits_keep_comments_and_line_endings() {
        let text = "# 我的设置\r\nmodel = \"gpt-5.5\" # 常用\r\n\r\n[projects.'D:\\a']\r\ntrust_level = \"trusted\"\r\n";
        let mut doc = Document::toml(text).unwrap();
        assert_eq!(doc.render(), text);
        assert!(doc.set(&path(&["model"]), Some(&json!("x"))));
        assert!(doc.set(&path(&["openai_base_url"]), Some(&json!("http://n/v1"))));
        assert!(doc.set(&path(&["desktop", "localeOverride"]), Some(&json!("zh-CN"))));
        let changed = doc.render();
        assert!(
            changed.contains("model = \"x\" # 常用\r\nopenai_base_url"),
            "{changed}"
        );
        assert!(changed.contains("[desktop]\r\nlocaleOverride"), "{changed}");
        assert!(!changed.replace("\r\n", "").contains('\n'));
        assert!(!doc.set(&path(&["model", "deeper"]), Some(&json!(1))));
    }

    #[test]
    fn toml_tables_survive_a_round_trip_through_json() {
        let mut doc = Document::toml(
            "[model_providers.custom]\nbase_url = \"u\"\n[model_providers.custom.http_headers]\nx = \"1\"\n",
        )
        .unwrap();
        let headers = path(&["model_providers", "custom", "http_headers"]);
        let before = doc.get(&headers).unwrap();
        assert_eq!(before, json!({"x": "1"}));
        doc.set(&headers, None);
        assert_eq!(doc.get(&headers), None);
        doc.set(&headers, Some(&before));
        assert_eq!(
            Document::toml(&doc.render()).unwrap().get(&headers),
            Some(before)
        );
    }

    #[test]
    fn json_keeps_order() {
        let mut doc =
            Document::json("{\"z\":1,\"env\":{\"B\":\"1\",\"A\":\"2\",\"C\":\"3\"},\"a\":2}")
                .unwrap();
        doc.set(&path(&["env", "B"]), None);
        doc.set(&path(&["missing", "B"]), None);
        assert_eq!(
            doc.render().split_whitespace().collect::<String>(),
            "{\"z\":1,\"env\":{\"A\":\"2\",\"C\":\"3\"},\"a\":2}"
        );
        assert!(Document::json("[]").is_err());
        assert!(Document::json("// 注释\n{}").is_err());
    }
}
