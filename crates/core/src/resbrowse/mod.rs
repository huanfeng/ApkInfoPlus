//! 资源浏览：列出一个来源（APK、归档包里的某个 APK、App Bundle 的某个模块）里的
//! 资源文件与 `assets/`，并提供预览与导出需要的读取接口。
//!
//! 名字靠资源表还原：混淆包的文件名（`res/ZY.xml`）不可读，列表以 `@type/name` 为主，
//! 同一资源在各配置下的文件（`xxhdpi`、`night-v31`…）合成一项的多个变体。

mod export;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::aab;
use crate::apk::ApkReader;
use crate::arsc::ResourceTable;
use crate::icon::{self, IconCandidate, IconRenderer, IconSource, RgbaImage};
use crate::model::{ApkMeta, ResourceFile, ResourceInfo};

pub use export::{export_files, plan_export, Destination, ExportOptions, ExportReport, Naming};

/// 可浏览的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// 文件本身就是 APK。
    File,
    /// 归档包（XAPK / APKS / APKM / zip）里的一个 APK 条目。
    Nested { entry: String },
    /// App Bundle 的一个模块（`base`、功能模块）。
    Module { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// 界面上的名字：APK 文件名 / 归档内条目的文件名 / 模块名。
    pub label: String,
    pub kind: SourceKind,
}

/// 资源分类（界面的筛选按钮）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResKind {
    Image,
    /// 根元素是 `vector` / `animated-vector` 的 XML。
    Vector,
    Xml,
    Font,
    Other,
}

/// 资源所在区域：`res/`（含资源表管到的混淆路径）或 `assets/`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Res,
    Assets,
    /// 包内全部条目，按 zip 路径浏览（名字即完整路径）。
    Files,
}

/// 资源在某个配置下的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// 配置限定符；默认配置与资源表外的文件为空串。
    pub qualifier: String,
    pub density: u32,
    /// 包内完整路径。
    pub path: String,
    /// 解压后大小。
    pub size: u64,
    /// 本变体的分类：同一资源的变体可以格式不同（anydpi 的 XML + 各密度的 PNG）。
    pub kind: ResKind,
    /// 本变体文件格式的扩展名（不带点，小写）：路径里有就取路径的，没有时按文件头嗅探；未知为空串。
    pub ext: String,
}

/// 列表里的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResItem {
    pub area: Area,
    pub kind: ResKind,
    /// 资源表里的 ID；资源表外的文件为 `None`。
    pub resource_id: Option<u32>,
    /// 资源类型（`drawable`）；资源表外的文件为空串。
    pub type_name: String,
    /// 资源名；资源表外的文件为包内路径，assets 为相对 `assets/` 的路径。
    pub name: String,
    /// 至少一个，按密度从低到高、同密度按限定符排序。
    pub variants: Vec<Variant>,
    /// [`primary`](Self::primary) 变体的扩展名（筛选、列表显示用；导出按各变体自己的）。
    pub ext: String,
}

impl ResItem {
    /// 列表主列：`@drawable/ic_launcher`，资源表外的文件直接是路径。
    pub fn display_name(&self) -> String {
        match self.resource_id {
            Some(_) => format!("@{}/{}", self.type_name, self.readable_name()),
            None => self.name.clone(),
        }
    }

    /// 资源名；名字被混淆（aapt2 `--collapse-resource-names`）时换成资源 ID，免得几百项同名。
    pub fn readable_name(&self) -> String {
        match self.resource_id {
            Some(id) if self.name == OBFUSCATED_NAME => format!("0x{id:08x}"),
            _ => self.name.clone(),
        }
    }

    /// 预览与「只导出最优」时用的变体：密度最高的（anydpi 视为最高）；同档优先非 night，
    /// 再取 `vNN` 最高的（新系统上实际生效的那个），仍相同时取限定符最短的。
    pub fn primary(&self) -> &Variant {
        self.variants
            .iter()
            .rev()
            .max_by_key(|v| {
                (
                    density_rank(v.density),
                    !v.qualifier.split('-').any(|q| q == "night"),
                    sdk_of(&v.qualifier),
                    std::cmp::Reverse(v.qualifier.len()),
                )
            })
            .expect("ResItem 至少有一个变体（ResIndex::build 保证）")
    }

    /// [`primary`](Self::primary) 在 `variants` 里的下标。
    pub fn primary_index(&self) -> usize {
        let p = self.primary();
        self.variants
            .iter()
            .position(|v| std::ptr::eq(v, p))
            .unwrap_or(0)
    }

    pub fn total_size(&self) -> u64 {
        self.variants.iter().map(|v| v.size).sum()
    }
}

/// 限定符末尾的 `vNN`；没有为 0。
fn sdk_of(qualifier: &str) -> u32 {
    qualifier
        .rsplit('-')
        .next()
        .and_then(|q| q.strip_prefix('v'))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// 排序用的密度档位：默认 0 最低，anydpi 最高，nodpi 介于默认与具体密度之间。
fn density_rank(density: u32) -> u32 {
    match density {
        0xFFFE => u32::MAX,
        0xFFFF => 1,
        d => d,
    }
}

/// 一个来源的全部可浏览项。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResIndex {
    /// `res/` 项（资源表里的按 类型 / 名字 排序，资源表外的文件排在后面），之后是 assets 项（按路径），
    /// 最后是包内全部条目（[`Area::Files`]，按路径）。
    pub items: Vec<ResItem>,
}

/// assets / 包内某个目录下的直接内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirListing {
    /// 子目录名与其下（递归）全部文件在 [`ResIndex::items`] 里的下标，按名字排序。
    pub dirs: Vec<(String, Vec<usize>)>,
    /// 该目录下文件在 [`ResIndex::items`] 里的下标。
    pub files: Vec<usize>,
}

/// aapt2 折叠资源名后所有条目共用的名字。
const OBFUSCATED_NAME: &str = "0_resource_name_obfuscated";

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "avif", "heic"];
const FONT_EXTS: &[&str] = &["ttf", "otf", "ttc", "woff", "woff2"];

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

impl ResIndex {
    /// 建索引。`files`：包内全部条目与大小；`entries`：资源表里「值是文件」的条目；
    /// `prefix`：模块前缀（App Bundle 为 `base/`，APK 为空串）；`read(路径, 最多字节数)` 读文件开头，
    /// 用来认没有扩展名的文件与 drawable XML 的根元素。
    pub fn build(
        files: &[(String, u64)],
        entries: Vec<ResourceFile>,
        prefix: &str,
        mut read: impl FnMut(&str, usize) -> Option<Vec<u8>>,
    ) -> Self {
        let sizes: HashMap<&str, u64> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let mut by_id: BTreeMap<u32, ResItem> = BTreeMap::new();
        let mut mapped: HashSet<String> = HashSet::new();
        for e in entries {
            let Some(&size) = sizes.get(e.path.as_str()) else {
                continue;
            };
            mapped.insert(e.path.clone());
            let item = by_id.entry(e.resource_id).or_insert_with(|| ResItem {
                area: Area::Res,
                kind: ResKind::Other,
                resource_id: Some(e.resource_id),
                type_name: e.type_name.clone(),
                name: e.key_name.clone(),
                variants: Vec::new(),
                ext: String::new(),
            });
            if item.variants.iter().any(|v| v.path == e.path) {
                continue;
            }
            item.variants.push(Variant {
                qualifier: e.qualifier,
                density: e.density,
                path: e.path,
                size,
                kind: ResKind::Other,
                ext: String::new(),
            });
        }

        let mut res: Vec<ResItem> = by_id.into_values().collect();
        let res_dir = format!("{prefix}res/");
        let assets_dir = format!("{prefix}assets/");
        let mut unmapped = Vec::new();
        let mut assets = Vec::new();
        for (path, size) in files {
            let area = if path.starts_with(&res_dir) && !mapped.contains(path) {
                Area::Res
            } else if let Some(rel) = path.strip_prefix(&assets_dir).filter(|r| !r.is_empty()) {
                assets.push(single(Area::Assets, rel, path, *size));
                continue;
            } else {
                continue;
            };
            unmapped.push(single(area, path, path, *size));
        }
        res.sort_by(|a, b| (&a.type_name, &a.name).cmp(&(&b.type_name, &b.name)));
        unmapped.sort_by(|a, b| a.name.cmp(&b.name));
        assets.sort_by(|a, b| a.name.cmp(&b.name));

        let mut items = res;
        items.extend(unmapped);
        items.extend(assets);
        for item in &mut items {
            item.variants.sort_by(|a, b| {
                (density_rank(a.density), &a.qualifier)
                    .cmp(&(density_rank(b.density), &b.qualifier))
            });
            let (type_name, area, mapped) = (
                item.type_name.clone(),
                item.area,
                item.resource_id.is_some(),
            );
            for v in &mut item.variants {
                (v.kind, v.ext) = classify(&type_name, area, mapped, &v.path, &mut read);
            }
            let p = item.primary();
            (item.kind, item.ext) = (p.kind, p.ext.clone());
        }

        // 包内全部条目：res / assets 里分过类的沿用结果（矢量要读根元素，不重复读），
        // 其余只看扩展名，没有扩展名时读文件头。
        let known: HashMap<&str, (ResKind, &str)> = items
            .iter()
            .flat_map(|it| it.variants.iter())
            .map(|v| (v.path.as_str(), (v.kind, v.ext.as_str())))
            .collect();
        let mut all: Vec<ResItem> = files
            .iter()
            .map(|(path, size)| {
                let mut it = single(Area::Files, path, path, *size);
                let (kind, ext) = match known.get(path.as_str()) {
                    Some(&(k, e)) => (k, e.to_string()),
                    None => classify_plain(path, &mut read),
                };
                it.variants[0].kind = kind;
                it.variants[0].ext = ext.clone();
                (it.kind, it.ext) = (kind, ext);
                it
            })
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        items.extend(all);
        Self { items }
    }

    /// assets 下 `dir`（空串为根，否则以 `/` 结尾，如 `fonts/`）的直接子目录与文件。
    pub fn assets_listing(&self, dir: &str) -> DirListing {
        self.listing(Area::Assets, dir)
    }

    /// `area` 里 `dir`（空串为根，否则以 `/` 结尾）的直接子目录与文件。
    /// assets 相对 `assets/`，[`Area::Files`] 相对 zip 根。
    pub fn listing(&self, area: Area, dir: &str) -> DirListing {
        let mut dirs: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut files = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if item.area != area {
                continue;
            }
            let Some(rest) = item.name.strip_prefix(dir) else {
                continue;
            };
            match rest.split_once('/') {
                Some((sub, _)) => dirs.entry(sub.to_string()).or_default().push(i),
                None => files.push(i),
            }
        }
        DirListing {
            dirs: dirs.into_iter().collect(),
            files,
        }
    }
}

fn single(area: Area, name: &str, path: &str, size: u64) -> ResItem {
    ResItem {
        area,
        kind: ResKind::Other,
        resource_id: None,
        type_name: String::new(),
        name: name.to_string(),
        variants: vec![Variant {
            qualifier: String::new(),
            density: 0,
            path: path.to_string(),
            size,
            kind: ResKind::Other,
            ext: String::new(),
        }],
        ext: String::new(),
    }
}

/// 认文件头只读这么多字节。
const HEAD_BYTES: usize = 64;
/// 判断 drawable XML 是不是矢量时最多读这么多（更大的当普通 XML）。
const XML_SNIFF_MAX: usize = 1024 * 1024;

/// 一个文件的（分类, 扩展名）：先看扩展名，路径没有扩展名时才读文件头；
/// drawable / mipmap 的 XML 再看根元素，区分矢量与其它 drawable。
fn classify(
    type_name: &str,
    area: Area,
    mapped: bool,
    path: &str,
    read: &mut impl FnMut(&str, usize) -> Option<Vec<u8>>,
) -> (ResKind, String) {
    let mut ext = extension(path);
    if ext.is_empty() && area == Area::Res {
        if let Some(sniffed) = read(path, HEAD_BYTES).as_deref().and_then(sniff_ext) {
            ext = sniffed.to_string();
        }
    }
    if IMAGE_EXTS.contains(&ext.as_str()) {
        return (ResKind::Image, ext);
    }
    // font 类型下的 XML 是字族描述（font-family），归 XML 才能反编译查看。
    if FONT_EXTS.contains(&ext.as_str()) || (type_name == "font" && ext != "xml") {
        return (ResKind::Font, ext);
    }
    if ext != "xml" {
        return (ResKind::Other, ext);
    }
    let drawable = matches!(type_name, "drawable" | "mipmap") || (!mapped && area == Area::Res);
    if drawable {
        let root = read(path, XML_SNIFF_MAX).and_then(|b| icon::xml_root_name(&b));
        if matches!(root.as_deref(), Some("vector" | "animated-vector")) {
            return (ResKind::Vector, ext);
        }
    }
    (ResKind::Xml, ext)
}

/// 资源 / assets 以外的包内文件（清单、dex、so、签名文件…）：只按扩展名分，
/// 没有扩展名时读文件头。不读 XML 根元素——这里的 XML 不会是 drawable。
fn classify_plain(
    path: &str,
    read: &mut impl FnMut(&str, usize) -> Option<Vec<u8>>,
) -> (ResKind, String) {
    let mut ext = extension(path);
    if ext.is_empty() {
        if let Some(sniffed) = read(path, HEAD_BYTES).as_deref().and_then(sniff_ext) {
            ext = sniffed.to_string();
        }
    }
    let kind = if IMAGE_EXTS.contains(&ext.as_str()) {
        ResKind::Image
    } else if FONT_EXTS.contains(&ext.as_str()) {
        ResKind::Font
    } else if ext == "xml" {
        ResKind::Xml
    } else {
        ResKind::Other
    };
    (kind, ext)
}

/// 按文件头认格式（混淆包常把 `res/` 下的文件名缩短成没有扩展名的 `res/gR`）。
fn sniff_ext(b: &[u8]) -> Option<&'static str> {
    let ext = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "webp"
    } else if b.starts_with(b"GIF8") {
        "gif"
    } else if crate::axml::is_binary_xml(b) {
        "xml"
    } else if b.starts_with(&[0, 1, 0, 0]) || b.starts_with(b"true") {
        "ttf"
    } else if b.starts_with(b"OTTO") {
        "otf"
    } else if b.starts_with(b"ttcf") {
        "ttc"
    } else {
        return None;
    };
    Some(ext)
}

/// 列出文件里可浏览的来源：APK 只有自己；归档包是其中每个 APK（base 在前）；
/// App Bundle 是每个带资源的模块（base 在前）。
pub fn sources(path: &Path) -> Result<Vec<Source>, String> {
    let zip = crate::zip::Archive::open_file(path).map_err(|e| e.to_string())?;
    let names = zip.file_names();
    if names.iter().any(|n| n == "AndroidManifest.xml") {
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Ok(vec![Source {
            label,
            kind: SourceKind::File,
        }]);
    }
    if names.iter().any(|n| n == aab::MANIFEST) {
        let mut modules: Vec<String> = names
            .iter()
            .filter_map(|n| n.strip_suffix("/manifest/AndroidManifest.xml"))
            .filter(|m| !m.contains('/'))
            .map(str::to_owned)
            .collect();
        modules.sort_by_key(|m| (m != "base", m.clone()));
        return Ok(modules
            .into_iter()
            .map(|m| Source {
                label: m.clone(),
                kind: SourceKind::Module { name: m },
            })
            .collect());
    }
    let mut apks: Vec<String> = names
        .into_iter()
        .filter(|n| n.to_ascii_lowercase().ends_with(".apk"))
        .collect();
    if apks.is_empty() {
        return Err("no apk inside archive".into());
    }
    let base = crate::archive::find_base_apk(&apks);
    apks.sort_by_key(|a| (Some(a) != base.as_ref(), a.clone()));
    Ok(apks
        .into_iter()
        .map(|entry| Source {
            label: entry
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&entry)
                .to_string(),
            kind: SourceKind::Nested { entry },
        })
        .collect())
}

/// 打开着的一个来源：索引 + 读文件 / 渲染 / 反编译。
pub struct ResBrowser {
    reader: ApkReader,
    /// 渲染与反编译用的资源表摘要（名字、文件路径、颜色、引用）。
    resources: BTreeMap<u32, ResourceInfo>,
    pub index: ResIndex,
}

struct ReaderSource<'a>(&'a ApkReader);

impl IconSource for ReaderSource<'_> {
    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        self.0.read_file(path)
    }
    fn file_names(&mut self) -> Vec<String> {
        self.0.list_files()
    }
}

impl ResBrowser {
    /// 打开 `path` 里的 `source` 并建索引（大包要几百毫秒，调用方放后台线程）。
    pub fn open(path: &Path, source: &Source) -> Result<Self, String> {
        let reader = match &source.kind {
            SourceKind::File | SourceKind::Module { .. } => ApkReader::open(path),
            SourceKind::Nested { entry } => {
                let mut zip = crate::zip::Archive::open_file(path).map_err(|e| e.to_string())?;
                let bytes = zip.read(entry).map_err(|e| e.to_string())?;
                ApkReader::from_bytes(bytes)
            }
        }
        .map_err(|e| e.to_string())?;
        Ok(Self::from_reader(reader, source))
    }

    fn from_reader(reader: ApkReader, source: &Source) -> Self {
        let files = reader.file_sizes();
        let present: HashSet<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        let (prefix, entries, resources) = match &source.kind {
            SourceKind::Module { name } => {
                let prefix = format!("{name}/");
                let table = reader.read_file(&format!("{name}/resources.pb"));
                let entries = table
                    .as_deref()
                    .map(|b| aab::resource_files(b, name))
                    .unwrap_or_default();
                let mut resources = BTreeMap::new();
                if let Some(b) = &table {
                    aab::resources(b, name, &mut ApkMeta::default(), &mut resources);
                }
                (prefix, entries, resources)
            }
            _ => {
                let table = reader
                    .read_file("resources.arsc")
                    .and_then(|b| ResourceTable::parse(&b).ok());
                let entries = table
                    .as_ref()
                    .map(|t| t.resource_files(|p| present.contains(p)))
                    .unwrap_or_default();
                let resources = table
                    .as_ref()
                    .map(|t| t.resources_with(crate::icon::keep_render_string))
                    .unwrap_or_default();
                (String::new(), entries, resources)
            }
        };
        let index = ResIndex::build(&files, entries, &prefix, |p, n| reader.read_head(p, n));
        Self {
            reader,
            resources,
            index,
        }
    }

    /// 包内文件的原始字节。
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.reader.read_file(path)
    }

    /// 导出用的文件内容：`decompile_xml` 时二进制 XML（APK 的 AXML、App Bundle 的 protobuf）
    /// 反编译成文本，反编译失败或其它文件原样返回。
    ///
    /// 只读一个文件时用；批量导出用 [`with_file_bytes`](Self::with_file_bytes)。
    pub fn file_bytes(&self, path: &str, decompile_xml: bool) -> Option<Vec<u8>> {
        self.with_file_bytes(decompile_xml, |read| read(path))
    }

    /// 批量版 [`file_bytes`](Self::file_bytes)：整批共用一个渲染器。每建一个渲染器都要把
    /// 资源表重建一遍索引（大包十几毫秒），逐个文件新建时几千个 XML 要导出好几分钟。
    pub fn with_file_bytes<R>(
        &self,
        decompile_xml: bool,
        f: impl FnOnce(&mut dyn FnMut(&str) -> Option<Vec<u8>>) -> R,
    ) -> R {
        let mut src = ReaderSource(&self.reader);
        let mut renderer = decompile_xml.then(|| IconRenderer::new(&mut src, &self.resources));
        let mut read = |path: &str| -> Option<Vec<u8>> {
            let raw = self.read(path)?;
            let compiled = crate::axml::is_binary_xml(&raw)
                || (path.to_ascii_lowercase().ends_with(".xml") && !raw.starts_with(b"<"));
            if let (Some(renderer), true) = (renderer.as_mut(), compiled) {
                if let Some(text) = renderer.decompile_xml_uncached(path) {
                    return Some(text.into_bytes());
                }
            }
            Some(raw)
        };
        f(&mut read)
    }

    /// 全部资源的数量，按 [`Area`] 与 [`ResKind`] 分开（界面筛选按钮上的计数）。
    pub fn counts(&self, area: Area) -> BTreeMap<ResKind, usize> {
        let mut out = BTreeMap::new();
        for item in self.index.items.iter().filter(|i| i.area == area) {
            *out.entry(item.kind).or_default() += 1;
        }
        out
    }

    /// XML 反编译为文本（资源 ID 还原为名字）；assets 里的文本 XML 原样返回。
    pub fn decompile_xml(&self, path: &str) -> Option<String> {
        let bytes = self.read(path)?;
        if !crate::axml::is_binary_xml(&bytes)
            && std::str::from_utf8(&bytes).is_ok()
            && bytes.starts_with(b"<")
        {
            return String::from_utf8(bytes).ok();
        }
        let mut src = ReaderSource(&self.reader);
        IconRenderer::new(&mut src, &self.resources).decompile_xml(path)
    }

    /// 预览图：位图按原尺寸解码；XML drawable 渲染到 `size`×`size`（透明底）。
    pub fn render(&self, path: &str, size: u32) -> Option<RgbaImage> {
        let mut src = ReaderSource(&self.reader);
        let candidate = IconCandidate::from_path(path, None);
        IconRenderer::new(&mut src, &self.resources)
            .render_candidate(&candidate, size, true)
            .ok()
    }

    /// 矢量导出 SVG；不能导出时为 `None`。
    pub fn export_svg(&self, path: &str) -> Option<String> {
        let mut src = ReaderSource(&self.reader);
        let candidate = IconCandidate::from_path(path, None);
        IconRenderer::new(&mut src, &self.resources)
            .export_svg(&candidate)
            .ok()
    }

    /// 导出 PNG：PNG 位图原样，其余渲染（位图按原尺寸，XML 按 `default_size`）后编码。
    pub fn export_png(&self, path: &str, default_size: u32) -> Option<Vec<u8>> {
        let mut src = ReaderSource(&self.reader);
        let mut candidate = IconCandidate::from_path(path, None);
        let mut renderer = IconRenderer::new(&mut src, &self.resources);
        renderer.annotate(&mut candidate);
        let raw = renderer.raw_bytes(&candidate);
        icon::export_png_bytes(&candidate, raw, default_size, |size| {
            renderer.render_candidate(&candidate, size, true).ok()
        })
    }
}

#[cfg(test)]
mod tests;
