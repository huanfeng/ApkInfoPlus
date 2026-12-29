//! 文档的独立窗口（「在新窗口中打开」）：把一个已打开的文件单独放进一个窗口，方便并排对比。
//!
//! 文件仍留在主窗口侧栏里，两边看的是同一个 [`Doc`]：在哪边改名、重新解析，另一边都跟着变。
//! 关窗口不关文件；关文件则连同它的窗口一起关。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windui::core::EventCtx;
use windui::event::{Key, KeyEvent, ShortcutCtx};
use windui::prelude::*;

use crate::state::{AppState, Doc, Msg, APP_TITLE};
use crate::Shortcut;

/// 一个文档的窗口槽位。信号不归文档的作用域：文档关闭时要靠它们通知窗口清空内容。
/// 每个开过独立窗口的文档留一份，重开时复用。
#[derive(Clone)]
pub struct DocWindow {
    /// 窗口里显示的文档：0 或 1 个（空 = 文档已关闭）。
    pub doc: Signal<Vec<Rc<Doc>>>,
    pub title: Signal<String>,
    /// 窗口是否还开着。自己记而不用 `windui::event::window_open`：后者在 macOS 上恒为 `false`。
    open: Rc<Cell<bool>>,
    /// 要求窗口自行关闭，由窗口的 `on_interval` 执行。不用 `windui::event::close_window`：
    /// macOS 不支持；Windows 上主窗口关闭时来不及处理排队的请求，独立窗口会留下。
    closing: Rc<Cell<bool>>,
}

impl DocWindow {
    fn new() -> Self {
        Self {
            doc: signal(Vec::new()),
            title: signal(String::new()),
            open: Default::default(),
            closing: Default::default(),
        }
    }

    /// 请求关闭窗口；没开着时无操作。
    pub fn close(&self) {
        self.closing.set(self.open.get());
    }

    /// 窗口是否可能还在。`open` 可能漏记（有的关闭路径不经 `on_close_request`），
    /// 能问平台的地方再问一次。
    pub fn is_open(&self, doc_id: u64) -> bool {
        self.open.get() && (cfg!(target_os = "macos") || windui::event::window_open(&key(doc_id)))
    }
}

fn key(doc_id: u64) -> String {
    format!("doc-{doc_id}")
}

pub fn title_of(doc: &Doc) -> String {
    format!("{} - {}", doc.file_name(), APP_TITLE)
}

/// 打开文档的独立窗口；已经开着就提到前台。
pub fn open(state: &AppState, ctx: &mut EventCtx, doc: &Rc<Doc>) {
    let slot = state
        .doc_windows
        .borrow_mut()
        .entry(doc.id)
        .or_insert_with(DocWindow::new)
        .clone();
    slot.closing.set(false);
    if !slot.open.get() {
        slot.title.set(title_of(doc));
        slot.doc.set(vec![doc.clone()]);
        slot.open.set(true);
    }

    let id = doc.id;
    // 本窗口的状态在 `content` 里建：那时创建的信号归窗口所有，关窗即回收。
    let window_state: Rc<RefCell<Option<AppState>>> = Default::default();
    let (width, height) = state.cfg(|c| (c.window_width.min(960), c.window_height));
    ctx.open_window(
        Window::new(title_of(doc), width, height)
            .single(key(id))
            .centered(false)
            .min_size(680, 480)
            .frameless(!cfg!(target_os = "macos"))
            .icon(crate::app_icon())
            .title(slot.title)
            .on_close_request({
                let open = slot.open.clone();
                move |_| {
                    open.set(false);
                    true
                }
            })
            .on_interval(std::time::Duration::from_millis(100), {
                let slot = slot.clone();
                move |ctx| {
                    if slot.closing.replace(false) {
                        slot.open.set(false);
                        // 不走 `request_close`：有对话框开着时它只关对话框
                        ctx.force_close();
                    }
                }
            })
            .on_shortcut({
                let window_state = window_state.clone();
                let slot = slot.clone();
                move |sctx, ev| {
                    let st = window_state.borrow().clone();
                    st.is_some_and(|st| on_shortcut(&st, id, &slot, sctx, &ev))
                }
            })
            .content({
                let st = state.clone();
                move || {
                    let st = st.for_doc_window();
                    *window_state.borrow_mut() = Some(st.clone());
                    build(&st, &slot)
                }
            }),
    );
}

fn on_shortcut(
    st: &AppState,
    id: u64,
    slot: &DocWindow,
    _ctx: &mut ShortcutCtx,
    ev: &KeyEvent,
) -> bool {
    if !ev.pressed {
        return false;
    }
    if ev.key == Key::Escape {
        // 有对话框时先关对话框；否则交给默认行为（关窗）。
        if st.show_rename.get() {
            st.show_rename.set(false);
            return true;
        }
        return false;
    }
    let Some(shortcut) = Shortcut::from_key(ev) else {
        return false;
    };
    match shortcut {
        // 这里的「关闭」只关窗口，文件留在主窗口
        Shortcut::CloseFile => slot.close(),
        Shortcut::Rename => {
            // 对话框属于本窗口，不能经通道交给主窗口的状态去开
            if let Some(doc) = st.doc_by_id(id) {
                if crate::actions::can_rename(st, &doc) {
                    super::rename::open(st, &doc);
                }
            }
        }
        Shortcut::Install | Shortcut::Reparse => {
            let _ = st.tx.send(Msg::DocShortcut(id, shortcut));
        }
        Shortcut::Open | Shortcut::Settings => {
            let _ = st.tx.send(Msg::Shortcut(shortcut));
        }
        Shortcut::NextDoc | Shortcut::PrevDoc => return false,
    }
    true
}

fn build(st: &AppState, slot: &DocWindow) -> Element {
    let content = super::main_window::doc_content(st, slot.doc).padding_edges(Insets::new(
        super::PAGE_PAD,
        0,
        0,
        0,
    ));
    let body = Element::col()
        .fill()
        .bg_role(Role::Bg)
        .child(super::window_chrome_resizable(slot.title, content));
    Element::stack()
        .fill()
        .child(body)
        .child(super::rename::build_dialog(st))
        .child(super::libs::build_dialog(st))
        .child(super::locales::build_dialog(st))
        .child(super::resources::build_export_dialog(st))
}
