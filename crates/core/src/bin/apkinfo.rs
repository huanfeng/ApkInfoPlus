//! 命令行入口：开发期对照 aapt2 用。
//!
//! ```text
//! apkinfo <file.apk|file.aab|file.apkm>       # aapt2 dump badging 风格摘要
//! apkinfo xml <file.apk> [entry]     # 解码二进制 XML（默认 AndroidManifest.xml）
//! apkinfo res <file.apk|file.aab>             # 列出资源表全部条目
//! apkinfo libs <file>                # LibChecker 库识别（需内嵌规则包，APK 与归档包都行）
//! ```

use std::fmt::Write as _;
use std::process::ExitCode;

use apkinfo_core::apk::ApkReader;
use apkinfo_core::axml;
use apkinfo_core::model::ApkMeta;

const USAGE: &str = "usage:\n  apkinfo <file.apk|file.aab>\n  apkinfo xml <file.apk> [entry]\n  apkinfo res <file.apk|file.aab>\n  apkinfo libs <file>\n  apkinfo files <file> [source]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["xml", apk] => cmd_xml(apk, "AndroidManifest.xml"),
        ["xml", apk, entry] => cmd_xml(apk, entry),
        ["res", apk] => cmd_res(apk),
        ["libs", file] => cmd_libs(file),
        ["files", file] => cmd_files(file, None),
        ["files", file, source] => cmd_files(file, Some(source)),
        [apk] if !["xml", "res", "libs", "files"].contains(apk) => cmd_badging(apk),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 资源浏览索引：先列来源，再列选中来源（默认第一个）的每一项。
fn cmd_files(path: &str, source: Option<&str>) -> Result<String, String> {
    use apkinfo_core::resbrowse::{self, ResBrowser};
    let path = std::path::Path::new(path);
    let sources = resbrowse::sources(path)?;
    let source = match source {
        Some(name) => sources
            .iter()
            .find(|s| s.label == name)
            .ok_or_else(|| format!("source not found: {name}"))?,
        None => sources.first().ok_or("no source")?,
    };
    let browser = ResBrowser::open(path, source)?;
    let mut out = String::new();
    for s in &sources {
        let _ = writeln!(out, "# source: {}", s.label);
    }
    for item in &browser.index.items {
        let primary = item.primary();
        let _ = writeln!(
            out,
            "{:?}\t{:?}\t{}\t{}\t[{}] {}\t{}",
            item.area,
            item.kind,
            item.display_name(),
            item.variants.len(),
            primary.qualifier,
            primary.path,
            item.total_size()
        );
    }
    Ok(out)
}

fn open(path: &str) -> Result<ApkReader, String> {
    ApkReader::open(path).map_err(|e| format!("cannot open {path}: {e}"))
}

fn cmd_badging(path: &str) -> Result<String, String> {
    // 归档包（XAPK / APKM / APKS）走与界面相同的加载流程：会合并分包信息。
    let p = std::path::Path::new(path);
    if apkinfo_core::info::ArchiveKind::from_path(p).is_archive() {
        let loaded = apkinfo_core::load::load(p).map_err(|e| e.to_string())?;
        return Ok(badging_text(&loaded.info.meta));
    }
    let mut reader = open(path)?;
    let meta = reader.parse().ok_or("no parsable AndroidManifest.xml")?;
    Ok(badging_text(&meta))
}

fn cmd_xml(path: &str, entry: &str) -> Result<String, String> {
    let reader = open(path)?;
    let bytes = reader
        .read_file(entry)
        .ok_or_else(|| format!("entry not found: {entry}"))?;
    if !axml::is_binary_xml(&bytes) {
        return Err(format!("{entry} is not a binary xml"));
    }
    axml::decompress_to_text(&bytes).map_err(|e| e.to_string())
}

fn cmd_res(path: &str) -> Result<String, String> {
    let mut reader = open(path)?;
    reader.parse();
    let resources = reader.resources();
    if resources.is_empty() && reader.resource_table().is_none() {
        return Err("resource table not available".into());
    }
    let mut out = String::new();
    for info in resources.values() {
        let refs: Vec<String> = info
            .references
            .iter()
            .map(|r| format!("0x{r:08x}"))
            .collect();
        let _ = writeln!(
            out,
            "{} {} -> {} | {} | {}",
            info.id_hex(),
            info.name(),
            info.file_paths.join(", "),
            info.colors.join(", "),
            refs.join(", ")
        );
    }
    Ok(out)
}

fn cmd_libs(path: &str) -> Result<String, String> {
    let rules = apkinfo_core::libchecker::bundled().ok_or("no bundled LibChecker rules")?;
    let loaded = apkinfo_core::load::load(std::path::Path::new(path)).map_err(|e| e.to_string())?;
    let info = &loaded.info;
    let report = apkinfo_core::libchecker::analyze(&rules, info);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "rules: v{} | sdks: {} | native libs: {} | components: {}",
        report.data_version,
        report.sdk_count(),
        info.native_libs.len(),
        info.meta.components.len()
    );
    if let Some(d) = &info.dex {
        let _ = writeln!(
            out,
            "dex: {} files, {} classes, {} packages, {:?}",
            d.dex_count,
            d.class_count,
            d.packages.len(),
            d.markers
        );
    }
    for g in &report.native {
        let mut names: Vec<&str> = g
            .items
            .iter()
            .map(|&i| info.native_libs[i].name.as_str())
            .collect();
        names.dedup();
        let abis: std::collections::BTreeSet<&str> = g
            .items
            .iter()
            .map(|&i| info.native_libs[i].abi.as_str())
            .collect();
        let _ = writeln!(
            out,
            "native  {} [{}] {:?}",
            g.label,
            abis.into_iter().collect::<Vec<_>>().join(","),
            names
        );
    }
    let unmatched: std::collections::BTreeSet<&str> = report
        .unmatched_native
        .iter()
        .map(|&i| info.native_libs[i].name.as_str())
        .collect();
    if !unmatched.is_empty() {
        let _ = writeln!(out, "native  (unmatched) {:?}", unmatched);
    }
    let pkg = info.meta.package_name.as_deref();
    for g in &report.components {
        let names: Vec<String> = g
            .items
            .iter()
            .zip(&g.sources)
            .map(|(&i, s)| {
                let c = &info.meta.components[i];
                format!(
                    "{:?}:{}{}",
                    c.kind,
                    c.short_name(pkg),
                    if *s == apkinfo_core::libchecker::MatchSource::Action {
                        "(action)"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        let _ = writeln!(out, "comp    {} ({}) {:?}", g.label, g.items.len(), names);
    }
    for g in &report.dex {
        let pkgs: Vec<&str> = g
            .items
            .iter()
            .map(|&i| report.dex_packages[i].as_str())
            .collect();
        let _ = writeln!(
            out,
            "dex     {} ({}) {:?}",
            g.label,
            pkgs.len(),
            &pkgs[..pkgs.len().min(3)]
        );
    }
    Ok(out)
}

fn opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map(T::to_string).unwrap_or_default()
}

fn quoted<T: ToString>(items: &[T]) -> String {
    items
        .iter()
        .map(|i| format!("'{}'", i.to_string()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 仿 Dart `_generateTextInfo` 的 aapt2 `dump badging` 风格文本。
fn badging_text(meta: &ApkMeta) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "package: name='{}' versionCode='{}' versionName='{}' compileSdkVersion='{}' compileSdkVersionCodename='{}'",
        opt(&meta.package_name),
        opt(&meta.version_code),
        opt(&meta.version_name),
        opt(&meta.compile_sdk_version),
        opt(&meta.compile_sdk_version_codename),
    );
    if let Some(v) = meta.min_sdk_version {
        let _ = writeln!(s, "sdkVersion:'{v}'");
    }
    if let Some(v) = meta.target_sdk_version {
        let _ = writeln!(s, "targetSdkVersion:'{v}'");
    }
    if let Some(l) = &meta.label {
        let _ = writeln!(s, "application-label:'{l}'");
    }
    for (loc, l) in &meta.labels {
        let _ = writeln!(s, "application-label-{loc}:'{l}'");
    }
    for (dpi, p) in &meta.icon_paths {
        let _ = writeln!(s, "application-icon-{dpi}:'{p}'");
    }
    let _ = writeln!(
        s,
        "application: label='{}' icon='{}'",
        opt(&meta.label),
        opt(&meta.application_icon)
    );
    for a in &meta.launchable_activities {
        let _ = writeln!(
            s,
            "launchable-activity: name='{}' label='{}' icon='{}'",
            opt(&a.name),
            opt(&a.label),
            opt(&a.icon)
        );
    }
    for p in &meta.permissions {
        let _ = writeln!(s, "uses-permission: name='{p}'");
    }
    for f in &meta.features {
        let _ = writeln!(s, "uses-feature: name='{f}'");
    }
    for f in &meta.features_not_required {
        let _ = writeln!(s, "uses-feature-not-required: name='{f}'");
    }
    if !meta.screen_sizes.is_empty() {
        let _ = writeln!(s, "supports-screens: {}", quoted(&meta.screen_sizes));
    }
    let _ = writeln!(s, "locales: '--_--' {}", quoted(&meta.locales));
    if !meta.densities.is_empty() {
        let _ = writeln!(s, "densities: {}", quoted(&meta.densities));
    }
    if !meta.native_codes.is_empty() {
        let _ = writeln!(s, "native-code: {}", quoted(&meta.native_codes));
    }
    s
}
