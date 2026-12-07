//! 字符串资源的取值与引用跟随。
//!
//! 资源表（APK 的 resources.arsc、AAB 的 resources.pb、APKM 的语言分包）各自把
//! 「某个 ID 在各配置下的值」交给 [`StringSource`]；这里统一处理引用链
//! （`@string/app_icon_label` → `@string/app_name_title` → "Opera"）、语言回退和
//! 循环引用（深度上限 [`MAX_REF_DEPTH`]）。

use crate::model::ApkMeta;

/// 字符串引用链的最大跟随层数，防止循环引用（A → B → A）无限递归。
pub const MAX_REF_DEPTH: u8 = 8;

/// 一条资源在某个配置下的值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrValue {
    /// 字符串；`None` 表示是字符串类型但取不到（全局池索引越界）。
    Str(Option<String>),
    /// 引用另一条资源。
    Ref(u32),
}

/// 按资源 ID 列出各配置的（locale，值）；locale 为空串表示默认配置。
/// 只列字符串和引用，其它类型的值不列。顺序即优先级：先出现的先用。
pub trait StringSource {
    fn string_configs(&self, resource_id: u32) -> Vec<(String, StrValue)>;
}

/// 多张表按顺序合并（base 在前，分包在后）。
impl<S: StringSource> StringSource for [S] {
    fn string_configs(&self, resource_id: u32) -> Vec<(String, StrValue)> {
        self.iter()
            .flat_map(|s| s.string_configs(resource_id))
            .collect()
    }
}

impl<S: StringSource + ?Sized> StringSource for &S {
    fn string_configs(&self, resource_id: u32) -> Vec<(String, StrValue)> {
        (**self).string_configs(resource_id)
    }
}

/// 按资源 ID 取字符串值；`locale` 为 `None`（或空串）时取默认配置，找不到再退任意配置。
///
/// 值是引用时跟到目标，目标沿用同一 `locale` 查找：
/// - 本语言的值是引用、目标没有本语言值时，取目标的默认值；
/// - 本语言没有专属值、默认值是引用时，到目标里找本语言的翻译（找不到返回 `None`，
///   以免把默认值当成译文）。
pub fn resolve(
    src: &(impl StringSource + ?Sized),
    resource_id: u32,
    locale: Option<&str>,
) -> Option<String> {
    resolve_at(
        src,
        resource_id,
        locale.filter(|l| !l.is_empty()),
        MAX_REF_DEPTH,
    )
}

fn resolve_at(
    src: &(impl StringSource + ?Sized),
    resource_id: u32,
    locale: Option<&str>,
    depth: u8,
) -> Option<String> {
    let configs = src.string_configs(resource_id);
    let follow = |v: &StrValue| match *v {
        StrValue::Ref(target) if target != 0 && depth > 0 => Some(target),
        _ => None,
    };
    for (cl, v) in &configs {
        let matched = match locale {
            Some(l) => cl == l,
            None => cl.is_empty(),
        };
        if !matched {
            continue;
        }
        // 与 Dart 一致：命中字符串即返回（即使索引越界返回 None）。
        if let StrValue::Str(s) = v {
            return s.clone();
        }
        if let Some(target) = follow(v) {
            return resolve_at(src, target, locale, depth - 1)
                .or_else(|| locale.and_then(|_| resolve_at(src, target, None, depth - 1)));
        }
    }
    match locale {
        Some(_) => configs
            .iter()
            .filter(|(cl, _)| cl.is_empty())
            .find_map(|(_, v)| follow(v))
            .and_then(|target| resolve_at(src, target, locale, depth - 1)),
        None => configs.iter().find_map(|(_, v)| match v {
            StrValue::Str(s) => Some(s.clone()),
            StrValue::Ref(_) => {
                let target = follow(v)?;
                resolve_at(src, target, None, depth - 1).map(Some)
            }
        })?,
    }
}

/// 解析 `@res/0x...` 引用；格式不符返回 `None`。
pub fn parse_res_ref(value: &str) -> Option<u32> {
    u32::from_str_radix(value.strip_prefix("@res/0x")?, 16).ok()
}

/// 把应用名与可启动 Activity 名里的 `@res/0x...` 换成字符串：默认值替换原值，
/// `locales` 中每种语言的本地化应用名写入 `meta.labels`（已有的不覆盖）。
/// 解析不出的保持原样。
///
/// 可以对同一个 `meta` 多次调用（base 一次、每个语言分包一次）：应用名已解析时
/// 只按 `meta.label_res` 补各语言的值。
pub fn resolve_labels(src: &(impl StringSource + ?Sized), locales: &[String], meta: &mut ApkMeta) {
    if let Some(id) = meta.label.as_deref().and_then(parse_res_ref) {
        meta.label_res = Some(id);
        if let Some(s) = resolve(src, id, None) {
            meta.label = Some(s);
        }
    }
    if let Some(id) = meta.label_res {
        for locale in locales {
            if meta.labels.contains_key(locale) {
                continue;
            }
            if let Some(s) = resolve(src, id, Some(locale)) {
                meta.labels.insert(locale.clone(), s);
            }
        }
    }
    for activity in &mut meta.launchable_activities {
        if let Some(id) = activity.label.as_deref().and_then(parse_res_ref) {
            if let Some(s) = resolve(src, id, None) {
                activity.label = Some(s);
            }
        }
    }
}

/// `meta.label` 还是没解析出来的 `@res/0x...` 引用。
pub fn label_unresolved(meta: &ApkMeta) -> bool {
    meta.label.as_deref().and_then(parse_res_ref).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// 测试用：ID → [(locale, 值)]。
    struct Map(BTreeMap<u32, Vec<(String, StrValue)>>);

    impl StringSource for Map {
        fn string_configs(&self, id: u32) -> Vec<(String, StrValue)> {
            self.0.get(&id).cloned().unwrap_or_default()
        }
    }

    fn s(v: &str) -> StrValue {
        StrValue::Str(Some(v.into()))
    }

    fn map(entries: &[(u32, &[(&str, StrValue)])]) -> Map {
        Map(entries
            .iter()
            .map(|(id, cfgs)| {
                let cfgs = cfgs
                    .iter()
                    .map(|(l, v)| (l.to_string(), v.clone()))
                    .collect();
                (*id, cfgs)
            })
            .collect())
    }

    #[test]
    fn plain_string_is_returned() {
        let m = map(&[(1, &[("", s("App")), ("zh-CN", s("应用"))])]);
        assert_eq!(resolve(&m, 1, None).as_deref(), Some("App"));
        assert_eq!(resolve(&m, 1, Some("zh-CN")).as_deref(), Some("应用"));
        assert_eq!(resolve(&m, 1, Some("fr")), None);
        assert_eq!(resolve(&m, 9, None), None);
    }

    #[test]
    fn default_reference_is_followed_per_locale() {
        // app_icon_label = @app_name_title；翻译只在目标上。
        let m = map(&[
            (1, &[("", StrValue::Ref(2))]),
            (2, &[("", s("Opera")), ("zh", s("欧朋"))]),
        ]);
        assert_eq!(resolve(&m, 1, None).as_deref(), Some("Opera"));
        assert_eq!(resolve(&m, 1, Some("zh")).as_deref(), Some("欧朋"));
        // 目标没有该语言：不把默认值当译文。
        assert_eq!(resolve(&m, 1, Some("fr")), None);
    }

    #[test]
    fn localized_reference_falls_back_to_target_default() {
        let m = map(&[
            (1, &[("", s("App")), ("de", StrValue::Ref(2))]),
            (2, &[("", s("Brand"))]),
        ]);
        assert_eq!(resolve(&m, 1, Some("de")).as_deref(), Some("Brand"));
    }

    #[test]
    fn reference_chain_is_followed() {
        let m = map(&[
            (1, &[("", StrValue::Ref(2))]),
            (2, &[("", StrValue::Ref(3))]),
            (3, &[("", s("Deep"))]),
        ]);
        assert_eq!(resolve(&m, 1, None).as_deref(), Some("Deep"));
    }

    #[test]
    fn reference_cycles_terminate() {
        let m = map(&[
            (1, &[("", StrValue::Ref(2)), ("zh", StrValue::Ref(2))]),
            (2, &[("", StrValue::Ref(1)), ("zh", StrValue::Ref(1))]),
            (3, &[("", StrValue::Ref(3))]),
        ]);
        assert_eq!(resolve(&m, 1, None), None);
        assert_eq!(resolve(&m, 1, Some("zh")), None);
        assert_eq!(resolve(&m, 1, Some("fr")), None);
        assert_eq!(resolve(&m, 3, None), None);
    }

    #[test]
    fn chain_longer_than_limit_is_cut() {
        let n = u32::from(MAX_REF_DEPTH) + 2;
        let mut m = Map(BTreeMap::new());
        for id in 1..n {
            m.0.insert(id, vec![(String::new(), StrValue::Ref(id + 1))]);
        }
        m.0.insert(n, vec![(String::new(), s("End"))]);
        assert_eq!(resolve(&m, 1, None), None);
        assert_eq!(resolve(&m, 3, None).as_deref(), Some("End"));
    }

    #[test]
    fn null_reference_is_ignored() {
        let m = map(&[(1, &[("", StrValue::Ref(0)), ("en", s("App"))])]);
        assert_eq!(resolve(&m, 1, None).as_deref(), Some("App"));
    }

    #[test]
    fn tables_are_merged_in_order() {
        // base 默认值是引用，翻译在分包里。
        let base = map(&[(1, &[("", StrValue::Ref(2))]), (2, &[("", s("Opera"))])]);
        let split = map(&[(2, &[("zh", s("欧朋"))])]);
        let tables = [base, split];
        assert_eq!(resolve(&tables[..], 1, None).as_deref(), Some("Opera"));
        assert_eq!(resolve(&tables[..], 1, Some("zh")).as_deref(), Some("欧朋"));
    }

    #[test]
    fn split_pass_adds_locales_after_base_resolved_label() {
        let base = map(&[(1, &[("", StrValue::Ref(2))]), (2, &[("", s("Opera"))])]);
        let mut meta = ApkMeta {
            label: Some("@res/0x00000001".into()),
            ..Default::default()
        };
        resolve_labels(&base, &[], &mut meta);
        assert_eq!(meta.label.as_deref(), Some("Opera"));
        assert_eq!(meta.label_res, Some(1));
        // 之后每个语言分包各调一次：base 在前、分包在后。
        let split = map(&[(2, &[("zh", s("欧朋"))])]);
        resolve_labels(&[&base, &split][..], &["zh".into()], &mut meta);
        assert_eq!(meta.label.as_deref(), Some("Opera"));
        assert_eq!(meta.labels.get("zh").map(String::as_str), Some("欧朋"));
    }

    #[test]
    fn labels_and_activity_labels_are_resolved() {
        let m = map(&[
            (1, &[("", StrValue::Ref(2))]),
            (2, &[("", s("Opera")), ("zh", s("欧朋"))]),
            (3, &[("", s("Internet"))]),
            (4, &[("", StrValue::Ref(4))]),
        ]);
        let mut meta = ApkMeta {
            label: Some("@res/0x00000001".into()),
            ..Default::default()
        };
        meta.labels.insert("ja".into(), "既有".into());
        for label in ["@res/0x00000003", "@res/0x00000004", "Plain"] {
            meta.launchable_activities.push(crate::model::ActivityInfo {
                label: Some(label.into()),
                ..Default::default()
            });
        }
        resolve_labels(&m, &["zh".into(), "ja".into(), "fr".into()], &mut meta);
        assert_eq!(meta.label.as_deref(), Some("Opera"));
        assert_eq!(meta.labels.get("zh").map(String::as_str), Some("欧朋"));
        assert_eq!(meta.labels.get("ja").map(String::as_str), Some("既有"));
        assert!(!meta.labels.contains_key("fr"));
        let labels: Vec<_> = meta
            .launchable_activities
            .iter()
            .map(|a| a.label.as_deref())
            .collect();
        // 循环引用解析不出：保持原样。
        assert_eq!(
            labels,
            [Some("Internet"), Some("@res/0x00000004"), Some("Plain")]
        );
        assert!(!label_unresolved(&meta));
    }
}
