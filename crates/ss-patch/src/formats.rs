use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};
use ss_types::PatchFormat;
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

pub enum FormatDocument {
    McOptions(LineKvDoc),
    Properties(LineKvDoc),
    Toml(DocumentMut),
    Json(Value),
    Snbt(SnbtDoc),
}

impl FormatDocument {
    pub fn parse(
        format: PatchFormat,
        bytes: Option<&[u8]>,
        world_data_version: Option<u32>,
    ) -> Result<Self> {
        let text = match bytes {
            Some(b) => Some(std::str::from_utf8(b).context("config file is not valid UTF-8")?),
            None => None,
        };
        match format {
            PatchFormat::McOptions => {
                let mut doc = LineKvDoc::parse(text.unwrap_or(""), ':');
                if let Some(ver) = world_data_version
                    && doc.get("version").is_none()
                {
                    doc.prepend("version", &ver.to_string());
                }
                Ok(Self::McOptions(doc))
            }
            PatchFormat::Properties => {
                Ok(Self::Properties(LineKvDoc::parse(text.unwrap_or(""), '=')))
            }
            PatchFormat::Toml => {
                let doc = text
                    .unwrap_or("")
                    .parse::<DocumentMut>()
                    .context("invalid TOML document")?;
                Ok(Self::Toml(doc))
            }
            PatchFormat::Json => {
                let cleaned = strip_json_comments(text.unwrap_or("{}"));
                let val: Value =
                    serde_json::from_str(cleaned.trim()).context("invalid JSON document")?;
                Ok(Self::Json(val))
            }
            PatchFormat::Snbt => Ok(Self::Snbt(SnbtDoc::parse(text.unwrap_or("{\n}\n")))),
        }
    }

    pub fn get(&self, path: &[String]) -> Option<Value> {
        match self {
            Self::McOptions(doc) | Self::Properties(doc) => {
                let key = single_key(path)?;
                doc.get(key).map(|s| Value::String(s.to_owned()))
            }
            Self::Toml(doc) => toml_get(doc.as_item(), path),
            Self::Json(val) => json_get(val, path).cloned(),
            Self::Snbt(doc) => {
                let key = single_key(path)?;
                doc.get(key).map(|s| Value::String(s.to_owned()))
            }
        }
    }

    pub fn set(&mut self, path: &[String], value: &Value) -> Result<()> {
        if path.is_empty() {
            bail!("patch key path must not be empty");
        }
        match self {
            Self::McOptions(doc) | Self::Properties(doc) => {
                let key = single_key(path)
                    .ok_or_else(|| anyhow!("flat format requires 1-segment path"))?;
                doc.set(key, &json_to_scalar_text(value));
                Ok(())
            }
            Self::Toml(doc) => toml_set(doc.as_table_mut(), path, value),
            Self::Json(val) => json_set(val, path, value.clone()),
            Self::Snbt(doc) => {
                let key =
                    single_key(path).ok_or_else(|| anyhow!("SNBT patch expects 1-segment key"))?;
                doc.set(key, &json_to_snbt_scalar(value));
                Ok(())
            }
        }
    }

    pub fn apply_list_rule(
        &mut self,
        path: &[String],
        ensure: &[String],
        remove: &[String],
    ) -> Result<bool> {
        if ensure.is_empty() && remove.is_empty() {
            return Ok(false);
        }
        match self {
            Self::McOptions(doc) => {
                let key = single_key(path)
                    .ok_or_else(|| anyhow!("options.txt list expects 1-segment key"))?;
                let mut items: Vec<String> = match doc.get(key) {
                    Some(raw) => serde_json::from_str(raw).unwrap_or_default(),
                    None => Vec::new(),
                };
                let changed = update_string_set(&mut items, ensure, remove);
                if changed {
                    doc.set(key, &serde_json::to_string(&items)?);
                }
                Ok(changed)
            }
            Self::Properties(doc) => {
                let key = single_key(path)
                    .ok_or_else(|| anyhow!("properties list expects 1-segment key"))?;
                let mut items: Vec<String> = doc
                    .get(key)
                    .map(|raw| {
                        raw.split(',')
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                let changed = update_string_set(&mut items, ensure, remove);
                if changed {
                    doc.set(key, &items.join(","));
                }
                Ok(changed)
            }
            Self::Json(val) => {
                let mut items: Vec<String> = json_get(val, path)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let changed = update_string_set(&mut items, ensure, remove);
                if changed {
                    let arr = Value::Array(items.into_iter().map(Value::String).collect());
                    json_set(val, path, arr)?;
                }
                Ok(changed)
            }
            Self::Toml(doc) => {
                let mut items: Vec<String> = toml_get(doc.as_item(), path)
                    .and_then(|v| v.as_array().cloned())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let changed = update_string_set(&mut items, ensure, remove);
                if changed {
                    let arr = Value::Array(items.into_iter().map(Value::String).collect());
                    toml_set(doc.as_table_mut(), path, &arr)?;
                }
                Ok(changed)
            }
            Self::Snbt(_) => bail!("list patches are not supported on SNBT format yet"),
        }
    }

    pub fn render(&self) -> Result<Vec<u8>> {
        match self {
            Self::McOptions(doc) | Self::Properties(doc) => Ok(doc.render().into_bytes()),
            Self::Toml(doc) => Ok(doc.to_string().into_bytes()),
            Self::Json(val) => {
                let mut out = serde_json::to_string_pretty(val)?;
                out.push('\n');
                Ok(out.into_bytes())
            }
            Self::Snbt(doc) => Ok(doc.render().into_bytes()),
        }
    }
}

fn single_key(path: &[String]) -> Option<&str> {
    if path.len() == 1 {
        Some(path[0].as_str())
    } else {
        None
    }
}

fn update_string_set(items: &mut Vec<String>, ensure: &[String], remove: &[String]) -> bool {
    let mut changed = false;
    for rem in remove {
        let before = items.len();
        items.retain(|v| v != rem);
        if items.len() != before {
            changed = true;
        }
    }
    for add in ensure {
        if !items.iter().any(|v| v == add) {
            items.push(add.clone());
            changed = true;
        }
    }
    changed
}

fn json_to_scalar_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn json_to_snbt_scalar(value: &Value) -> String {
    match value {
        Value::String(s) => format!("\"{}\"", s.replace('"', "\\\"")),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Line- and order-preserving key/value editor for `options.txt` (`:`) and `.properties` (`=`).
/// Splits only on the FIRST delimiter so values containing colons (like `key.keyboard.g:CONTROL`
/// or `lastServer:host:25565`) remain completely intact.
pub struct LineKvDoc {
    delimiter: char,
    lines: Vec<KvLine>,
}

enum KvLine {
    Raw(String),
    Entry { key: String, value: String },
}

impl LineKvDoc {
    pub fn parse(text: &str, delimiter: char) -> Self {
        let mut lines = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                lines.push(KvLine::Raw(raw.to_owned()));
                continue;
            }
            if let Some((k, v)) = raw.split_once(delimiter) {
                lines.push(KvLine::Entry {
                    key: k.trim().to_owned(),
                    value: v.to_owned(),
                });
            } else {
                lines.push(KvLine::Raw(raw.to_owned()));
            }
        }
        Self { delimiter, lines }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().rev().find_map(|line| match line {
            KvLine::Entry { key: k, value } if k == key => Some(value.as_str()),
            _ => None,
        })
    }

    pub fn set(&mut self, key: &str, value: &str) {
        for line in &mut self.lines {
            if let KvLine::Entry { key: k, value: v } = line
                && k == key
            {
                *v = value.to_owned();
                return;
            }
        }
        self.lines.push(KvLine::Entry {
            key: key.to_owned(),
            value: value.to_owned(),
        });
    }

    pub fn prepend(&mut self, key: &str, value: &str) {
        if self.get(key).is_some() {
            self.set(key, value);
            return;
        }
        self.lines.insert(
            0,
            KvLine::Entry {
                key: key.to_owned(),
                value: value.to_owned(),
            },
        );
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                KvLine::Raw(raw) => {
                    out.push_str(raw);
                    out.push('\n');
                }
                KvLine::Entry { key, value } => {
                    out.push_str(key);
                    out.push(self.delimiter);
                    out.push_str(value);
                    out.push('\n');
                }
            }
        }
        out
    }
}

/// Line-preserving SNBT key editor for FTB/NeoForge SNBT config blocks.
pub struct SnbtDoc {
    lines: Vec<String>,
}

impl SnbtDoc {
    pub fn parse(text: &str) -> Self {
        Self {
            lines: text.lines().map(ToOwned::to_owned).collect(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        for line in &self.lines {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if let Some((k, rest)) = trimmed.split_once(':') {
                let clean_k = k.trim().trim_matches('"');
                if clean_k == key {
                    let val = rest.trim().trim_end_matches(',').trim();
                    return Some(val);
                }
            }
        }
        None
    }

    pub fn set(&mut self, key: &str, value: &str) {
        for line in &mut self.lines {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if let Some((k, rest)) = trimmed.split_once(':') {
                let clean_k = k.trim().trim_matches('"');
                if clean_k == key {
                    let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                    let trailing_comma = if rest.trim_end().ends_with(',') {
                        ","
                    } else {
                        ""
                    };
                    *line = format!("{indent}{}: {value}{trailing_comma}", k.trim());
                    return;
                }
            }
        }
        // Insert before final closing brace if present.
        if let Some(pos) = self.lines.iter().rposition(|l| l.trim() == "}") {
            self.lines.insert(pos, format!("\t{key}: {value}"));
        } else {
            self.lines.push(format!("{key}: {value}"));
        }
    }

    pub fn render(&self) -> String {
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }
}

fn toml_get(item: &Item, path: &[String]) -> Option<Value> {
    let mut current = item;
    for seg in path {
        current = current.get(seg)?;
    }
    toml_item_to_json(current)
}

fn toml_item_to_json(item: &Item) -> Option<Value> {
    match item {
        Item::Value(v) => toml_value_to_json(v),
        Item::Table(t) => {
            let mut map = Map::new();
            for (k, v) in t {
                if let Some(jv) = toml_item_to_json(v) {
                    map.insert(k.to_owned(), jv);
                }
            }
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn toml_value_to_json(v: &TomlValue) -> Option<Value> {
    match v {
        TomlValue::String(s) => Some(Value::String(s.value().clone())),
        TomlValue::Integer(i) => Some(Value::Number((*i.value()).into())),
        TomlValue::Float(f) => serde_json::Number::from_f64(*f.value()).map(Value::Number),
        TomlValue::Boolean(b) => Some(Value::Bool(*b.value())),
        TomlValue::Array(arr) => Some(Value::Array(
            arr.iter().filter_map(toml_value_to_json).collect(),
        )),
        TomlValue::InlineTable(t) => {
            let mut map = Map::new();
            for (k, v) in t {
                if let Some(jv) = toml_value_to_json(v) {
                    map.insert(k.to_owned(), jv);
                }
            }
            Some(Value::Object(map))
        }
        TomlValue::Datetime(dt) => Some(Value::String(dt.value().to_string())),
    }
}

fn json_to_toml_value(v: &Value) -> Result<TomlValue> {
    match v {
        Value::Bool(b) => Ok(TomlValue::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(TomlValue::from(i))
            } else if let Some(f) = n.as_f64() {
                Ok(TomlValue::from(f))
            } else {
                bail!("unsupported JSON number for TOML: {n}")
            }
        }
        Value::String(s) => Ok(TomlValue::from(s.as_str())),
        Value::Array(arr) => {
            let mut out = Array::new();
            for item in arr {
                out.push(json_to_toml_value(item)?);
            }
            Ok(TomlValue::Array(out))
        }
        other => bail!("unsupported JSON value for TOML scalar/array: {other}"),
    }
}

fn toml_set(table: &mut Table, path: &[String], value: &Value) -> Result<()> {
    let mut current = table;
    for seg in &path[..path.len() - 1] {
        let entry = current
            .entry(seg)
            .or_insert_with(|| Item::Table(Table::new()));
        if !entry.is_table() {
            *entry = Item::Table(Table::new());
        }
        current = entry
            .as_table_mut()
            .ok_or_else(|| anyhow!("failed to enter TOML table '{seg}'"))?;
    }
    let last = &path[path.len() - 1];
    current[last] = Item::Value(json_to_toml_value(value)?);
    Ok(())
}

fn json_get<'a>(root: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut current = root;
    for seg in path {
        current = current.get(seg)?;
    }
    Some(current)
}

fn json_set(root: &mut Value, path: &[String], value: Value) -> Result<()> {
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let mut current = root;
    for seg in &path[..path.len() - 1] {
        let obj = current
            .as_object_mut()
            .ok_or_else(|| anyhow!("JSON node is not an object"))?;
        let next = obj
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !next.is_object() {
            *next = Value::Object(Map::new());
        }
        current = next;
    }
    let obj = current
        .as_object_mut()
        .ok_or_else(|| anyhow!("JSON parent is not an object"))?;
    obj.insert(path[path.len() - 1].clone(), value);
    Ok(())
}

/// Strips `//` line comments and `/* ... */` block comments outside strings so
/// JSON5-style mod configs (like `accessories.json5`) can be read cleanly.
fn strip_json_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}
