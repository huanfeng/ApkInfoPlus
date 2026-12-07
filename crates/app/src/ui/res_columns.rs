//! 资源列表的列宽：名字 / 配置 / 大小三列按权重分宽，表头分界可拖。
//!
//! 列表本身是 `virtual_list`（选中、勾选、目录行都要自定义，windui 的表格给不了），
//! 所以列宽拖动在这里自己做：表头与每一行都按同一组权重（`weight_when`）摆三列，列与列
//! 之间不留 spacing（间距靠单元格右内边距），表头分界处插零宽手柄，拖动时在相邻两列间
//! 转移权重。做法与 windui 表格的列宽拖动一致。

use std::rc::Rc;

use windui::core::{EventCtx, Widget};
use windui::event::{CursorShape, Event, MouseButton, PointerKind};
use windui::geometry::{Insets, Rect, Size};
use windui::render::{Canvas, Paint};
use windui::signal::Signal;
use windui::style::Style;
use windui::text::TextEngine;

/// 列数：名字、配置、大小。
pub const COLS: usize = 3;
/// 默认权重：名字占大头。
pub const DEFAULT_WEIGHTS: [f32; COLS] = [5.5, 1.8, 1.0];
/// 每列至少这么宽（像素）。
pub const MIN_COL_W: i32 = 48;
/// 手柄向两侧扩出的命中宽度。
const HIT: i32 = 4;

/// 配置里读回的权重：长度不对或有非正数时用默认值。
pub fn normalize(saved: &[f32]) -> Vec<f32> {
    if saved.len() == COLS && saved.iter().all(|w| w.is_finite() && *w > 0.0) {
        saved.to_vec()
    } else {
        DEFAULT_WEIGHTS.to_vec()
    }
}

/// 第 `i` 列的权重（信号长度不对时回退默认）。
pub fn weight(weights: Signal<Vec<f32>>, i: usize) -> f32 {
    weights
        .with(|w| w.get(i).copied())
        .unwrap_or(DEFAULT_WEIGHTS[i])
}

/// 相邻两列按下时各 `l_px` / `r_px` 像素宽、权重 `wl` / `wr`，分界移动 `dx` 后的新权重：
/// 权重和不变，每列不窄于 `min`。两列合计不足 `2 * min` 时返回 `None`（不动）。
pub fn split_pair(l_px: i32, r_px: i32, wl: f32, wr: f32, dx: i32, min: i32) -> Option<(f32, f32)> {
    let total = l_px + r_px;
    if total < 2 * min || total <= 0 {
        return None;
    }
    let new_l = (l_px + dx).clamp(min, total - min);
    let pair = wl + wr;
    let nl = pair * new_l as f32 / total as f32;
    Some((nl, pair - nl))
}

/// 拖动起点快照：之后每次移动都相对它算，不累加增量（累加会攒下取整误差）。
#[derive(Clone, Copy)]
struct DragStart {
    x: i32,
    l_px: i32,
    r_px: i32,
    wl: f32,
    wr: f32,
    changed: bool,
}

/// 松手后收到最新列宽权重（存配置用）。
pub type OnResized = Rc<dyn Fn(&[f32])>;

/// 表头里第 `boundary` 与 `boundary + 1` 列之间的零宽拖动手柄。
/// 必须是表头行的直接子节点，且前后兄弟正好是这两列的表头单元格。
pub struct ColHandle {
    weights: Signal<Vec<f32>>,
    boundary: usize,
    /// 松手且列宽确实变了时调用（存配置）。
    on_resized: OnResized,
    hover: bool,
    drag: Option<DragStart>,
}

impl ColHandle {
    pub fn new(weights: Signal<Vec<f32>>, boundary: usize, on_resized: OnResized) -> Self {
        Self {
            weights,
            boundary,
            on_resized,
            hover: false,
            drag: None,
        }
    }

    /// 前后两个兄弟（两列表头单元格）的绝对矩形。
    fn pair_bounds(ctx: &mut EventCtx) -> Option<(Rect, Rect)> {
        let me = ctx.id();
        let tree = ctx.tree_mut();
        let row = tree.get(me)?.parent?;
        let siblings = &tree.get(row)?.children;
        let i = siblings.iter().position(|&c| c == me)?;
        let l = *siblings.get(i.checked_sub(1)?)?;
        let r = *siblings.get(i + 1)?;
        Some((tree.abs_bounds(l), tree.abs_bounds(r)))
    }

    fn damage(ctx: &mut EventCtx) {
        let b = ctx.bounds();
        ctx.mark_dirty_rect(b.inflate(HIT + 2));
    }
}

impl Widget for ColHandle {
    fn measure(&self, _avail: Size, _style: &Style, _text: &mut dyn TextEngine) -> Size {
        // 零宽；高度由表头行 cross(Stretch) 拉伸。
        Size::ZERO
    }

    fn hit_slop(&self) -> Insets {
        Insets {
            left: HIT,
            right: HIT,
            top: 0,
            bottom: 0,
        }
    }

    fn paint(
        &self,
        bounds: Rect,
        _content: Rect,
        _focused: bool,
        enabled: bool,
        canvas: &mut dyn Canvas,
        _style: &Style,
    ) {
        if !enabled || !(self.hover || self.drag.is_some()) {
            return;
        }
        let th = windui::theme::current();
        let color = th.table.resize_line(&th.palette);
        canvas.fill_rect(
            bounds.x as f32 - 1.0,
            bounds.y as f32,
            2.0,
            bounds.h as f32,
            &Paint::fill(color),
        );
    }

    fn on_event(&mut self, ctx: &mut EventCtx, ev: &Event) -> bool {
        let Event::Pointer(p) = ev else {
            return false;
        };
        match p.kind {
            PointerKind::Enter => {
                self.hover = true;
                Self::damage(ctx);
                true
            }
            PointerKind::Leave => {
                self.hover = false;
                Self::damage(ctx);
                true
            }
            PointerKind::Down if p.button == MouseButton::Left => {
                let Some((l, r)) = Self::pair_bounds(ctx) else {
                    return true;
                };
                let b = self.boundary;
                self.drag = Some(DragStart {
                    x: p.pos.x,
                    l_px: l.w,
                    r_px: r.w,
                    wl: weight(self.weights, b),
                    wr: weight(self.weights, b + 1),
                    changed: false,
                });
                ctx.capture();
                Self::damage(ctx);
                true
            }
            PointerKind::Move if self.drag.is_some() => {
                let d = self.drag.as_mut().expect("上面已判过");
                let Some((nl, nr)) =
                    split_pair(d.l_px, d.r_px, d.wl, d.wr, p.pos.x - d.x, MIN_COL_W)
                else {
                    return true;
                };
                let b = self.boundary;
                self.weights.update(|v| {
                    if v.len() != COLS {
                        *v = DEFAULT_WEIGHTS.to_vec();
                    }
                    v[b] = nl;
                    v[b + 1] = nr;
                });
                d.changed = true;
                // 权重变了要重排；写信号只保证重绘。
                ctx.mark_layout_dirty();
                true
            }
            PointerKind::Up if self.drag.is_some() => {
                let d = self.drag.take().expect("上面已判过");
                ctx.release_capture();
                Self::damage(ctx);
                // 单击一下手柄不该触发存盘。
                if d.changed {
                    let w = self.weights.get();
                    let cb = self.on_resized.clone();
                    ctx.app_callback(move |_| cb(&w));
                }
                true
            }
            _ => false,
        }
    }

    fn cursor(&self) -> CursorShape {
        CursorShape::SizeWE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_sum_and_follows_pixels() {
        let (l, r) = split_pair(100, 100, 1.0, 1.0, 20, 36).unwrap();
        assert!((l + r - 2.0).abs() < 1e-6);
        assert!((l - 1.2).abs() < 1e-6 && (r - 0.8).abs() < 1e-6);
    }

    #[test]
    fn split_clamps_to_min_width() {
        let (l, r) = split_pair(100, 100, 1.0, 1.0, -500, 36).unwrap();
        assert!((l - 2.0 * 36.0 / 200.0).abs() < 1e-6);
        assert!((l + r - 2.0).abs() < 1e-6);
        assert!(split_pair(30, 30, 1.0, 1.0, 5, 36).is_none());
    }

    #[test]
    fn normalize_falls_back_to_defaults() {
        assert_eq!(normalize(&[3.0, 1.0, 1.0]), vec![3.0, 1.0, 1.0]);
        assert_eq!(normalize(&[]), DEFAULT_WEIGHTS.to_vec());
        assert_eq!(normalize(&[1.0, 1.0]), DEFAULT_WEIGHTS.to_vec());
        assert_eq!(normalize(&[1.0, 0.0, 1.0]), DEFAULT_WEIGHTS.to_vec());
        assert_eq!(normalize(&[1.0, f32::NAN, 1.0]), DEFAULT_WEIGHTS.to_vec());
    }
}
