//! 安装窗口里的「无线调试」对话框：`adb pair`（Android 11+ 配对码）与 `adb connect`。
//!
//! 命令在后台线程跑，结果经 `Msg::Wireless` 回到 UI 线程；连上后刷新设备列表，
//! 新设备直接出现在设备卡片里。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use apkinfo_core::adb;
use windui::core::EventCtx;
use windui::prelude::*;

use crate::state::{AppState, Msg};

/// adb 等不到手机响应时会一直挂着（地址填错、不在同一网络），到点就放弃。
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct WirelessState {
    pub show: Signal<bool>,
    pub pair_addr: Signal<String>,
    pub pair_code: Signal<String>,
    pub connect_addr: Signal<String>,
    pub busy: Signal<bool>,
    /// 当前状态文案的译文 key（空串 = 不显示），见 [`STATUS`]。
    pub status: Signal<&'static str>,
    /// adb 返回的原文，代入状态文案的 `{detail}` / `{error}`。
    pub detail: Signal<String>,
}

impl WirelessState {
    pub fn new() -> Self {
        Self {
            show: signal(false),
            pair_addr: signal(String::new()),
            pair_code: signal(String::new()),
            connect_addr: signal(String::new()),
            busy: signal(false),
            status: signal(""),
            detail: signal(String::new()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Pair,
    Connect,
}

#[derive(Debug)]
pub enum Outcome {
    Ok(String),
    Failed(String),
    TimedOut,
}

pub struct WirelessMsg {
    pub op: Op,
    pub addr: String,
    pub outcome: Outcome,
}

/// 状态文案：key 与显示颜色。
const STATUS: [(&str, Role); 9] = [
    ("install.wireless.pairing", Role::TextMuted),
    ("install.wireless.connecting", Role::TextMuted),
    ("install.wireless.paired", Role::Success),
    ("install.wireless.failed", Role::Danger),
    ("install.wireless.timeout", Role::Danger),
    ("install.wireless.invalid_pair_address", Role::Danger),
    ("install.wireless.invalid_address", Role::Danger),
    ("install.wireless.invalid_code", Role::Danger),
    ("install.no_adb", Role::Danger),
];

/// 地址里的主机部分（去掉端口）：配对成功后给「连接」预填，用户只需补端口。
fn address_host(addr: &str) -> &str {
    if addr.starts_with('[') {
        return addr
            .split_once(']')
            .map_or(addr, |(h, _)| &addr[..h.len() + 1]);
    }
    addr.rsplit_once(':').map_or(addr, |(h, _)| h)
}

pub fn open(state: &AppState) {
    let w = &state.install.wireless;
    if !w.busy.get() {
        w.status.set("");
    }
    w.show.set(true);
}

fn start(state: &AppState, op: Op) {
    let w = &state.install.wireless;
    if w.busy.get() {
        return;
    }
    let (addr, args) = match op {
        Op::Pair => {
            let Some(addr) = adb::normalize_address(&w.pair_addr.get(), true) else {
                w.status.set("install.wireless.invalid_pair_address");
                return;
            };
            let Some(code) = adb::normalize_pair_code(&w.pair_code.get()) else {
                w.status.set("install.wireless.invalid_code");
                return;
            };
            let args = adb::pair_args(&addr, &code);
            (addr, args)
        }
        Op::Connect => {
            let Some(addr) = adb::normalize_address(&w.connect_addr.get(), false) else {
                w.status.set("install.wireless.invalid_address");
                return;
            };
            let args = adb::connect_args(&addr);
            (addr, args)
        }
    };
    let Some(adb_path) = crate::tools::resolve_adb(state) else {
        w.status.set("install.no_adb");
        return;
    };
    w.busy.set(true);
    w.status.set(match op {
        Op::Pair => "install.wireless.pairing",
        Op::Connect => "install.wireless.connecting",
    });
    // 日志里不写配对码。
    let verb = if op == Op::Pair { "pair" } else { "connect" };
    state
        .install
        .log
        .update(|l| l.push_str(&format!("adb {} {}\n", verb, addr)));

    let tx = state.tx.clone();
    thread::spawn(move || {
        let cancel = Arc::new(AtomicBool::new(false));
        let timer = cancel.clone();
        thread::spawn(move || {
            thread::sleep(TIMEOUT);
            timer.store(true, Ordering::SeqCst);
        });
        let outcome = match adb::run(&adb_path, &args, &cancel) {
            Err(e) => Outcome::Failed(e),
            Ok(out) if out.cancelled => Outcome::TimedOut,
            Ok(out) => {
                let result = match op {
                    Op::Pair => adb::pair_result(&out),
                    Op::Connect => adb::connect_result(&out),
                };
                match result {
                    Ok(line) => Outcome::Ok(line),
                    Err(line) => Outcome::Failed(line),
                }
            }
        };
        let _ = tx.send(Msg::Wireless(WirelessMsg { op, addr, outcome }));
    });
}

pub fn on_msg(state: &AppState, ctx: &mut EventCtx, msg: WirelessMsg) {
    let w = &state.install.wireless;
    w.busy.set(false);
    let line = match &msg.outcome {
        Outcome::Ok(l) | Outcome::Failed(l) => l.clone(),
        Outcome::TimedOut => "timeout".to_string(),
    };
    state.install.log.update(|l| {
        l.push_str(&line);
        l.push('\n');
    });
    match msg.outcome {
        Outcome::Ok(line) => match msg.op {
            Op::Pair => {
                w.detail.set(line);
                w.status.set("install.wireless.paired");
                w.pair_code.set(String::new());
                // 连接端口与配对端口不同，只预填主机，端口由用户照手机上的「IP 地址和端口」补上。
                if w.connect_addr.with(|a| a.trim().is_empty()) {
                    w.connect_addr.set(format!("{}:", address_host(&msg.addr)));
                }
                // 配对后 adb 可能经 mDNS 自动连上，刷新一次看看。
                crate::ui::install::refresh_devices(state, ctx);
            }
            Op::Connect => {
                w.status.set("");
                w.show.set(false);
                crate::ui::install::refresh_devices(state, ctx);
            }
        },
        Outcome::Failed(e) => {
            w.detail.set(e);
            w.status.set("install.wireless.failed");
        }
        Outcome::TimedOut => w.status.set("install.wireless.timeout"),
    }
}

fn section_title(key: &'static str) -> Element {
    Element::label(t!(key))
        .font_size(13.5)
        .font_weight(600)
        .fg_role(Role::Text)
}

fn hint(key: &'static str) -> Element {
    Element::label(t!(key))
        .font_size(12.0)
        .fg_role(Role::TextMuted)
        .width_match()
}

pub fn build_dialog(state: &AppState) -> Element {
    let w = state.install.wireless.clone();
    let show = w.show;
    let busy = w.busy;

    let pair_row = Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(8)
        .child(
            Element::text_input(w.pair_addr, t!("install.wireless.address_placeholder"))
                .weight(1.0),
        )
        .child(
            Element::text_input(w.pair_code, t!("install.wireless.pair_code"))
                .width(120)
                .on_submit({
                    let st = state.clone();
                    move |_| start(&st, Op::Pair)
                }),
        )
        .child(
            Element::button(t!("install.wireless.pair"))
                .small()
                .min_width(72)
                .enabled_when(move || !busy.get())
                .on_click({
                    let st = state.clone();
                    move |_| start(&st, Op::Pair)
                }),
        );

    let connect_row = Element::row()
        .width_match()
        .cross(Align::Center)
        .spacing(8)
        .child(
            Element::text_input(w.connect_addr, t!("install.wireless.address_placeholder"))
                .weight(1.0)
                .on_submit({
                    let st = state.clone();
                    move |_| start(&st, Op::Connect)
                }),
        )
        .child(
            Element::button(t!("install.wireless.connect"))
                .small()
                .min_width(72)
                .enabled_when(move || !busy.get())
                .on_click({
                    let st = state.clone();
                    move |_| start(&st, Op::Connect)
                }),
        );

    let status = w.status;
    let body = Element::col()
        .width_match()
        .spacing(10)
        .child(section_title("install.wireless.connect_section"))
        .child(hint("install.wireless.connect_hint"))
        .child(connect_row)
        .child(Element::divider())
        .child(section_title("install.wireless.pair_section"))
        .child(hint("install.wireless.pair_hint"))
        .child(pair_row)
        .children(STATUS.into_iter().map(move |(key, role)| {
            Element::label(t!(key, detail = w.detail, error = w.detail))
                .font_size(12.5)
                .fg_role(role)
                .width_match()
                .visible_when(move || status.get() == key)
        }));

    let footer = Element::row()
        .width_match()
        .child(Element::flex_spacer())
        .child(
            Element::button(t!("action.close"))
                .small()
                .neutral()
                .outline_soft()
                .on_click(move |_| show.set(false)),
        );

    Element::dialog_panel(
        show,
        t!("install.wireless.title"),
        520,
        move |_| show.set(false),
        body,
        footer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_strips_port() {
        assert_eq!(address_host("192.168.1.5:37123"), "192.168.1.5");
        assert_eq!(address_host("[fe80::1]:37123"), "[fe80::1]");
        assert_eq!(address_host("192.168.1.5"), "192.168.1.5");
    }
}
