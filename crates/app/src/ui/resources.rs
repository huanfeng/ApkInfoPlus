//! 「资源」标签页：浏览并导出 res/ 与 assets/ 里的文件（issue #2 第 7 条）。
//!
//! 第一次切到本页时才在后台建索引（大包要几百毫秒，归档包里的分包还要先解出来）。
//! 列表数据 `rows` 由搜索词信号派生：windui 的筛选按钮、下拉都没有「值变了」回调，
//! 所以分类 / 区域 / 目录切换时都顺手 [`ResState::refresh`] 一下搜索词，让虚拟列表重算。

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use apkinfo_core::icon::{bitmap_dimensions, RgbaImage};
use apkinfo_core::info::format_file_size;
use apkinfo_core::resbrowse::{
    self, Area, Destination, ExportOptions, Naming, ResBrowser, ResIndex, ResItem, ResKind, Source,
    Variant,
};
use windui::core::EventCtx;
use windui::prelude::*;

use super::{mono_family, readonly_text_block, res_columns, shorten, TAB_PAD};
use crate::icons;
use crate::state::{AppState, Doc, Msg};
use crate::theme::{CARD_BLUE, CARD_GREEN, CARD_ORANGE, CARD_PURPLE};

/// 列表行高：两行文字（名字 + 路径）。
const ROW_H: i32 = 44;
/// 右侧预览栏宽度。
/// 预览渲染尺寸（矢量 / XML drawable）。
const PREVIEW_SIZE: u32 = 256;
/// 单项「导出 PNG」时矢量的边长。
const EXPORT_PNG_SIZE: u32 = 1024;
/// 「其他」类文件只在小于这个大小且是 UTF-8 时当文本预览。预览框只显示节选
/// （见 `text_excerpt`），这个上限只决定「复制内容」能不能拿到全文。
const TEXT_PREVIEW_MAX: usize = 2 * 1024 * 1024;
/// 选中行的底色（亮暗主题都看得出）。
const SELECTED_BG: Color = Color::rgba(0x2F, 0x7B, 0xF5, 0x24);

/// 分类筛选：下标 0 是全部，其余依次对应。
const KINDS: [Option<ResKind>; 6] = [
    None,
    Some(ResKind::Image),
    Some(ResKind::Vector),
    Some(ResKind::Xml),
    Some(ResKind::Font),
    Some(ResKind::Other),
];

/// 列表里的一行。
#[derive(Clone)]
pub enum ResRow {
    /// 目录浏览时的「上一级」。
    Up,
    /// 子目录：名字与其下（递归、按分类筛过的）全部文件在索引里的下标。
    Dir(Rc<str>, Rc<[usize]>),
    /// [`ResIndex::items`] 的下标。
    Item(usize),
}

/// 一次预览的结果（后台线程算好送回）。
pub struct ResPreview {
    pub item: usize,
    pub variant: usize,
    pub image: Option<RgbaImage>,
    /// 位图的原始像素尺寸。
    pub dims: Option<(u32, u32)>,
    /// XML 反编译文本 / 小文本文件内容（完整原文，复制用）。
    pub text: Option<String>,
    /// 预览框里显示的节选（见 `text_excerpt`）。
    pub excerpt: Option<crate::text_excerpt::Excerpt>,
}

pub enum ResMsg {
    Opened {
        gen: u64,
        result: Result<(Vec<Source>, usize, Arc<ResBrowser>), String>,
    },
    Preview {
        gen: u64,
        token: u64,
        preview: ResPreview,
    },
    Exported(Result<(PathBuf, usize, usize), String>),
}

/// 每个文档一份的页面状态。
pub struct ResState {
    /// 是否已经发起过建索引（切到本页时置位）。
    started: Cell<bool>,
    pub error: Signal<String>,
    pub sources: Signal<Vec<Source>>,
    pub source_label: Signal<String>,
    pub browser: Signal<Option<Arc<ResBrowser>>>,
    /// 各区域（res / assets / 文件）× 分类的计数，下标同 [`KINDS`]。
    counts: Signal<[[usize; 6]; AREAS.len()]>,
    /// [`AREAS`] 的下标：0 = res，1 = 包内全部文件。
    pub area: Signal<usize>,
    /// [`KINDS`] 的下标。
    pub kind: Signal<usize>,
    pub query: Signal<String>,
    /// 文件模式的当前目录（空串为根，否则以 `/` 结尾）。
    pub dir: Signal<String>,
    /// 当前列表（由 `query` 派生，见模块说明）。
    pub rows: Signal<Vec<ResRow>>,
    pub selected: Signal<Option<usize>>,
    pub variant: Signal<usize>,
    pub checked: Signal<BTreeSet<usize>>,
    pub preview: Signal<Vec<Rc<ResPreview>>>,
    pub preview_text: Signal<String>,
    /// 矢量预览切到「源码」。
    pub show_source: Signal<usize>,
    preview_token: Cell<u64>,
}

/// 派生 `rows` 的缓存键：这些都没变就复用上次的结果。
#[derive(Clone, PartialEq)]
struct FilterKey {
    query: String,
    area: usize,
    kind: usize,
    dir: String,
    browser: u64,
}

impl ResState {
    /// 须在文档的 `SignalScope` 里调用（派生信号也要随文档回收）。
    pub fn new() -> Self {
        let query = signal(String::new());
        let area = signal(0usize);
        let kind = signal(0usize);
        let dir = signal(String::new());
        let browser: Signal<Option<Arc<ResBrowser>>> = signal(None);
        let cache: RefCell<Option<(FilterKey, Vec<ResRow>)>> = RefCell::new(None);
        let rows = query.map(move |q| {
            let key = FilterKey {
                query: q.trim().to_lowercase(),
                area: area.get(),
                kind: kind.get(),
                dir: dir.get(),
                browser: browser.version(),
            };
            if let Some((k, rows)) = &*cache.borrow() {
                if *k == key {
                    return rows.clone();
                }
            }
            let rows = browser.with(|b| {
                b.as_ref()
                    .map(|b| filter_rows(&b.index, &key))
                    .unwrap_or_default()
            });
            *cache.borrow_mut() = Some((key, rows.clone()));
            rows
        });
        Self {
            started: Cell::new(false),
            error: signal(String::new()),
            sources: signal(Vec::new()),
            source_label: signal(String::new()),
            browser,
            counts: signal([[0; 6]; AREAS.len()]),
            area,
            kind,
            query,
            dir,
            rows,
            selected: signal(None),
            variant: signal(0),
            checked: signal(BTreeSet::new()),
            preview: signal(Vec::new()),
            preview_text: signal(String::new()),
            show_source: signal(0),
            preview_token: Cell::new(0),
        }
    }

    /// 重新解析 / 关闭文档时清空（放掉打开着的分包与索引）。
    pub fn reset(&self) {
        self.started.set(false);
        self.error.set(String::new());
        self.sources.set(Vec::new());
        self.source_label.set(String::new());
        self.browser.set(None);
        self.counts.set([[0; 6]; AREAS.len()]);
        self.dir.set(String::new());
        self.clear_selection();
        self.refresh();
    }

    fn clear_selection(&self) {
        // 作废还在路上的预览：切换来源后它的下标指向的是新索引里的别的项。
        self.preview_token.set(self.preview_token.get() + 1);
        self.selected.set(None);
        self.variant.set(0);
        self.checked.set(BTreeSet::new());
        self.preview.set(Vec::new());
        self.preview_text.set(String::new());
    }

    /// 让 `rows` 重算（见模块说明）。
    pub fn refresh(&self) {
        self.query.update(|_| {});
    }

    fn item(&self, i: usize) -> Option<ResItem> {
        self.browser
            .with(|b| b.as_ref().and_then(|b| b.index.items.get(i).cloned()))
    }
}

impl Default for ResState {
    fn default() -> Self {
        Self::new()
    }
}

fn kind_matches(filter: usize, kind: ResKind) -> bool {
    KINDS
        .get(filter)
        .copied()
        .flatten()
        .is_none_or(|k| k == kind)
}

/// 分段的区域，下标即 `ResState::area`。assets 不单列：它就是「文件」里的 `assets/` 目录。
const AREAS: [Area; 2] = [Area::Res, Area::Files];

fn area_of(i: usize) -> Area {
    AREAS.get(i).copied().unwrap_or(Area::Res)
}

/// 按目录浏览的区域（没有搜索词时）。
fn browses_dirs(area: Area) -> bool {
    matches!(area, Area::Assets | Area::Files)
}

/// 面包屑里目录前面的根：assets 相对 `assets/`，文件模式相对 zip 根。
fn dir_root(area: Area) -> &'static str {
    match area {
        Area::Assets => "assets/",
        _ => "/",
    }
}

fn filter_rows(index: &ResIndex, key: &FilterKey) -> Vec<ResRow> {
    let area = area_of(key.area);
    if browses_dirs(area) && key.query.is_empty() {
        let listing = index.listing(area, &key.dir);
        let mut rows = Vec::new();
        if !key.dir.is_empty() {
            rows.push(ResRow::Up);
        }
        // 按分类筛过后空了的目录不列。
        rows.extend(listing.dirs.into_iter().filter_map(|(name, items)| {
            let items: Rc<[usize]> = items
                .into_iter()
                .filter(|&i| kind_matches(key.kind, index.items[i].kind))
                .collect();
            (!items.is_empty()).then(|| ResRow::Dir(name.into(), items))
        }));
        rows.extend(
            listing
                .files
                .into_iter()
                .filter(|&i| kind_matches(key.kind, index.items[i].kind))
                .map(ResRow::Item),
        );
        return rows;
    }
    index
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.area == area && kind_matches(key.kind, it.kind))
        .filter(|(_, it)| key.query.is_empty() || item_matches(it, &key.query))
        .map(|(i, _)| ResRow::Item(i))
        .collect()
}

fn item_matches(item: &ResItem, query: &str) -> bool {
    item.display_name().to_lowercase().contains(query)
        || item
            .variants
            .iter()
            .any(|v| v.path.to_lowercase().contains(query))
}

/// 这些行涵盖的全部资源（目录展开成其下的文件）。
fn row_items(rows: &[ResRow]) -> Vec<usize> {
    let mut out = Vec::new();
    for row in rows {
        match row {
            ResRow::Item(i) => out.push(*i),
            ResRow::Dir(_, items) => out.extend(items.iter().copied()),
            ResRow::Up => {}
        }
    }
    out
}

/// 当前列表里的全部资源（目录模式下子目录里的也算），供「导出列表」用。
fn listed_items(doc: &Doc) -> Vec<usize> {
    doc.res.rows.with(|r| row_items(r))
}

// ---------------------------------------------------------------------------
// 后台任务

/// 截图模式：索引与预览同步完成，截图里才看得到结果（见 `actions::load_sync`）。
static SYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 截图模式下随文档一起同步建好索引。
pub fn load_sync(doc: &Doc) {
    SYNC.store(true, std::sync::atomic::Ordering::Relaxed);
    let path = doc.path.get();
    let result = open_source(&path, Vec::new(), None);
    doc.res.started.set(true);
    apply_opened(doc, result);
}

fn open_source(
    path: &std::path::Path,
    known: Vec<Source>,
    source: Option<usize>,
) -> Result<(Vec<Source>, usize, Arc<ResBrowser>), String> {
    let sources = if known.is_empty() {
        resbrowse::sources(path)?
    } else {
        known
    };
    let idx = source.unwrap_or(0).min(sources.len().saturating_sub(1));
    let source = sources.get(idx).ok_or("no source")?;
    let browser = ResBrowser::open(path, source)?;
    Ok((sources, idx, Arc::new(browser)))
}

/// 建索引（`source` 为 `None` 时先列来源、打开第一个）。只读信号、不写：本函数可能在
/// `visible_when` 的求值里被调用。
fn start_open(state: &AppState, doc: &Doc, source: Option<usize>) {
    let path = doc.path.get();
    let gen = doc.gen.get();
    let known = doc.res.sources.get();
    let tx = state.tx.clone();
    thread::spawn(move || {
        // panic 也要回一条消息，否则「正在读取资源」会一直挂着。
        let result = crate::actions::guarded("资源索引", || open_source(&path, known, source));
        let _ = tx.send(Msg::Res(ResMsg::Opened { gen, result }));
    });
}

fn switch_source(state: &AppState, doc: &Doc, idx: usize) {
    let r = &doc.res;
    r.browser.set(None);
    r.error.set(String::new());
    r.dir.set(String::new());
    r.clear_selection();
    r.refresh();
    if SYNC.load(std::sync::atomic::Ordering::Relaxed) {
        let result = open_source(&doc.path.get(), r.sources.get(), Some(idx));
        apply_opened(doc, result);
        return;
    }
    start_open(state, doc, Some(idx));
}

fn select(state: &AppState, doc: &Doc, item: usize, variant: usize) {
    let r = &doc.res;
    let Some(browser) = r.browser.get() else {
        return;
    };
    let Some(it) = r.item(item) else { return };
    // `usize::MAX`：点列表行，预览该项的最优变体（与列表行显示的那个一致）。
    let variant = if variant == usize::MAX {
        it.primary_index()
    } else {
        variant.min(it.variants.len() - 1)
    };
    r.selected.set(Some(item));
    r.variant.set(variant);
    r.preview.set(Vec::new());
    r.preview_text.set(String::new());
    let token = r.preview_token.get() + 1;
    r.preview_token.set(token);
    if SYNC.load(std::sync::atomic::Ordering::Relaxed) {
        apply_preview(doc, build_preview(&browser, &it, item, variant));
        return;
    }
    let gen = doc.gen.get();
    let tx = state.tx.clone();
    thread::spawn(move || {
        let preview = crate::actions::guarded("资源预览", || {
            Ok(build_preview(&browser, &it, item, variant))
        })
        .unwrap_or_else(|e| ResPreview {
            item,
            variant,
            image: None,
            dims: None,
            excerpt: Some(excerpt(&e)),
            text: Some(e),
        });
        let _ = tx.send(Msg::Res(ResMsg::Preview {
            gen,
            token,
            preview,
        }));
    });
}

fn build_preview(browser: &ResBrowser, it: &ResItem, item: usize, variant: usize) -> ResPreview {
    {
        let v = &it.variants[variant];
        let path = v.path.clone();
        let renderable = match v.kind {
            ResKind::Image | ResKind::Vector => true,
            ResKind::Xml => match it.area {
                Area::Res => {
                    matches!(it.type_name.as_str(), "drawable" | "mipmap")
                        || it.resource_id.is_none()
                }
                // 文件模式不知道资源类型：res/ 下的 XML 都试着渲染，渲染不出来就只看源码。
                // App Bundle 的路径前面还有模块名（`base/res/…`）。
                Area::Files => {
                    path.starts_with("res/")
                        || path
                            .split_once('/')
                            .is_some_and(|(_, rest)| rest.starts_with("res/"))
                }
                Area::Assets => false,
            },
            _ => false,
        };
        let image = renderable
            .then(|| browser.render(&path, PREVIEW_SIZE))
            .flatten();
        let dims = (v.kind == ResKind::Image)
            .then(|| browser.read(&path).as_deref().and_then(bitmap_dimensions))
            .flatten();
        let text = match v.kind {
            ResKind::Vector | ResKind::Xml => browser.decompile_xml(&path),
            // 先看条目声明的大小再读，大文件不进内存。
            ResKind::Other if v.size <= TEXT_PREVIEW_MAX as u64 => browser
                .read(&path)
                .filter(|b| b.len() <= TEXT_PREVIEW_MAX)
                .and_then(|b| String::from_utf8(b).ok()),
            _ => None,
        };
        ResPreview {
            item,
            variant,
            image,
            dims,
            // 节选也在后台线程里算：几百 KB 的文本逐字符扫一遍不该占界面线程。
            excerpt: text.as_deref().map(excerpt),
            text,
        }
    }
}

/// 预览框显示的节选：大文本一整行交给文本框排版会卡死界面。
fn excerpt(text: &str) -> crate::text_excerpt::Excerpt {
    use crate::text_excerpt::{excerpt, LINE_CHARS, MAX_BYTES};
    excerpt(text, MAX_BYTES, LINE_CHARS)
}

fn apply_preview(doc: &Doc, preview: ResPreview) {
    let r = &doc.res;
    r.preview_text.set(
        preview
            .excerpt
            .as_ref()
            .map(|e| e.text.clone())
            .unwrap_or_default(),
    );
    r.show_source.set(usize::from(
        preview.image.is_none() && preview.text.is_some(),
    ));
    r.preview.set(vec![Rc::new(preview)]);
}

fn apply_opened(doc: &Doc, result: Result<(Vec<Source>, usize, Arc<ResBrowser>), String>) {
    let r = &doc.res;
    match result {
        Ok((sources, idx, browser)) => {
            r.source_label.set(
                sources
                    .get(idx)
                    .map(|s| s.label.clone())
                    .unwrap_or_default(),
            );
            r.sources.set(sources);
            let mut counts = [[0usize; 6]; AREAS.len()];
            for (a, area) in AREAS.into_iter().enumerate() {
                let c = browser.counts(area);
                for (k, kind) in KINDS.iter().enumerate() {
                    counts[a][k] = match kind {
                        None => c.values().sum(),
                        Some(kind) => c.get(kind).copied().unwrap_or(0),
                    };
                }
            }
            r.counts.set(counts);
            r.browser.set(Some(browser));
            r.error.set(String::new());
        }
        Err(e) => r.error.set(e),
    }
    r.refresh();
}

pub fn on_msg(state: &AppState, ctx: &mut EventCtx, msg: ResMsg) {
    match msg {
        ResMsg::Opened { gen, result } => {
            if let Some(doc) = state.doc_by_gen(gen) {
                apply_opened(&doc, result);
            }
        }
        ResMsg::Preview {
            gen,
            token,
            preview,
        } => {
            if let Some(doc) = state.doc_by_gen(gen) {
                if doc.res.preview_token.get() == token {
                    apply_preview(&doc, preview);
                }
            }
        }
        ResMsg::Exported(result) => {
            state.res_export.running.set(false);
            match result {
                Ok((dest, written, 0)) => ctx.toast_ok(tr!(
                    "res.export_done",
                    count = written as i64,
                    path = shorten(&dest.display().to_string(), 60)
                )),
                Ok((dest, written, failed)) => ctx.toast_err(tr!(
                    "res.export_partial",
                    count = written as i64,
                    failed = failed as i64,
                    path = shorten(&dest.display().to_string(), 60)
                )),
                Err(e) => ctx.toast_err(tr!("icon.export_failed", error = e)),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 页面

/// `tab_index`：本页在标签条里的位置，切到本页时才开始建索引。
pub fn page(state: &AppState, doc: &Rc<Doc>, tab_index: usize) -> Element {
    // 懒加载：本页第一次可见时发起。只读信号、置 Cell、起线程，不写信号。
    let loader = {
        let st = state.clone();
        let d = doc.clone();
        move || {
            if d.tab.get() == tab_index && !d.res.started.get() {
                d.res.started.set(true);
                start_open(&st, &d, None);
            }
            true
        }
    };
    let r = &doc.res;
    let (browser, error) = (r.browser, r.error);
    let loading = centered(Element::label(t!("res.loading")).fg_role(Role::TextMuted))
        .visible_when(move || browser.with(Option::is_none) && error.with(String::is_empty));
    // 某个来源打不开时仍要能换到别的来源，所以出错页上也放一个来源菜单。
    let failed = centered(
        Element::col()
            .cross(Align::Center)
            .spacing(10)
            .child(Element::label(t!("res.load_failed", error = error)).fg_role(Role::Danger))
            .child(source_menu(state, doc)),
    )
    .visible_when(move || !error.with(String::is_empty));
    let ready = Element::col()
        .fill()
        .spacing(8)
        .child(toolbar(state, doc))
        .child(breadcrumb(doc))
        .child(
            // 列表与预览之间可拖；比例各文档共用，退出时写回配置。
            Element::split_opts(
                Axis::Horizontal,
                list(state, doc).height_match(),
                preview_panel(state, doc),
                state.res_split_ratio,
                SplitOpts {
                    thickness: 10,
                    min: crate::config::RES_SPLIT_RANGE.0,
                    max: crate::config::RES_SPLIT_RANGE.1,
                },
            )
            .width_match()
            .weight(1.0),
        )
        .visible_when(move || browser.with(Option::is_some));
    // 懒加载挂在内层：`Element::tabs*` 会给每页的**根节点**另设 `visible_when`（按选中
    // 标签显隐），挂在根上的条件会被覆盖、永远不求值，索引也就永远不开始建。
    Element::stack().fill().child(
        Element::stack()
            .fill()
            .padding(TAB_PAD)
            .visible_when(loader)
            .child(loading)
            .child(failed)
            .child(ready),
    )
}

/// 铺满父容器、内容居中。
fn centered(el: Element) -> Element {
    Element::stack().fill().child(el.align(Align::Center))
}

/// 分段按钮里的一段：选中与未选中两套外观，用 `visible_when` 互斥切换。
fn chip(
    label: impl Into<TextContent> + Clone,
    active: impl Fn() -> bool + Clone + 'static,
    on_click: impl Fn(&mut EventCtx) + Clone + 'static,
) -> Element {
    let on_active = active.clone();
    let click = on_click.clone();
    let on = Element::row()
        .clickable()
        .on_click(move |ctx| click(ctx))
        .padding_xy(10, 4)
        .corner(6.0)
        .bg_role(Role::Surface)
        .border_role(Role::Border, 1)
        .child(
            Element::label(label.clone())
                .font_size(12.5)
                .font_weight(600),
        )
        .visible_when(on_active);
    let off = Element::row()
        .clickable()
        .on_click(move |ctx| on_click(ctx))
        .padding_xy(10, 4)
        .corner(6.0)
        .child(
            Element::label(label)
                .font_size(12.5)
                .fg_role(Role::TextMuted),
        )
        .visible_when(move || !active());
    Element::row().child(on).child(off)
}

fn segment_group(children: Vec<Element>) -> Element {
    Element::row()
        .cross(Align::Center)
        .padding(2)
        .corner(8.0)
        .bg_role(Role::SurfaceAlt)
        .children(children)
}

fn kind_label_key(k: usize) -> &'static str {
    match k {
        1 => "res.kind.image",
        2 => "res.kind.vector",
        3 => "res.kind.xml",
        4 => "res.kind.font",
        5 => "res.kind.misc",
        _ => "res.kind.all",
    }
}

fn toolbar(state: &AppState, doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let (area, kind, counts, query, dir) = (r.area, r.kind, r.counts, r.query, r.dir);
    let area_chips = (0..AREAS.len())
        .map(|a| {
            let d = doc.clone();
            chip(
                match AREAS[a] {
                    Area::Res => t!("res.area.res"),
                    _ => t!("res.area.files"),
                },
                move || area.get() == a,
                move |_| {
                    area.set(a);
                    d.res.dir.set(String::new());
                    d.res.refresh();
                },
            )
        })
        .collect();
    let kind_chips = (0..KINDS.len())
        .map(|k| {
            let d = doc.clone();
            // 计数随区域变：由搜索词派生，区域切换时一起刷新；文案用 `t!` 延迟到绘制时取。
            let n =
                query.map(move |_| counts.with(|c| c[area.get().min(AREAS.len() - 1)][k]) as i64);
            let label = t!(kind_label_key(k), count = n);
            chip(
                label,
                move || kind.get() == k,
                move |_| {
                    kind.set(k);
                    d.res.refresh();
                },
            )
        })
        .collect();
    let _ = dir;
    let source_menu = source_menu(state, doc);
    Element::flow()
        .width_match()
        .spacing(10)
        .run_spacing(8)
        .child(segment_group(area_chips))
        .child(segment_group(kind_chips))
        .child(
            Element::text_input(query, t!("res.search"))
                .leading_icon('⌕')
                .width(240),
        )
        .child(source_menu)
}

/// 来源切换（归档包 / App Bundle 有多个来源时才显示）。
fn source_menu(state: &AppState, doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let st = state.clone();
    let d = doc.clone();
    let sources = r.sources;
    Element::button(t!("res.source", name = r.source_label))
        .small()
        .neutral()
        .outline_soft()
        .icon_content(icons::gray("layers"))
        .tooltip(t!("res.source_tip"))
        .on_click(move |ctx| {
            let items = sources
                .get()
                .into_iter()
                .enumerate()
                .map(|(i, s)| {
                    let st = st.clone();
                    let d = d.clone();
                    windui::event::MenuItem::run(
                        s.label,
                        move |_ctx| switch_source(&st, &d, i),
                        false,
                    )
                })
                .collect();
            let mut req = windui::event::MenuRequest::below(ctx.bounds(), items);
            req.click_through = false;
            ctx.show_menu_request(req);
        })
        .visible_when(move || sources.with(|s| s.len() > 1))
}

/// 目录模式（assets / 文件）下的当前路径。
fn breadcrumb(doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let (area, query, dir) = (r.area, r.query, r.dir);
    Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(6)
        .child(Element::image_content(icons::gray("folder")).size(14, 14))
        .child(
            Element::label(
                query.map(move |_| format!("{}{}", dir_root(area_of(area.get())), dir.get())),
            )
            .font_size(12.5)
            .font_family(mono_family())
            .fg_role(Role::TextMuted),
        )
        .visible_when(move || {
            browses_dirs(area_of(area.get())) && query.with(|q| q.trim().is_empty())
        })
}

fn kind_icon(kind: ResKind) -> (&'static str, Color) {
    match kind {
        ResKind::Image => ("image", CARD_GREEN),
        ResKind::Vector => ("pen_tool", CARD_BLUE),
        ResKind::Xml => ("code", CARD_PURPLE),
        ResKind::Font => ("type", CARD_ORANGE),
        ResKind::Other => ("file", icons::ICON_GRAY),
    }
}

fn icon_tile(name: &str, color: Color) -> Element {
    Element::stack()
        .size(30, 30)
        .corner(7.0)
        .bg(color.scale_alpha(0.12))
        .child(
            Element::image_content(icons::content(name, color))
                .size(16, 16)
                .align_xy(Align::Center, Align::Center),
        )
}

fn list(state: &AppState, doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let weights = state.res_col_weights;
    let on_resized: res_columns::OnResized = {
        let st = state.clone();
        Rc::new(move |w: &[f32]| {
            let w = w.to_vec();
            st.update_config(|c| c.res_col_weights = w);
        })
    };
    let head = |title: windui::i18n::Message, col: usize| {
        col_cell(
            weights,
            col,
            Element::label(title)
                .font_size(12.0)
                .fg_role(Role::TextMuted)
                .max_lines(1)
                .truncate(Truncate::End),
        )
    };
    let handle = |boundary: usize| {
        Element::leaf()
            .height_match()
            .widget(res_columns::ColHandle::new(
                weights,
                boundary,
                on_resized.clone(),
            ))
    };
    let header = Element::row()
        .width_match()
        .height(28)
        .padding_xy(10, 0)
        .cross(Align::Center)
        .bg_role(Role::SurfaceAlt)
        .child(
            Element::row()
                .width(LEAD_W)
                .cross(Align::Center)
                .child(check_all(doc)),
        )
        .child(head(t!("res.col.name"), 0))
        .child(handle(0))
        .child(head(t!("res.col.config"), 1))
        .child(handle(1))
        .child(head(t!("res.col.size"), 2));
    let body = {
        let st = state.clone();
        let d = doc.clone();
        Element::virtual_list(r.rows, ROW_H, move |_, row| list_row(&st, &d, row))
    };
    let rows = r.rows;
    let empty = centered(Element::label(t!("res.empty")).fg_role(Role::TextMuted))
        .visible_when(move || rows.with(Vec::is_empty));
    Element::col()
        .fill()
        .corner(8.0)
        .border_role(Role::Border, 1)
        .child(header)
        .child(Element::divider())
        .child(
            Element::col()
                .width_match()
                .weight(1.0)
                .child(body.visible_when(move || rows.with(|r| !r.is_empty())))
                .child(empty),
        )
        .child(Element::divider())
        .child(bottom_bar(state, doc))
}

fn list_row(state: &AppState, doc: &Rc<Doc>, row: ResRow) -> Element {
    let r = &doc.res;
    let weights = state.res_col_weights;
    // 列与列之间不留 spacing（间距在单元格右内边距里），否则与带零宽手柄的表头对不齐。
    let base = Element::row()
        .width_match()
        .height(ROW_H)
        .padding_xy(10, 0)
        .cross(Align::Center)
        .clickable();
    match row {
        ResRow::Up => {
            let d = doc.clone();
            base.on_click(move |_| {
                d.res.dir.update(|dir| {
                    let trimmed = dir.trim_end_matches('/');
                    *dir = match trimmed.rfind('/') {
                        Some(i) => format!("{}/", &trimmed[..i]),
                        None => String::new(),
                    };
                });
                d.res.refresh();
            })
            .child(lead(
                Element::leaf().width(18),
                icon_tile("chevron_left", icons::ICON_GRAY),
            ))
            .child(Element::label(t!("res.up")).weight(1.0))
        }
        ResRow::Dir(name, items) => {
            let d = doc.clone();
            let sub = name.clone();
            let n = items.len();
            let menu = {
                let (st, d) = (state.clone(), doc.clone());
                let (name, items) = (name.clone(), items.clone());
                move || dir_menu(&st, &d, &name, &items)
            };
            let check = {
                let items = items.clone();
                tri_check(r.checked, move || items.clone())
            };
            base.on_click(move |_| enter_dir(&d, &sub))
                .on_context_menu(menu)
                .child(lead(check, icon_tile("folder", CARD_ORANGE)))
                .child(col_cell(
                    weights,
                    0,
                    Element::label(name.to_string())
                        .font_family(mono_family())
                        .font_size(12.5)
                        .max_lines(1)
                        .truncate(Truncate::End),
                ))
                // 文件数横跨配置、大小两列。
                .child(
                    Element::label(t!("res.files_count", count = n as i64))
                        .font_size(12.0)
                        .fg_role(Role::TextMuted)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .weight_when(move || {
                            res_columns::weight(weights, 1) + res_columns::weight(weights, 2)
                        }),
                )
        }
        ResRow::Item(i) => {
            let Some(item) = r.item(i) else {
                return base;
            };
            let (selected, checked) = (r.selected, r.checked);
            let primary = item.primary().clone();
            let sub = if item.variants.len() > 1 {
                tr!(
                    "res.path_variants",
                    path = primary.path.clone(),
                    count = item.variants.len() as i64
                )
            } else if item.resource_id.is_some() || item.area != Area::Res {
                primary.path.clone()
            } else {
                String::new()
            };
            // assets / 文件模式的路径就在第二行，主列只放文件名。
            let title = match item.area {
                Area::Assets | Area::Files => item
                    .name
                    .rsplit('/')
                    .next()
                    .unwrap_or(&item.name)
                    .to_string(),
                Area::Res => item.display_name(),
            };
            let mut name_col = Element::col().width_match().spacing(1).child(
                Element::label(title)
                    .font_family(mono_family())
                    .font_size(12.5)
                    .max_lines(1)
                    .truncate(Truncate::End)
                    .width_match(),
            );
            if !sub.is_empty() {
                name_col = name_col.child(
                    Element::label(sub)
                        .font_family(mono_family())
                        .font_size(11.5)
                        .fg_role(Role::TextSubtle)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .width_match(),
                );
            }
            let qualifier = if primary.qualifier.is_empty() {
                String::new()
            } else {
                primary.qualifier.clone()
            };
            let (icon, color) = kind_icon(item.kind);
            let menu = {
                let st = state.clone();
                let d = doc.clone();
                move || item_menu(&st, &d, i)
            };
            let st = state.clone();
            let d = doc.clone();
            base.on_click(move |_| select(&st, &d, i, usize::MAX))
                .on_context_menu(menu)
                .bg_when(move || {
                    if selected.get() == Some(i) {
                        SELECTED_BG
                    } else {
                        Color::rgba(0, 0, 0, 0)
                    }
                })
                .child(lead(check_box(checked, i), icon_tile(icon, color)))
                .child(col_cell(weights, 0, name_col))
                .child(col_cell(
                    weights,
                    1,
                    Element::label(qualifier)
                        .font_size(12.0)
                        .fg_role(Role::TextMuted)
                        .max_lines(1)
                        .truncate(Truncate::End),
                ))
                .child(col_cell(
                    weights,
                    2,
                    Element::label(format_file_size(primary.size))
                        .font_size(12.0)
                        .fg_role(Role::TextMuted)
                        .max_lines(1)
                        .truncate(Truncate::End),
                ))
        }
    }
}

/// 行首固定宽的前导格（勾选框 + 图标）宽度，含与名字列的间距。表头留同样宽的空位。
const LEAD_W: i32 = 18 + 10 + 30 + 10;
/// 列与列之间的间距。
const COL_GAP: i32 = 10;

fn lead(first: Element, icon: Element) -> Element {
    Element::row()
        .width(LEAD_W)
        .cross(Align::Center)
        .spacing(10)
        .child(first)
        .child(icon)
}

/// 第 `col` 列的单元格：按共享权重分宽，列间距 10px 由两侧单元格各出 5px。
/// 内容不贴分界：表头手柄命中区（分界左右各 4px）不能被后一列的标签抢走。
fn col_cell(weights: Signal<Vec<f32>>, col: usize, content: Element) -> Element {
    let left = if col == 0 { 0 } else { COL_GAP / 2 };
    let right = if col + 1 == res_columns::COLS {
        0
    } else {
        COL_GAP / 2
    };
    Element::col()
        .padding_edges(Insets::new(left, 0, right, 0))
        .weight_when(move || res_columns::weight(weights, col))
        .child(content.width_match())
}

/// 表头三态勾选框：管的是**当前列出**的资源（目录下的文件也算）。
fn check_all(doc: &Rc<Doc>) -> Element {
    let rows = doc.res.rows;
    tri_check(doc.res.checked, move || rows.with(|r| row_items(r)).into())
        .tooltip(t!("res.select_all"))
}

/// 三态勾选框：`items()` 全部已勾 → 点击取消这些；否则勾上全部。没有可勾的时禁用。
fn tri_check(
    checked: Signal<BTreeSet<usize>>,
    items: impl Fn() -> Rc<[usize]> + Clone + 'static,
) -> Element {
    // 0 = 一个没勾，1 = 部分，2 = 全部（没有可勾的算 0）。
    let state = {
        let items = items.clone();
        move || {
            let items = items();
            let n = checked.with(|s| items.iter().filter(|i| s.contains(i)).count());
            match n {
                0 => 0,
                n if n == items.len() => 2,
                _ => 1,
            }
        }
    };
    let icon = |name: &str, color: Option<Color>, want: u8| {
        let content = match color {
            Some(c) => icons::content(name, c),
            None => icons::gray(name),
        };
        let state = state.clone();
        Element::image_content(content)
            .size(18, 18)
            .visible_when(move || state() == want)
    };
    let enabled = {
        let items = items.clone();
        move || !items().is_empty()
    };
    let click_state = state.clone();
    Element::stack()
        .size(18, 18)
        .clickable()
        .enabled_when(enabled)
        .on_click(move |_| {
            let items = items();
            let all = click_state() == 2;
            checked.update(|s| {
                if all {
                    for i in items.iter() {
                        s.remove(i);
                    }
                } else {
                    s.extend(items.iter().copied());
                }
            });
        })
        .child(icon("square", None, 0))
        .child(icon("square_minus", Some(CARD_BLUE), 1))
        .child(icon("square_check", Some(CARD_BLUE), 2))
}

fn enter_dir(doc: &Doc, name: &str) {
    doc.res.dir.update(|dir| *dir = format!("{dir}{name}/"));
    doc.res.refresh();
}

/// 目录行的右键菜单：打开、导出其下全部文件、复制路径。
fn dir_menu(state: &AppState, doc: &Rc<Doc>, name: &Rc<str>, items: &Rc<[usize]>) -> Vec<MenuItem> {
    let path = format!("{}{name}/", doc.res.dir.get());
    let open = {
        let (d, name) = (doc.clone(), name.clone());
        MenuItem::run(tr!("action.open"), move |_| enter_dir(&d, &name), false)
    };
    let export = {
        let (st, d, items) = (state.clone(), doc.clone(), items.clone());
        MenuItem::run(
            tr!("res.export_dir", count = items.len() as i64),
            move |_| open_export_dialog(&st, &d, items.to_vec()),
            false,
        )
    };
    let copy = MenuItem::run(
        tr!("res.copy_path"),
        move |ctx| {
            ctx.clipboard_set(&path);
            ctx.toast_ok(tr!("action.copied", content = shorten(&path, 60)));
        },
        false,
    );
    vec![open, export, MenuItem::separator(), copy]
}

/// 行首勾选框（不用 `Element::checkbox`：它要每行一个 `Signal<bool>`，虚拟列表滚动时会反复创建）。
fn check_box(checked: Signal<BTreeSet<usize>>, i: usize) -> Element {
    let is_on = move || checked.with(|s| s.contains(&i));
    Element::stack()
        .size(18, 18)
        .clickable()
        .on_click(move |_| {
            checked.update(|s| {
                if !s.remove(&i) {
                    s.insert(i);
                }
            })
        })
        .child(
            Element::image_content(icons::content("square_check", CARD_BLUE))
                .size(18, 18)
                .visible_when(is_on),
        )
        .child(
            Element::image_content(icons::gray("square"))
                .size(18, 18)
                .visible_when(move || !is_on()),
        )
}

fn bottom_bar(state: &AppState, doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let (checked, rows) = (r.checked, r.rows);
    // 全选 / 取消在表头勾选框上；这里只留「清除」（含列表外的勾选），有勾选时才显示。
    let clear = Element::link(t!("res.clear_selection"))
        .font_size(12.5)
        .visible_when(move || checked.with(|s| !s.is_empty()))
        .on_click(move |_| checked.set(BTreeSet::new()));
    let export_listed = {
        let st = state.clone();
        let d = doc.clone();
        Element::button(t!("res.export_listed"))
            .small()
            .neutral()
            .outline_soft()
            .enabled_when(move || rows.with(|r| !r.is_empty()))
            .on_click(move |_| {
                let items = listed_items(&d);
                open_export_dialog(&st, &d, items);
            })
    };
    let export_checked = {
        let st = state.clone();
        let d = doc.clone();
        Element::button(t!("res.export_checked"))
            .small()
            .enabled_when(move || checked.with(|s| !s.is_empty()))
            .on_click(move |_| {
                let items: Vec<usize> = d.res.checked.get().into_iter().collect();
                open_export_dialog(&st, &d, items);
            })
    };
    // 单行：窄窗口下计数文字截断，按钮不折行（折行会再吃掉一行列表）。
    Element::row()
        .width_match()
        .padding_xy(10, 8)
        .spacing(8)
        .cross(Align::Center)
        .child(
            Element::label(t!(
                "res.selection",
                checked = checked.map(|s| s.len() as i64),
                shown = rows.map(|r| row_items(r).len() as i64)
            ))
            .font_size(12.5)
            .fg_role(Role::TextMuted)
            .max_lines(1)
            .truncate(Truncate::End)
            .weight(1.0),
        )
        .child(clear)
        .child(export_listed)
        .child(export_checked)
}

// ---------------------------------------------------------------------------
// 预览栏

fn preview_panel(state: &AppState, doc: &Rc<Doc>) -> Element {
    let r = &doc.res;
    let (selected, preview) = (r.selected, r.preview);
    let hint = centered(
        Element::label(t!("res.preview_hint"))
            .fg_role(Role::TextMuted)
            .font_size(12.5),
    )
    .visible_when(move || selected.get().is_none());
    let pending = centered(
        Element::label(t!("res.loading_preview"))
            .fg_role(Role::TextMuted)
            .font_size(12.5),
    )
    .visible_when(move || selected.get().is_some() && preview.with(Vec::is_empty));
    let body = {
        let st = state.clone();
        let d = doc.clone();
        Element::host_signal(preview, move |p: Rc<ResPreview>| preview_body(&st, &d, &p))
    };
    Element::col()
        .fill()
        .corner(8.0)
        .border_role(Role::Border, 1)
        .padding(10)
        .child(hint)
        .child(pending)
        .child(body)
}

fn preview_body(state: &AppState, doc: &Rc<Doc>, p: &ResPreview) -> Element {
    let r = &doc.res;
    let Some(item) = r.item(p.item) else {
        return Element::col();
    };
    let variant = &item.variants[p.variant.min(item.variants.len() - 1)];
    let show_source = r.show_source;
    let mut col = Element::col()
        .width_match()
        .spacing(10)
        .padding_edges(Insets::new(0, 0, super::SCROLL_GUTTER, 0));

    // 预览 / 源码切换（矢量与可渲染的 XML 两者都有）。
    let has_image = p.image.is_some();
    let has_text = p.text.is_some();
    if has_image && has_text {
        col = col.child(Element::segmented(
            vec![t!("res.tab_preview"), t!("res.tab_source")],
            show_source,
        ));
    }
    if let Some(img) = &p.image {
        let frame = Element::stack()
            .width_match()
            .height(200)
            .corner(8.0)
            .bg_role(Role::SurfaceAlt)
            .child(
                Element::image_rgba(img.width, img.height, &img.data)
                    .fit(Fit::Contain)
                    .size(184, 184)
                    .align_xy(Align::Center, Align::Center),
            );
        col = col.child(if has_text {
            frame.visible_when(move || show_source.get() == 0)
        } else {
            frame
        });
    }
    if has_text {
        let mut text = Element::col().width_match().spacing(4).child(
            readonly_text_block(r.preview_text, 200)
                .font_family(mono_family())
                .font_size(12.0),
        );
        if let Some(e) = &p.excerpt {
            let note = match (e.truncated, e.folded) {
                (true, _) => Some(t!(
                    "res.text_truncated",
                    size = format_file_size(crate::text_excerpt::MAX_BYTES as u64)
                )),
                (false, true) => Some(t!("res.text_folded")),
                _ => None,
            };
            if let Some(note) = note {
                text = text.child(
                    Element::label(note)
                        .font_size(11.5)
                        .fg_role(Role::TextSubtle),
                );
            }
        }
        col = col.child(if has_image {
            text.visible_when(move || show_source.get() == 1)
        } else {
            text
        });
    }
    if !has_image && !has_text {
        col = col.child(
            Element::stack()
                .width_match()
                .height(80)
                .corner(8.0)
                .bg_role(Role::SurfaceAlt)
                .child(
                    Element::label(t!("res.no_preview"))
                        .font_size(12.5)
                        .fg_role(Role::TextMuted)
                        .align(Align::Center),
                ),
        );
    }

    // 信息
    let mut format = variant.ext.to_uppercase();
    if let Some((w, h)) = p.dims {
        format.push_str(&format!(" · {w}×{h}"));
    }
    format.push_str(&format!(" · {}", format_file_size(variant.size)));
    let mut info = Element::col().width_match().spacing(4);
    // 文件模式的名字就是路径，只列路径。
    if item.area != Area::Files {
        info = info.child(info_row(t!("res.info.name"), item.display_name()));
    }
    if let Some(id) = item.resource_id {
        info = info.child(info_row(t!("res.info.id"), format!("0x{id:08x}")));
    }
    info = info.child(info_row(t!("res.info.path"), variant.path.clone()));
    if !variant.qualifier.is_empty() {
        info = info.child(info_row(t!("res.info.config"), variant.qualifier.clone()));
    }
    info = info.child(info_row(
        t!("res.info.format"),
        format.trim_start_matches(" · ").to_string(),
    ));
    col = col.child(info);

    // 配置变体
    if item.variants.len() > 1 {
        let mut list = Element::col()
            .width_match()
            .corner(6.0)
            .border_role(Role::Border, 1);
        let item_index = p.item;
        for (vi, v) in item.variants.iter().enumerate() {
            let st = state.clone();
            let d = doc.clone();
            let current = vi == p.variant;
            let label = if v.qualifier.is_empty() {
                tr!("res.default_config")
            } else {
                v.qualifier.clone()
            };
            let mut row = Element::row()
                .width_match()
                .height(26)
                .padding_xy(8, 0)
                .cross(Align::Center)
                .spacing(8)
                .clickable()
                .on_click(move |_| select(&st, &d, item_index, vi))
                .child(
                    Element::label(label)
                        .font_size(12.0)
                        .max_lines(1)
                        .truncate(Truncate::End)
                        .weight(1.0),
                )
                .child(
                    Element::label(format_file_size(v.size))
                        .font_size(12.0)
                        .fg_role(Role::TextMuted),
                );
            if current {
                row = row.bg(SELECTED_BG);
            }
            list = list.child(row);
        }
        col = col
            .child(
                Element::label(t!("res.variants", count = item.variants.len() as i64))
                    .font_size(12.0)
                    .font_weight(600)
                    .fg_role(Role::TextMuted),
            )
            .child(list);
    }

    // 导出
    let mut buttons = Element::flow().width_match().spacing(6).run_spacing(6);
    {
        let st = state.clone();
        let d = doc.clone();
        let (item, v) = (item.clone(), variant.clone());
        buttons = buttons.child(
            Element::button(t!("res.export_file"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |ctx| export_single(&st, &d, ctx, &item, &v, Single::File)),
        );
    }
    if has_image {
        let st = state.clone();
        let d = doc.clone();
        let (item, v) = (item.clone(), variant.clone());
        buttons = buttons.child(
            Element::button(t!("action.export_png"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |ctx| export_single(&st, &d, ctx, &item, &v, Single::Png)),
        );
    }
    if variant.kind == ResKind::Vector {
        let st = state.clone();
        let d = doc.clone();
        let (item, v) = (item.clone(), variant.clone());
        buttons = buttons.child(
            Element::button(t!("action.export_svg"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |ctx| export_single(&st, &d, ctx, &item, &v, Single::Svg)),
        );
    }
    if let Some(full) = p.text.clone() {
        buttons = buttons.child(
            Element::button(t!("res.copy_text"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |ctx| {
                    ctx.clipboard_set(&full);
                    ctx.toast_ok(tr!("action.copied", content = tr!("res.text_content")));
                }),
        );
    }
    let (copy_label, name) = match item.area {
        Area::Files => (t!("res.copy_path"), variant.path.clone()),
        _ => (t!("res.copy_name"), item.display_name()),
    };
    buttons = buttons.child(
        Element::button(copy_label)
            .small()
            .neutral()
            .outline_soft()
            .on_click(move |ctx| {
                ctx.clipboard_set(&name);
                ctx.toast_ok(tr!("action.copied", content = shorten(&name, 60)));
            }),
    );
    // 内容（变体多时很长）在滚动区里，导出按钮钉在底部。
    Element::col()
        .fill()
        .spacing(8)
        .child(Element::scroll().width_match().weight(1.0).child(col))
        .child(buttons)
}

fn info_row(label: windui::i18n::Message, value: String) -> Element {
    Element::row()
        .width_match()
        .spacing(8)
        .child(
            Element::label(label)
                .font_size(12.0)
                .fg_role(Role::TextMuted)
                .width(56),
        )
        .child(
            super::selectable(value)
                .font_size(12.0)
                .font_family(mono_family())
                .weight(1.0),
        )
}

// ---------------------------------------------------------------------------
// 导出

#[derive(Clone, Copy, PartialEq, Eq)]
enum Single {
    /// 原始文件（二进制 XML 反编译成文本）。
    File,
    Png,
    Svg,
}

/// 资源行的右键菜单：按类型给出导出项，再加复制资源名 / 路径。
/// 每次右击现建，资源已不在（换了来源）时不弹。
fn item_menu(state: &AppState, doc: &Rc<Doc>, i: usize) -> Vec<MenuItem> {
    let Some(item) = doc.res.item(i) else {
        return Vec::new();
    };
    let v = item.primary().clone();
    let export = |label: String, mode: Single| {
        let (st, d) = (state.clone(), doc.clone());
        let (item, v) = (item.clone(), v.clone());
        MenuItem::run(
            label,
            move |ctx| export_single(&st, &d, ctx, &item, &v, mode),
            false,
        )
    };
    let copy = |label: String, text: String| {
        MenuItem::run(
            label,
            move |ctx| {
                ctx.clipboard_set(&text);
                ctx.toast_ok(tr!("action.copied", content = shorten(&text, 60)));
            },
            false,
        )
    };
    let mut items = vec![export(tr!("res.export_file"), Single::File)];
    if matches!(v.kind, ResKind::Image | ResKind::Vector) {
        items.push(export(tr!("action.export_png"), Single::Png));
    }
    if v.kind == ResKind::Vector {
        items.push(export(tr!("action.export_svg"), Single::Svg));
    }
    items.push(MenuItem::separator());
    // 文件模式的名字就是路径，不重复给。
    if item.area != Area::Files {
        items.push(copy(tr!("res.copy_name"), item.display_name()));
    }
    items.push(copy(tr!("res.copy_path"), v.path.clone()));
    items
}

/// 单项导出的默认文件名：资源名 + 扩展名；资源表外的文件用原文件名。
fn single_file_name(item: &ResItem, v: &Variant, mode: Single) -> String {
    let path = v.path.as_str();
    let stem = match item.resource_id {
        Some(_) => item.readable_name(),
        None => {
            let name = path.rsplit('/').next().unwrap_or(path);
            match name.rsplit_once('.') {
                Some((s, _)) if mode != Single::File => s.to_string(),
                _ => name.to_string(),
            }
        }
    };
    let ext = match mode {
        Single::Png => "png".to_string(),
        Single::Svg => "svg".to_string(),
        Single::File if item.resource_id.is_none() => {
            return crate::actions::sanitize_file_name(&stem)
        }
        Single::File => {
            let name = path.rsplit('/').next().unwrap_or(path);
            if name.to_ascii_lowercase().ends_with(".9.png") {
                "9.png".to_string()
            } else {
                v.ext.clone()
            }
        }
    };
    let name = if ext.is_empty() {
        stem
    } else {
        format!("{stem}.{ext}")
    };
    crate::actions::sanitize_file_name(&name)
}

fn export_single(
    state: &AppState,
    doc: &Doc,
    ctx: &mut EventCtx,
    item: &ResItem,
    v: &Variant,
    mode: Single,
) {
    let Some(browser) = doc.res.browser.get() else {
        return;
    };
    let file_name = single_file_name(item, v, mode);
    let path = v.path.clone();
    let tx = state.tx.clone();
    let dlg = PickDialog::new()
        .title(tr!("res.export_title"))
        .file_name(file_name);
    ctx.request_save_file(dlg, move |dest| {
        let Some(dest) = dest else { return };
        thread::spawn(move || {
            let result = crate::actions::guarded("资源导出", || {
                let bytes = match mode {
                    Single::File => browser.file_bytes(&path, true),
                    Single::Png => browser.export_png(&path, EXPORT_PNG_SIZE),
                    Single::Svg => browser.export_svg(&path).map(String::into_bytes),
                };
                match bytes {
                    Some(b) => std::fs::write(&dest, b)
                        .map(|_| dest)
                        .map_err(|e| e.to_string()),
                    None => Err(tr!("icon.render_failed")),
                }
            });
            let _ = tx.send(Msg::Exported(result));
        });
    });
}

/// 导出目标：来源、资源下标、默认文件名前缀。
type ExportTarget = (Arc<ResBrowser>, Vec<usize>, String);

/// 批量导出对话框的状态（应用级）。
pub struct ExportDialogState {
    pub show: Signal<bool>,
    pub count: Signal<i64>,
    /// 0 = 按资源名还原目录，1 = 保持包内路径。
    pub naming: Signal<usize>,
    pub all_variants: Signal<bool>,
    pub decompile: Signal<bool>,
    pub zip: Signal<bool>,
    pub running: Signal<bool>,
    target: Rc<RefCell<Option<ExportTarget>>>,
}

impl ExportDialogState {
    pub fn new() -> Self {
        Self {
            show: signal(false),
            count: signal(0),
            naming: signal(0),
            all_variants: signal(true),
            decompile: signal(true),
            zip: signal(false),
            running: signal(false),
            target: Rc::new(RefCell::new(None)),
        }
    }
}

impl Default for ExportDialogState {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for ExportDialogState {
    fn clone(&self) -> Self {
        Self {
            show: self.show,
            count: self.count,
            naming: self.naming,
            all_variants: self.all_variants,
            decompile: self.decompile,
            zip: self.zip,
            running: self.running,
            target: self.target.clone(),
        }
    }
}

fn open_export_dialog(state: &AppState, doc: &Doc, items: Vec<usize>) {
    let Some(browser) = doc.res.browser.get() else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let es = &state.res_export;
    let base = crate::actions::sanitize_file_name(
        doc.file_name()
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(&doc.file_name()),
    );
    es.count.set(items.len() as i64);
    *es.target.borrow_mut() = Some((browser, items, base));
    es.show.set(true);
}

pub fn build_export_dialog(state: &AppState) -> Element {
    let es = state.res_export.clone();
    let (show, zip) = (es.show, es.zip);
    let body = Element::col()
        .width_match()
        .spacing(12)
        .child(Element::label(t!("res.export_count", count = es.count)).fg_role(Role::TextMuted))
        .child(
            Element::col()
                .width_match()
                .spacing(6)
                .child(Element::label(t!("res.naming")).font_weight(600))
                .child(Element::radio(t!("res.naming_resource"), es.naming, 0))
                .child(Element::radio(t!("res.naming_original"), es.naming, 1)),
        )
        .child(
            Element::col()
                .width_match()
                .spacing(6)
                .child(Element::label(t!("res.content")).font_weight(600))
                .child(Element::checkbox(t!("res.all_variants"), es.all_variants))
                .child(Element::checkbox(t!("res.decompile_xml"), es.decompile))
                .child(Element::checkbox(t!("res.as_zip"), es.zip)),
        )
        .child(
            Element::label(t!("res.no_overwrite"))
                .font_size(12.0)
                .fg_role(Role::TextSubtle)
                .visible_when(move || !zip.get()),
        );
    let run = {
        let st = state.clone();
        let es = es.clone();
        move |ctx: &mut EventCtx| {
            // 取走而不是克隆：对话框关掉后不该再攥着整个分包（可能上百 MB）。
            let Some((browser, items, base)) = es.target.borrow_mut().take() else {
                return;
            };
            let opts = ExportOptions {
                naming: if es.naming.get() == 0 {
                    Naming::ResourceName
                } else {
                    Naming::OriginalPath
                },
                all_variants: es.all_variants.get(),
            };
            let decompile = es.decompile.get();
            let tx = st.tx.clone();
            let running = es.running;
            let spawn = move |dest: Destination| {
                running.set(true);
                thread::spawn(move || {
                    let picked: Vec<&ResItem> = items
                        .iter()
                        .filter_map(|&i| browser.index.items.get(i))
                        .collect();
                    let plan = resbrowse::plan_export(&picked, opts);
                    let shown = match &dest {
                        Destination::Dir(p) | Destination::Zip(p) => p.clone(),
                    };
                    // panic 也要回一条消息，否则 `running` 永远为真、导出按钮一直灰着。
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        browser.with_file_bytes(decompile, |read| {
                            resbrowse::export_files(&plan, &dest, read, |_, _| {})
                        })
                    }))
                    .unwrap_or_else(|_| Err("export panicked".into()))
                    .map(|r| (shown, r.written, r.failed.len()));
                    let _ = tx.send(Msg::Res(ResMsg::Exported(result)));
                });
            };
            es.show.set(false);
            if es.zip.get() {
                let dlg = PickDialog::new()
                    .title(tr!("res.export_title"))
                    .file_name(format!("{base}_res.zip"))
                    .filter("ZIP", &["zip"]);
                ctx.request_save_file(dlg, move |dest| {
                    if let Some(dest) = dest {
                        spawn(Destination::Zip(dest));
                    }
                });
            } else {
                let dlg = PickDialog::new().title(tr!("res.export_title"));
                ctx.request_pick_folder(dlg, move |dest| {
                    if let Some(dest) = dest {
                        spawn(Destination::Dir(dest.join(format!("{base}_res"))));
                    }
                });
            }
        }
    };
    let running = es.running;
    let close = {
        let target = es.target.clone();
        move || {
            show.set(false);
            target.borrow_mut().take();
        }
    };
    let footer = Element::row()
        .width_match()
        .spacing(8)
        .child(Element::flex_spacer())
        .child(
            Element::button(t!("action.cancel"))
                .small()
                .neutral()
                .outline_soft()
                .on_click({
                    let close = close.clone();
                    move |_| close()
                }),
        )
        .child(
            Element::button(t!("res.export_go"))
                .small()
                .enabled_when(move || !running.get())
                .on_click(run),
        );
    Element::dialog_panel(
        show,
        t!("res.export_title"),
        460,
        move |_| close(),
        body,
        footer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ResKind, id: Option<u32>, name: &str, path: &str, ext: &str) -> ResItem {
        ResItem {
            area: Area::Res,
            kind,
            resource_id: id,
            type_name: "drawable".into(),
            name: name.into(),
            variants: vec![apkinfo_core::resbrowse::Variant {
                qualifier: String::new(),
                density: 0,
                path: path.into(),
                size: 1,
                kind,
                ext: ext.into(),
            }],
            ext: ext.into(),
        }
    }

    fn name(item: &ResItem, mode: Single) -> String {
        single_file_name(item, &item.variants[0], mode)
    }

    #[test]
    fn single_export_names_use_resource_names_and_real_extensions() {
        let png = item(ResKind::Image, Some(1), "logo", "res/gR", "png");
        assert_eq!(name(&png, Single::File), "logo.png");
        assert_eq!(name(&png, Single::Png), "logo.png");
        let nine = item(ResKind::Image, Some(1), "bg", "res/a.9.png", "png");
        assert_eq!(name(&nine, Single::File), "bg.9.png");
        let vec = item(ResKind::Vector, Some(1), "ic", "res/x.xml", "xml");
        assert_eq!(name(&vec, Single::Svg), "ic.svg");
        let stray = item(
            ResKind::Other,
            None,
            "assets/a/b.json",
            "assets/a/b.json",
            "json",
        );
        assert_eq!(name(&stray, Single::File), "b.json");
    }

    #[test]
    fn kind_filter_zero_matches_everything() {
        assert!(kind_matches(0, ResKind::Font));
        assert!(kind_matches(1, ResKind::Image));
        assert!(!kind_matches(1, ResKind::Vector));
    }
}

#[cfg(test)]
mod variant_tests {
    use super::*;

    /// 同一资源的 PNG 变体导出时用 `.png`，不能跟着最优的 anydpi XML 变体叫 `.xml`。
    #[test]
    fn single_export_uses_the_variant_extension() {
        let v = |path: &str, kind, ext: &str| Variant {
            qualifier: String::new(),
            density: 0,
            path: path.into(),
            size: 1,
            kind,
            ext: ext.into(),
        };
        let item = ResItem {
            area: Area::Res,
            kind: ResKind::Xml,
            resource_id: Some(1),
            type_name: "mipmap".into(),
            name: "ic".into(),
            variants: vec![
                v("res/a", ResKind::Image, "png"),
                v("res/b.xml", ResKind::Xml, "xml"),
            ],
            ext: "xml".into(),
        };
        assert_eq!(
            single_file_name(&item, &item.variants[0], Single::File),
            "ic.png"
        );
        assert_eq!(
            single_file_name(&item, &item.variants[1], Single::File),
            "ic.xml"
        );
    }
}
