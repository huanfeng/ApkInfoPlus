//! 批量导出：把选中资源的文件原样写到目录或打成一个 zip。
//!
//! 目标路径来自 APK 里的条目名，属于不可信输入：每一段都经过 [`sanitize_segment`]，
//! `..`、绝对路径、Windows 保留字符都不会逃出目标目录。

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{Area, ResItem, Variant};

/// 导出后的文件怎么命名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    /// 按资源名还原 res 目录结构：`mipmap-xxxhdpi/ic_launcher.png`；assets 为 `assets/<相对路径>`。
    ResourceName,
    /// 保持包内原始路径：`res/-6.png`。
    OriginalPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub naming: Naming,
    /// 导出全部配置变体；否则每项只导出 [`ResItem::primary`]。
    pub all_variants: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub written: usize,
    /// 读不出来或写失败的包内路径。
    pub failed: Vec<String>,
}

/// 导出计划：（包内路径, 相对目标路径）。目标路径大小写不敏感地去重（重名加 `-1`、`-2`…），
/// 在 Windows 上也不会互相覆盖。
pub fn plan_export(items: &[&ResItem], opts: ExportOptions) -> Vec<(String, String)> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let variants: Vec<&Variant> = if opts.all_variants {
            item.variants.iter().collect()
        } else {
            vec![item.primary()]
        };
        for v in variants {
            let raw = match opts.naming {
                Naming::OriginalPath => v.path.clone(),
                Naming::ResourceName => resource_name_path(item, v),
            };
            let target = unique(&sanitize_path(&raw), &mut used, |_| false);
            out.push((v.path.clone(), target));
        }
    }
    out
}

/// 按资源名还原的相对路径。
fn resource_name_path(item: &ResItem, v: &Variant) -> String {
    match (item.area, item.resource_id) {
        (Area::Assets, _) => format!("assets/{}", item.name),
        (Area::Res, None) | (Area::Files, _) => v.path.clone(),
        (Area::Res, Some(_)) => {
            let dir = if v.qualifier.is_empty() {
                item.type_name.clone()
            } else {
                format!("{}-{}", item.type_name, v.qualifier)
            };
            let ext = match file_extension(&v.path) {
                "" if !v.ext.is_empty() => format!(".{}", v.ext),
                e => e.to_string(),
            };
            format!("{dir}/{}{ext}", item.readable_name())
        }
    }
}

/// 带点的扩展名；点九图保留 `.9.png`。没有扩展名时为空串。
fn file_extension(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.to_ascii_lowercase().ends_with(".9.png") {
        return &name[name.len() - 6..];
    }
    match name.rfind('.') {
        Some(i) if i > 0 => &name[i..],
        _ => "",
    }
}

/// 一段路径里去掉 Windows 不允许的字符与控制字符；`.` / `..` / 空段整段丢弃。
fn sanitize_segment(seg: &str) -> Option<String> {
    let s: String = seg
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut s = s.trim_end_matches([' ', '.']).to_string();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    // Windows 设备名（`con`、`nul.png`、`com1`…）不能当文件或目录名：在名字主干后加 `_`。
    let stem_len = s.find('.').unwrap_or(s.len());
    if is_reserved_name(&s[..stem_len]) {
        s.insert(stem_len, '_');
    }
    Some(s)
}

fn is_reserved_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit())
}

/// 包内路径 → 安全的相对路径（`/` 分隔）；全被丢弃时退回 `file`。
pub(crate) fn sanitize_path(path: &str) -> String {
    let parts: Vec<String> = path
        .split(['/', '\\'])
        .filter_map(sanitize_segment)
        .collect();
    if parts.is_empty() {
        "file".into()
    } else {
        parts.join("/")
    }
}

/// `path` 已占用（计划内重名或 `taken` 判定已存在）时在扩展名前加 `-1`、`-2`…
fn unique(path: &str, used: &mut HashSet<String>, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match path.rfind('.') {
        Some(i) if i > path.rfind('/').map_or(0, |s| s + 1) => {
            let ext = file_extension(path);
            (&path[..path.len() - ext.len()], ext)
        }
        _ => (path, ""),
    };
    let mut n = 0;
    loop {
        let cand = if n == 0 {
            path.to_string()
        } else {
            format!("{stem}-{n}{ext}")
        };
        if !used.contains(&cand.to_lowercase()) && !taken(&cand) {
            used.insert(cand.to_lowercase());
            return cand;
        }
        n += 1;
    }
}

/// 导出到哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// 写进这个目录（不存在则创建）；已有同名文件时加序号，不覆盖。
    Dir(PathBuf),
    /// 打成一个 zip 写到这个文件。
    Zip(PathBuf),
}

/// 按计划导出。`read` 读包内文件；`progress(已处理, 总数)` 每个文件之后回调一次。
pub fn export_files(
    plan: &[(String, String)],
    dest: &Destination,
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
    mut progress: impl FnMut(usize, usize),
) -> Result<ExportReport, String> {
    let mut report = ExportReport::default();
    match dest {
        Destination::Dir(dir) => {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let mut used = HashSet::new();
            for (i, (src, rel)) in plan.iter().enumerate() {
                let rel = unique(rel, &mut used, |p| dir.join(p).exists());
                match read(src).map(|b| write_file(&dir.join(&rel), &b)) {
                    Some(Ok(())) => report.written += 1,
                    Some(Err(e)) => {
                        log::warn!("export {src} -> {rel}: {e}");
                        report.failed.push(src.clone());
                    }
                    None => report.failed.push(src.clone()),
                }
                progress(i + 1, plan.len());
            }
        }
        Destination::Zip(file) => {
            // 先写同目录下的临时文件，成功后再换上去：中途出错不会留下残缺的 zip，
            // 也不会把用户选中的已有文件先截断。
            let mut part = file.as_os_str().to_owned();
            part.push(".part");
            let part = PathBuf::from(part);
            let result =
                write_zip(plan, &part, &mut read, &mut progress, &mut report).and_then(|()| {
                    std::fs::rename(&part, file).map_err(|e| format!("{}: {e}", file.display()))
                });
            if result.is_err() {
                let _ = std::fs::remove_file(&part);
            }
            result?;
        }
    }
    Ok(report)
}

fn write_zip(
    plan: &[(String, String)],
    file: &Path,
    read: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    progress: &mut impl FnMut(usize, usize),
    report: &mut ExportReport,
) -> Result<(), String> {
    let out = std::fs::File::create(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut w = zip::ZipWriter::new(std::io::BufWriter::new(out));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for (i, (src, rel)) in plan.iter().enumerate() {
        match read(src) {
            Some(bytes) => {
                w.start_file(rel.as_str(), opts)
                    .map_err(|e| e.to_string())?;
                w.write_all(&bytes).map_err(|e| e.to_string())?;
                report.written += 1;
            }
            None => report.failed.push(src.clone()),
        }
        progress(i + 1, plan.len());
    }
    w.finish().map_err(|e| e.to_string())?;
    Ok(())
}

fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
}
