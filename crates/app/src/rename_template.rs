//! 重命名用的文件名模板：`{appName}-v{versionName}({versionCode})`。
//!
//! 预设与用户自定义共用这一套。模板只管主名，扩展名由调用方按容器类型补。

use apkinfo_core::model::ApkMeta;

use crate::actions::sanitize_file_name;

/// 支持的占位符（不含花括号），设置页按此顺序列出。
pub const PLACEHOLDERS: [&str; 7] = [
    "appName",
    "packageName",
    "versionName",
    "versionCode",
    "abi",
    "minSdk",
    "targetSdk",
];

/// 代入模板的值，与 [`PLACEHOLDERS`] 一一对应，已去掉文件名非法字符；空串表示没有。
pub struct Fields([String; 7]);

impl Fields {
    /// `label` 是界面当前展示的应用名（随语言选择）；为空时退回包名。
    pub fn new(label: &str, meta: &ApkMeta) -> Self {
        let text = |v: &Option<String>| sanitize_file_name(v.as_deref().unwrap_or(""));
        let num = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_default();
        let package = text(&meta.package_name);
        let label = match sanitize_file_name(label) {
            l if !l.is_empty() => l,
            _ if !package.is_empty() => package.clone(),
            _ => "app".into(),
        };
        Self([
            label,
            package,
            text(&meta.version_name),
            num(meta.version_code),
            abi_tag(&meta.native_codes),
            num(meta.min_sdk_version),
            num(meta.target_sdk_version),
        ])
    }

    /// 设置页预览用的示例。
    pub fn sample() -> Self {
        Self(
            [
                "Example",
                "com.example.app",
                "1.2.0",
                "413",
                "arm64-v8a",
                "24",
                "36",
            ]
            .map(String::from),
        )
    }

    fn get(&self, name: &str) -> Option<&str> {
        let i = PLACEHOLDERS.iter().position(|p| *p == name)?;
        Some(&self.0[i])
    }
}

/// 文件名里的 ABI 段：多个用 `+` 连接；没有原生库（任何架构都能装）写 `noarch`。
fn abi_tag(abis: &[String]) -> String {
    if abis.is_empty() {
        "noarch".into()
    } else {
        sanitize_file_name(&abis.join("+"))
    }
}

enum Part<'a> {
    Text(&'a str),
    /// 花括号里的名字。
    Name(&'a str),
}

fn parse(template: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        // `{{appName}`：以最里面的 `{` 为准，外层当普通文字
        let start = after[..close].rfind('{').map_or(0, |i| i + 1);
        parts.push(Part::Text(&rest[..open + start]));
        parts.push(Part::Name(&after[start..close]));
        rest = &after[close + 1..];
    }
    parts.push(Part::Text(rest));
    parts
}

/// 模板里不认识的占位符（原样写出，带花括号），按出现顺序。
pub fn unknown_placeholders(template: &str) -> Vec<String> {
    parse(template)
        .into_iter()
        .filter_map(|p| match p {
            Part::Name(n) if !PLACEHOLDERS.contains(&n) => Some(format!("{{{n}}}")),
            _ => None,
        })
        .collect()
}

/// 标出「这里本该有个值」的位置；`sanitize_file_name` 会换掉控制字符，正文里不会出现。
const GAP: char = '\0';

/// 代入模板，得到不含扩展名的文件名。不认识的占位符原样保留；没有值的占位符连同
/// 包着它的括号、前面的分隔符一起去掉（`App-v1.0()` 不会出现）。
pub fn render(template: &str, fields: &Fields) -> String {
    let mut out = String::new();
    for part in parse(strip_ext(template.trim())) {
        match part {
            // 不能 trim：片段首尾的空格是用户写的分隔符
            Part::Text(t) => out.extend(t.chars().map(safe_char)),
            Part::Name(n) => match fields.get(n) {
                Some("") => out.push(GAP),
                Some(v) => out.push_str(v),
                None => {
                    out.push('{');
                    out.extend(n.chars().map(safe_char));
                    out.push('}');
                }
            },
        }
    }
    while let Some(i) = out.find(GAP) {
        out = close_gap(&out[..i], &out[i + GAP.len_utf8()..]);
    }
    let out = out.trim();
    if out.is_empty() {
        "app".into()
    } else {
        out.into()
    }
}

fn safe_char(c: char) -> char {
    match c {
        '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
        c if c.is_control() => '_',
        c => c,
    }
}

fn is_separator(c: char) -> bool {
    matches!(c, '-' | '_' | '.' | '+' | ' ')
}

/// 去掉一个空位：先剥掉只包着它的括号，再去掉它前面的分隔符（含版本号前缀 `v`）；
/// 空位在开头时改去后面的分隔符。
fn close_gap(before: &str, after: &str) -> String {
    let (mut before, mut after) = (before, after);
    for (l, r) in [('(', ')'), ('[', ']'), ('（', '）'), ('【', '】')] {
        if let (Some(b), Some(a)) = (before.strip_suffix(l), after.strip_prefix(r)) {
            (before, after) = (b, a);
            break;
        }
    }
    if let Some(b) = before.strip_suffix(['v', 'V']) {
        if b.is_empty() || b.ends_with(is_separator) {
            before = b;
        }
    }
    before = before.trim_end_matches(is_separator);
    if before.is_empty() {
        after = after.trim_start_matches(is_separator);
    }
    format!("{before}{after}")
}

/// 用户可能顺手把扩展名也写进模板；扩展名由程序补，去掉免得重复。
fn strip_ext(template: &str) -> &str {
    let lower = template.to_ascii_lowercase();
    for ext in [".apk", ".xapk", ".apkm", ".apks", ".aab"] {
        if lower.ends_with(ext) {
            return &template[..template.len() - ext.len()];
        }
    }
    template
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> ApkMeta {
        ApkMeta {
            package_name: Some("com.lerist.fakelocation".into()),
            version_name: Some("1.2.0.2".into()),
            version_code: Some(413),
            min_sdk_version: Some(21),
            target_sdk_version: Some(33),
            ..Default::default()
        }
    }

    #[test]
    fn fills_every_placeholder() {
        let f = Fields::new("Fake Location", &meta());
        assert_eq!(
            render("{appName}-v{versionName}({versionCode})", &f),
            "Fake Location-v1.2.0.2(413)"
        );
        assert_eq!(
            render("{packageName}_{abi}_{minSdk}_{targetSdk}", &f),
            "com.lerist.fakelocation_noarch_21_33"
        );
        let sample = Fields::sample();
        for p in PLACEHOLDERS {
            let out = render(&format!("{{{p}}}"), &sample);
            assert!(!out.is_empty() && !out.contains('{'), "{p}: {out}");
        }
    }

    #[test]
    fn abi_tag_joins_or_marks_noarch() {
        assert_eq!(abi_tag(&[]), "noarch");
        assert_eq!(abi_tag(&["arm64-v8a".to_string()]), "arm64-v8a");
        assert_eq!(
            abi_tag(&["arm64-v8a".to_string(), "armeabi-v7a".to_string()]),
            "arm64-v8a+armeabi-v7a"
        );
    }

    #[test]
    fn missing_values_take_their_punctuation_along() {
        let f = Fields::new("", &ApkMeta::default());
        assert_eq!(render("{appName}-{versionName}", &f), "app");
        assert_eq!(render("{appName}-v{versionName}({versionCode})", &f), "app");
        assert_eq!(render("{versionName}_{appName}", &f), "app");
        assert_eq!(render("{packageName}", &f), "app");
        let mut m = meta();
        m.version_name = None;
        let f = Fields::new("Dev", &m);
        assert_eq!(
            render("{appName}_{versionName}_{versionCode}", &f),
            "Dev_413"
        );
        // 名字本身以 v 结尾时不能误删
        assert_eq!(render("{appName}{versionName}", &f), "Dev");
    }

    #[test]
    fn illegal_characters_and_extension_in_template() {
        let mut m = meta();
        m.version_name = Some("1/2:{abi}".into());
        let f = Fields::new("A", &m);
        // 值里的花括号不会被再次展开
        assert_eq!(render("{appName}/{versionName}.APK", &f), "A_1_2_{abi}");
        assert_eq!(render("{appName} - {versionCode}.xapk", &f), "A - 413");
    }

    #[test]
    fn unknown_placeholders_are_kept_and_reported() {
        let t = "{appName}-{foo}-{versionname}{";
        assert_eq!(unknown_placeholders(t), vec!["{foo}", "{versionname}"]);
        assert_eq!(render(t, &Fields::sample()), "Example-{foo}-{versionname}{");
        assert!(unknown_placeholders("{{appName}} plain").is_empty());
        assert_eq!(render("{{appName}}", &Fields::sample()), "{Example}");
    }
}
