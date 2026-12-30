//! One pure layout for Grid painting, pointer hits, keyboard navigation, drag/drop and UIA.
use smooth_core::Rect;

pub const GRID_PAD: f32 = 16.0;
pub const GRID_GAP: f32 = 12.0;
pub const TILE_MIN_W: f32 = 136.0;
pub const TILE_MAX_W: f32 = 156.0;
pub const TILE_H: f32 = 164.0;
pub const THUMB_H: f32 = 104.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridLayout {
    pub area: Rect,
    pub cols: usize,
    pub tile_w: f32,
    pub tile_h: f32,
    pub visible_rows: usize,
    pub top_row: usize,
    pub count: usize,
}

impl GridLayout {
    pub fn new(area: Rect, count: usize, top_row: usize) -> Self {
        let inner_w = (area.w - 2.0 * GRID_PAD).max(0.0);
        let cols = if inner_w <= 0.0 { 1 } else { (((inner_w + GRID_GAP) / (TILE_MIN_W + GRID_GAP)).floor() as usize).max(1) };
        let available = (inner_w - GRID_GAP * (cols.saturating_sub(1) as f32)) / cols as f32;
        let tile_w = if available < TILE_MIN_W { available.max(1.0) } else { available.min(TILE_MAX_W) };
        let inner_h = (area.h - 2.0 * GRID_PAD).max(0.0);
        let visible_rows = (((inner_h + GRID_GAP) / (TILE_H + GRID_GAP)).floor() as usize).max(1);
        let row_count = count.div_ceil(cols);
        let max_top = row_count.saturating_sub(visible_rows);
        Self { area, cols, tile_w, tile_h: TILE_H, visible_rows, top_row: top_row.min(max_top), count }
    }

    pub fn row_count(&self) -> usize {
        self.count.div_ceil(self.cols.max(1))
    }
    pub fn max_top(&self) -> usize {
        self.row_count().saturating_sub(self.visible_rows)
    }
    pub fn clamp_top(&self, top: usize) -> usize {
        top.min(self.max_top())
    }
    /// Half-open range of visible entry positions.
    pub fn visible_range(&self) -> std::ops::Range<usize> {
        let start = (self.top_row * self.cols).min(self.count);
        let end = ((self.top_row + self.visible_rows) * self.cols).min(self.count);
        start..end
    }
    pub fn tile(&self, pos: usize) -> Rect {
        let row = pos / self.cols.max(1);
        let col = pos % self.cols.max(1);
        Rect {
            x: self.area.x + GRID_PAD + col as f32 * (self.tile_w + GRID_GAP),
            y: self.area.y + GRID_PAD + row.saturating_sub(self.top_row) as f32 * (self.tile_h + GRID_GAP),
            w: self.tile_w,
            h: self.tile_h,
        }
    }
    pub fn thumb_frame(&self, tile: Rect) -> Rect {
        Rect { x: tile.x + 8.0, y: tile.y + 8.0, w: (tile.w - 16.0).max(0.0), h: THUMB_H.min(tile.h - 56.0) }
    }
    /// Pointer to position, rejecting gutters, padding and empty cells in a partial last row.
    pub fn position_at(&self, x: f32, y: f32) -> Option<usize> {
        let (x0, y0) = (self.area.x + GRID_PAD, self.area.y + GRID_PAD);
        if x < self.area.x || y < self.area.y || x >= self.area.x + self.area.w || y >= self.area.y + self.area.h {
            return None;
        }
        if x < x0 || y < y0 {
            return None;
        }
        let col = ((x - x0) / (self.tile_w + GRID_GAP)).floor() as usize;
        let row_in_view = ((y - y0) / (self.tile_h + GRID_GAP)).floor() as usize;
        if col >= self.cols || row_in_view >= self.visible_rows {
            return None;
        }
        let tx = x0 + col as f32 * (self.tile_w + GRID_GAP);
        let ty = y0 + row_in_view as f32 * (self.tile_h + GRID_GAP);
        if x >= tx + self.tile_w || y >= ty + self.tile_h {
            return None;
        }
        let pos = (self.top_row + row_in_view) * self.cols + col;
        (pos < self.count).then_some(pos)
    }
    pub fn step(&self, current: Option<usize>, dx: i32, dy: i32) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let cur = current.unwrap_or(0).min(self.count - 1);
        if dy != 0 {
            let row_count = self.row_count();
            let row = (cur / self.cols) as i32 + dy;
            let row = row.clamp(0, row_count as i32 - 1) as usize;
            let len = (self.count - row * self.cols).min(self.cols);
            let col = (cur % self.cols).min(len - 1);
            return Some(row * self.cols + col);
        }
        if dx != 0 {
            let next = cur as i32 + dx;
            return (next >= 0 && (next as usize) < self.count).then_some(next as usize);
        }
        None
    }
    /// Top row needed to make the cursor's row visible.
    pub fn reveal_top(&self, current: usize) -> usize {
        if current >= self.count {
            return self.top_row;
        }
        let row = current / self.cols;
        if row < self.top_row {
            row
        } else if row >= self.top_row + self.visible_rows {
            row + 1 - self.visible_rows
        } else {
            self.top_row
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect { x: 10.0, y: 20.0, w: 1000.0, h: 600.0 }
    }

    #[test]
    fn layout_is_responsive_bounded_and_pointers_reject_gutters() {
        let l = GridLayout::new(area(), 23, 0);
        assert!(l.cols >= 5);
        assert!((TILE_MIN_W..=TILE_MAX_W).contains(&l.tile_w));
        let t0 = l.tile(0);
        assert_eq!(l.position_at(t0.x + t0.w / 2.0, t0.y + t0.h / 2.0), Some(0));
        let t1 = l.tile(1);
        let gutter_x = (t0.x + t0.w + t1.x) / 2.0;
        assert_eq!(l.position_at(gutter_x, t0.y + 10.0), None);
        assert_eq!(l.position_at(t0.x + 4.0, t0.y + 4.0), Some(0));
        assert_eq!(l.position_at(area().x + 4.0, area().y + 4.0), None, "outer padding is dead space");
        assert_eq!(l.position_at(area().x + area().w + 1.0, t0.y + 10.0), None);
        // Partial last row: with the layout at max_top, index 22 is real and column 5 is empty.
        let l = GridLayout::new(area(), 23, l.max_top());
        let last = l.tile(22);
        assert_eq!(l.position_at(last.x + 1.0, last.y + 1.0), Some(22));
        let empty = l.tile(23);
        assert_eq!(l.position_at(empty.x + 4.0, empty.y + 4.0), None);
        assert_eq!(GridLayout::new(area(), 0, 0).position_at(t0.x + 5.0, t0.y + 5.0), None);
    }

    #[test]
    fn navigation_wraps_rows_clamps_incomplete_last_row_and_never_leaves_count() {
        let l = GridLayout::new(area(), 11, 0);
        let cols = l.cols;
        assert_eq!(l.step(Some(0), 1, 0), Some(1));
        assert_eq!(l.step(Some(0), -1, 0), None);
        assert_eq!(l.step(Some(cols - 1), 0, 1), Some((2 * cols - 1).min(10)));
        // Moving down in the short last row clamps to its last real item.
        assert_eq!(l.step(Some(10), 0, 1), Some(10));
        assert_eq!(l.step(None, 0, 1), Some(cols));
        assert_eq!(l.step(Some(100), 0, 0), None);
        assert_eq!(GridLayout::new(area(), 0, 0).step(None, 1, 0), None);
    }

    #[test]
    fn scrolling_reveal_and_hit_testing_stay_in_sync() {
        let base = GridLayout::new(area(), 80, 0);
        let cols = base.cols;
        assert_eq!(base.reveal_top(0), 0);
        let bottom = (base.top_row + base.visible_rows) * cols;
        let revealed = base.reveal_top(bottom.min(79));
        assert!(revealed > 0);
        let scrolled = GridLayout::new(area(), 80, revealed);
        assert_eq!(scrolled.top_row, revealed);
        let range = scrolled.visible_range();
        assert_eq!(range.start, revealed * cols);
        for pos in range.clone() {
            let t = scrolled.tile(pos);
            assert_eq!(scrolled.position_at(t.x + t.w / 2.0, t.y + t.h / 2.0), Some(pos));
            assert!(t.y + t.h <= area().y + area().h);
        }
        assert_eq!(scrolled.clamp_top(usize::MAX), scrolled.max_top());
    }

    #[test]
    fn narrow_and_short_viewports_do_not_panic_or_produce_zero_width() {
        let tiny = Rect { x: 0.0, y: 0.0, w: 70.0, h: 40.0 };
        let l = GridLayout::new(tiny, 4, 0);
        assert_eq!(l.cols, 1);
        assert!(l.tile_w >= 1.0);
        assert_eq!(l.position_at(l.tile(0).x + 1.0, l.tile(0).y + 1.0), Some(0));
        assert_eq!(l.position_at(l.tile(0).x + 1.0, 40.0), None);
        let resized = GridLayout::new(Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 }, 40, 10);
        assert!(!resized.visible_range().is_empty());
    }
}
