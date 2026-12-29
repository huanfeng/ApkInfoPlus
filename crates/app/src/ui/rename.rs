//! 重命名对话框：预设按钮 + 自由编辑 + 校验，成功后重新打开新路径。

use std::path::{Path, PathBuf};

use windui::core::EventCtx;
use windui::prelude::*;

use crate::actions;
use crate::rename_template::{self, Fields};
use crate::state::{AppState, Doc};

#[derive(Clone)]
pub struct RenameState {
    pub name: Signal<String>,
    /// 当前错误的译文 key（空串 = 无错误）；界面按 key 显示对应的 `t!` 文案，换语言跟随。
    pub error: Signal<&'static str>,
    /// 改名失败时系统返回的原始错误，代入 `rename.failed` 的 `{error}`。
    pub error_detail: Signal<String>,
    pub focus: Signal<u64>,
    /// 设置里写了自定义模板：多给一个预设按钮。
    pub has_custom: Signal<bool>,
    /// 正在改名的文档（打开对话框后用户可能切到别的文档，改的仍是这一个）。
    pub doc_id: std::rc::Rc<std::cell::Cell<u64>>,
}

impl RenameState {
    pub fn new() -> Self {
        Self {
            name: signal(String::new()),
            error: signal(""),
            error_detail: signal(String::new()),
            focus: signal(0),
            has_custom: signal(false),
            doc_id: Default::default(),
        }
    }
}

fn target_doc(state: &AppState) -> Option<std::rc::Rc<Doc>> {
    state.doc_by_id(state.rename.doc_id.get())
}

/// 预设用的扩展名：按解析出的容器类型给，`.apk.1` / `.zip` 这类原名不能照搬（过不了校验）。
fn current_ext(doc: &Doc) -> String {
    match doc.current_info().map(|i| i.kind) {
        Some(apkinfo_core::info::ArchiveKind::Xapk) => ".xapk",
        Some(apkinfo_core::info::ArchiveKind::Apkm) => ".apkm",
        Some(apkinfo_core::info::ArchiveKind::Apks) => ".apks",
        Some(apkinfo_core::info::ArchiveKind::Aab) => ".aab",
        _ => ".apk",
    }
    .to_string()
}

/// 按模板生成文件名（含扩展名），规则见 [`rename_template`]。
fn file_name_for(doc: &Doc, template: &str) -> String {
    let Some(info) = doc.current_info() else {
        return String::new();
    };
    let fields = Fields::new(&doc.display_label(), &info.meta);
    rename_template::render(template, &fields) + &current_ext(doc)
}

const DEFAULT_TEMPLATE: &str = "{appName}-{versionName}";

/// 内置预设：(译文 key, 模板)。
const PRESETS: [(&str, &str); 7] = [
    ("rename.default_name", DEFAULT_TEMPLATE),
    ("rename.app_name_only", "{appName}"),
    ("rename.name_with_version", "{appName}-v{versionName}"),
    (
        "rename.name_full_version",
        "{appName}-v{versionName}({versionCode})",
    ),
    ("rename.package_with_version", "{packageName}-{versionName}"),
    (
        "rename.package_full_version",
        "{packageName}-{versionName}({versionCode})",
    ),
    ("rename.name_version_abi", "{appName}-v{versionName}-{abi}"),
];

/// 用户在设置里写的模板；没写为 `None`。
fn custom_template(state: &AppState) -> Option<String> {
    state
        .cfg(|c| Some(c.rename_template.trim().to_string()))
        .filter(|t| !t.is_empty())
}

pub fn open(state: &AppState, doc: &Doc) {
    let rn = &state.rename;
    rn.doc_id.set(doc.id);
    let custom = custom_template(state);
    rn.has_custom.set(custom.is_some());
    let template = custom.as_deref().unwrap_or(DEFAULT_TEMPLATE);
    rn.name.set(file_name_for(doc, template));
    rn.error.set("");
    state.show_rename.set(true);
    rn.focus.update(|n| *n += 1);
}

/// 能显示在对话框里的错误（译文 key）。
const ERROR_KEYS: [&str; 7] = [
    "rename.name_cannot_be_empty",
    "rename.invalid_chars",
    "rename.must_end_with_apk",
    "rename.aab_extension",
    "rename.not_aab",
    "rename.exists",
    "rename.failed",
];

/// 校验新文件名；返回错误的译文 key。
pub fn validate(name: &str, dir: &Path, old: &Path) -> Result<PathBuf, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("rename.name_cannot_be_empty");
    }
    if trimmed.chars().any(|c| {
        matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
    }) {
        return Err("rename.invalid_chars");
    }
    let lower = trimmed.to_lowercase();
    if ![".apk", ".xapk", ".apkm", ".apks", ".aab"]
        .iter()
        .any(|e| lower.ends_with(e))
    {
        return Err("rename.must_end_with_apk");
    }
    // Windows 保留设备名（CON.apk 也不行）
    let stem_upper = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem_upper.as_str()) || trimmed.ends_with('.') {
        return Err("rename.invalid_chars");
    }
    let dest = dir.join(trimmed);
    // 保持 AAB 扩展名，避免改名后被当作可安装的 APK。
    use apkinfo_core::info::ArchiveKind;
    match (
        ArchiveKind::from_path(old) == ArchiveKind::Aab,
        lower.ends_with(".aab"),
    ) {
        (true, false) => return Err("rename.aab_extension"),
        (false, true) => return Err("rename.not_aab"),
        _ => {}
    }
    // 只改大小写时在不区分大小写的文件系统上 `exists()` 为真，但那正是用户想要的改名
    let same_ignoring_case = dest.file_name().zip(old.file_name()).is_some_and(|(a, b)| {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    });
    if dest != old && !same_ignoring_case && dest.exists() {
        return Err("rename.exists");
    }
    Ok(dest)
}

fn do_rename(state: &AppState, ctx: &mut EventCtx) {
    let rn = &state.rename;
    let Some(doc) = target_doc(state) else {
        state.show_rename.set(false);
        return;
    };
    let old = doc.path.get();
    let dir = old.parent().map(Path::to_path_buf).unwrap_or_default();
    match validate(&rn.name.get(), &dir, &old) {
        Err(e) => rn.error.set(e),
        Ok(dest) => {
            if dest == old {
                state.show_rename.set(false);
                return;
            }
            // 放掉 IconSession 里打开的 zip：std 打开文件时带 FILE_SHARE_DELETE，改名本身能成功，
            // 但旧会话指向的是改名前的路径，留着只会让后续图标切换读到一个「不存在」的文件。
            *doc.session.borrow_mut() = None;
            match std::fs::rename(&old, &dest) {
                Ok(()) => {
                    state.show_rename.set(false);
                    ctx.toast_ok(tr!("rename.success"));
                    doc.path.set(dest);
                    state.touch_active();
                    actions::reparse_doc(state, ctx, &doc);
                }
                Err(e) => {
                    rn.error_detail.set(e.to_string());
                    rn.error.set("rename.failed");
                    // 改名失败，重新解析以恢复会话、继续切换图标。
                    actions::reparse_doc(state, ctx, &doc);
                }
            }
        }
    }
}

pub fn build_dialog(state: &AppState) -> Element {
    let st = state.clone();
    let rn = state.rename.clone();
    let show = state.show_rename;

    // `template` 为 `None`：用设置里的自定义模板
    let preset_button = |label: &'static str, template: Option<&'static str>| {
        let st = st.clone();
        Element::button(t!(label))
            .small()
            .neutral()
            .outline_soft()
            .on_click(move |_| {
                let template = template
                    .map(str::to_string)
                    .or_else(|| custom_template(&st));
                if let (Some(doc), Some(t)) = (target_doc(&st), template) {
                    st.rename.name.set(file_name_for(&doc, &t));
                }
                st.rename.error.set("");
            })
    };

    let has_custom = rn.has_custom;
    let body = Element::col()
        .width_match()
        .spacing(12)
        .child(
            // 预设按钮放不下一行时折行（日、韩等语言文案更长）
            Element::flow()
                .width_match()
                .spacing(8)
                .run_spacing(8)
                .child(preset_button("rename.custom", None).visible_when(move || has_custom.get()))
                .children(
                    PRESETS
                        .iter()
                        .map(|&(label, template)| preset_button(label, Some(template))),
                ),
        )
        .child(
            Element::text_input(rn.name, t!("rename.new_file_name"))
                .width_match()
                .focus_select_all_when(rn.focus)
                .on_submit({
                    let st = st.clone();
                    move |ctx| do_rename(&st, ctx)
                }),
        )
        .children(ERROR_KEYS.into_iter().map(|key| {
            let err = rn.error;
            Element::label(t!(key, error = rn.error_detail))
                .font_size(12.5)
                .fg_role(Role::Danger)
                .width_match()
                .visible_when(move || err.get() == key)
        }));

    let footer = Element::row()
        .width_match()
        .spacing(8)
        .child(Element::flex_spacer())
        .child(
            Element::button(t!("action.cancel"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |_| show.set(false)),
        )
        .child(Element::button(t!("action.confirm")).small().on_click({
            let st = st.clone();
            move |ctx| do_rename(&st, ctx)
        }));

    Element::dialog_panel(
        show,
        t!("rename.title"),
        560,
        move |_| show.set(false),
        body,
        footer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 预设改用模板后，已有几种的结果不能变。
    #[test]
    fn presets_keep_their_format() {
        let f = Fields::sample();
        let names: Vec<String> = PRESETS
            .iter()
            .map(|(_, t)| rename_template::render(t, &f))
            .collect();
        assert_eq!(
            names,
            [
                "Example-1.2.0",
                "Example",
                "Example-v1.2.0",
                "Example-v1.2.0(413)",
                "com.example.app-1.2.0",
                "com.example.app-1.2.0(413)",
                "Example-v1.2.0-arm64-v8a",
            ]
        );
    }

    #[test]
    fn validation_rules() {
        let dir = std::env::temp_dir();
        let old = dir.join("old.apk");
        assert!(validate("", &dir, &old).is_err());
        assert!(validate("a/b.apk", &dir, &old).is_err());
        assert!(validate("name.txt", &dir, &old).is_err());
        assert!(validate("ok-1.0.apk", &dir, &old).is_ok());
        assert!(validate("ok.XAPK", &dir, &old).is_ok());
        assert!(validate("CON.apk", &dir, &old).is_err());
        assert!(validate("lpt1.xapk", &dir, &old).is_err());
        assert_eq!(validate("new.aab", &dir, &old), Err("rename.not_aab"));
        let bundle = dir.join("old.AAB.1");
        assert!(validate("new.aab", &dir, &bundle).is_ok());
        assert_eq!(
            validate("new.apk", &dir, &bundle),
            Err("rename.aab_extension")
        );
    }
}
