use std::{collections::VecDeque, vec};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum SemanticType {
    #[default]
    None,
    Prompt,
    Input,
    Output,
}

pub const ITALIC: u8 = 1;
pub const STRIKE: u8 = 2;
/// `ul` holds an explicit underline color (SGR 58); otherwise underlines use fg.
pub const UL_COLOR: u8 = 4;
/// Underline style lives in the high nibble of `attrs`: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
pub const UL_SHIFT: u8 = 4;

#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub c: char,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub ul: [u8; 3],
    pub bold: bool,
    pub attrs: u8,
    /// OSC 8 hyperlink: index + 1 into `Terminal::links`, 0 = none.
    pub link: u32,
}

impl Cell {
    pub const fn blank(fg: [u8; 3], bg: [u8; 3]) -> Self {
        Self { c: ' ', fg, bg, ul: [0; 3], bold: false, attrs: 0, link: 0 }
    }

    pub fn underline(&self) -> u8 {
        self.attrs >> UL_SHIFT
    }
}

/// One cell-row strip of an image placement, anchored at column `col` of the row holding it.
#[derive(Clone, Copy)]
pub struct ImgFrag {
    /// Key into `Graphics::placements`.
    pub slot: u32,
    pub col: u16,
    /// Which cell-row of the image this strip shows.
    pub row: u16,
}

#[derive(Clone)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub is_wrapped: bool,
    pub semantic_type: SemanticType,
    /// Id of the shell command (OSC 133 prompt cycle) this row belongs to; 0 = none.
    pub cmd: u32,
    pub imgs: Vec<ImgFrag>,
    /// Cells from `occ` on are known blank in `blank` (fg, bg), so `clear` can skip them: a
    /// linefeed then touches only the used part of a cold recycled row, not every column.
    occ: usize,
    blank: ([u8; 3], [u8; 3]),
}

impl Row {
    pub fn new(cols: usize, def_fg: [u8; 3], def_bg: [u8; 3]) -> Self {
        Self {
            cells: vec![Cell::blank(def_fg, def_bg); cols],
            is_wrapped: false,
            semantic_type: SemanticType::None,
            cmd: 0,
            imgs: Vec::new(),
            occ: 0,
            blank: (def_fg, def_bg),
        }
    }

    /// Call after writing `cells` directly (not through `Grid::get_cell_mut`).
    pub fn touch(&mut self) {
        self.occ = self.cells.len();
    }

    pub fn clear(&mut self, def_fg: [u8; 3], def_bg: [u8; 3]) {
        let n = if self.blank == (def_fg, def_bg) { self.occ.min(self.cells.len()) } else { self.cells.len() };
        self.occ = 0;
        self.blank = (def_fg, def_bg);
        self.cells[..n].fill(Cell::blank(def_fg, def_bg));
        self.is_wrapped = false;
        self.semantic_type = SemanticType::None;
        self.cmd = 0;
        self.imgs.clear();
    }
}

pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    pub visible: VecDeque<Row>,
    pub scrollback: VecDeque<Row>,
    pub max_scrollback: usize,
    pub scroll_offset: usize,
    /// Rows ever evicted from scrollback; makes `dropped + index` a stable row id for search.
    pub dropped: usize,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub scroll_top: usize,
    pub scroll_bot: usize,
}

impl Grid {
    pub fn new(cols: usize, rows: usize, def_fg: [u8; 3], def_bg: [u8; 3]) -> Self {
        let mut visible = VecDeque::with_capacity(rows);
        for _ in 0..rows {
            visible.push_back(Row::new(cols, def_fg, def_bg));
        }

        Self {
            cols,
            rows,
            visible,
            scrollback: VecDeque::with_capacity(10_000),
            max_scrollback: 10_000,
            scroll_offset: 0,
            dropped: 0,
            cursor_x: 0,
            cursor_y: 0,
            scroll_top: 0,
            scroll_bot: rows.saturating_sub(1),
        }
    }

    /// Row `y` as currently displayed, i.e. with the scrollback offset applied.
    pub fn row(&self, y: usize) -> &Row {
        if y < self.scroll_offset {
            if let Some(r) = self.scrollback.get(self.scrollback.len().saturating_sub(self.scroll_offset) + y) {
                return r;
            }
        }
        &self.visible[y.saturating_sub(self.scroll_offset).min(self.rows.saturating_sub(1))]
    }

    pub fn get_cell(&self, x: usize, y: usize) -> &Cell {
        let row = self.row(y);
        &row.cells[x.min(row.cells.len().saturating_sub(1))]
    }

    pub fn get_cell_mut(&mut self, x: usize, y: usize) -> &mut Cell {
        let y = y.min(self.rows.saturating_sub(1));
        let x = x.min(self.cols.saturating_sub(1));
        let row = &mut self.visible[y];
        row.occ = row.occ.max(x + 1);
        &mut row.cells[x]
    }

    pub fn scroll_up(&mut self, def_fg: [u8; 3], fill_bg: [u8; 3]) {
        let top = self.scroll_top;
        let bot = self.scroll_bot.min(self.rows.saturating_sub(1));

        if top == 0 && bot == self.rows.saturating_sub(1) {
            let top_row = self.visible.pop_front().unwrap();
            // Once scrollback is full, recycle the evicted row's allocation: no clone or malloc per line.
            let mut fresh = if self.scrollback.len() >= self.max_scrollback {
                self.dropped += 1;
                self.scrollback.pop_front().unwrap()
            } else {
                Row::new(self.cols, def_fg, fill_bg)
            };
            self.scrollback.push_back(top_row);
            // Keep the user's view pinned while new output arrives during scrollback.
            if self.scroll_offset > 0 {
                self.scroll_offset = (self.scroll_offset + 1).min(self.scrollback.len());
            }

            // Evicted rows may predate a resize.
            fresh.cells.resize(self.cols, Cell::blank(def_fg, fill_bg));
            fresh.clear(def_fg, fill_bg);
            self.visible.push_back(fresh);
        } else {
            let mut top_row = self.visible.remove(top).unwrap();
            top_row.clear(def_fg, fill_bg);
            self.visible.insert(bot, top_row);
        }
    }

    pub fn scroll_down(&mut self, def_fg: [u8; 3], fill_bg: [u8; 3]) {
        let top = self.scroll_top;
        let bot = self.scroll_bot.min(self.rows.saturating_sub(1));

        if top == 0 && bot == self.rows.saturating_sub(1) {
            let mut bot_row = self.visible.pop_back().unwrap();
            bot_row.clear(def_fg, fill_bg);
            self.visible.push_front(bot_row);
        } else {
            let mut bot_row = self.visible.remove(bot).unwrap();
            bot_row.clear(def_fg, fill_bg);
            self.visible.insert(top, bot_row);
        }
    }

    pub fn reflow(&mut self, new_cols: usize, new_rows: usize, def_fg: [u8; 3], def_bg: [u8; 3]) {
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }

        let target_abs_y = self.scrollback.len() + self.cursor_y;
        let mut current_abs_y = 0;

        let mut logical_lines: Vec<(Vec<Cell>, SemanticType, u32, Vec<ImgFrag>)> = Vec::new();
        let mut current_imgs = Vec::new();
        let mut current_line = Vec::new();
        let mut current_semantic = SemanticType::None;
        let mut current_cmd = 0;

        let mut cursor_logical_idx = 0;
        let mut cursor_logical_offset = 0;

        let mut max_active_visible_row = self.cursor_y;
        for (y, row) in self.visible.iter().enumerate() {
            if y > max_active_visible_row {
                let has_content = !row.imgs.is_empty() || row.cells.iter().any(|c| c.c != ' ' || c.bg != def_bg || c.fg != def_fg);
                if has_content {
                    max_active_visible_row = y;
                }
            }
        }

        for row in self.scrollback.iter().chain(self.visible.iter().take(max_active_visible_row + 1)) {
            if current_line.is_empty() {
                current_semantic = row.semantic_type;
                current_cmd = row.cmd;
            }

            let mut actual_len = row.cells.len();
            if !row.is_wrapped {
                while actual_len > 0 {
                    let cell = &row.cells[actual_len - 1];
                    if cell.c != ' ' || cell.bg != def_bg || cell.fg != def_fg {
                        break;
                    }
                    actual_len -= 1;
                }
            }

            if current_abs_y == target_abs_y {
                cursor_logical_idx = logical_lines.len();
                cursor_logical_offset = current_line.len() + self.cursor_x;
            }

            current_line.extend_from_slice(&row.cells[..actual_len]);
            // Strips stay on the line's first row: image rows are blank, so they never rewrap.
            current_imgs.extend_from_slice(&row.imgs);

            if !row.is_wrapped {
                logical_lines.push((current_line, current_semantic, current_cmd, std::mem::take(&mut current_imgs)));
                current_line = Vec::new();
            }
            current_abs_y += 1;
        }
        
        if !current_line.is_empty() {
            if current_abs_y == target_abs_y + 1 {
                cursor_logical_idx = logical_lines.len();
                cursor_logical_offset = current_line.len() + self.cursor_x; 
            }
            logical_lines.push((current_line, current_semantic, current_cmd, current_imgs));
        }

        let mut new_all_rows: Vec<Row> = Vec::with_capacity(logical_lines.len());
        let mut new_cursor_y = 0;
        let mut new_cursor_x = self.cursor_x;

        for (i, (line, sem_type, cmd, mut imgs)) in logical_lines.into_iter().enumerate() {
            let is_cursor_line = i == cursor_logical_idx;

            if line.is_empty() {
                let mut r = Row::new(new_cols, def_fg, def_bg);
                r.semantic_type = sem_type;
                r.cmd = cmd;
                r.imgs = imgs;
                if is_cursor_line {
                    new_cursor_y = new_all_rows.len();
                    new_cursor_x = 0;
                }
                new_all_rows.push(r);
                continue;
            }

            let chunks: Vec<&[Cell]> = line.chunks(new_cols).collect();
            let chunk_count = chunks.len();

            for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
                let mut new_row = Row::new(new_cols, def_fg, def_bg);
                new_row.semantic_type = sem_type;
                new_row.cmd = cmd;
                new_row.imgs = std::mem::take(&mut imgs);
                for (x, cell) in chunk.iter().enumerate() {
                    new_row.cells[x] = *cell; 
                }
                new_row.touch();
                new_row.is_wrapped = chunk_idx < chunk_count - 1;
                
                if is_cursor_line {
                    let chunk_start = chunk_idx * new_cols;
                    let chunk_end = chunk_start + new_cols;
                    if cursor_logical_offset >= chunk_start && (cursor_logical_offset < chunk_end || chunk_idx == chunk_count - 1) {
                        new_cursor_y = new_all_rows.len();
                        new_cursor_x = cursor_logical_offset.saturating_sub(chunk_start).min(new_cols.saturating_sub(1));
                    }
                }
                
                new_all_rows.push(new_row);
            }
        }

        let total_rows = new_all_rows.len();
        let visible_count = total_rows.min(new_rows);
        let scrollback_count = total_rows.saturating_sub(new_rows).min(self.max_scrollback);

        let mut new_visible = std::collections::VecDeque::with_capacity(new_rows);
        let mut new_scrollback = std::collections::VecDeque::with_capacity(self.max_scrollback);

        let scrollback_start = total_rows.saturating_sub(visible_count).saturating_sub(scrollback_count);
        let visible_start = total_rows.saturating_sub(visible_count);
        
        for (idx, row) in new_all_rows.into_iter().skip(scrollback_start).enumerate() {
            let abs_idx = scrollback_start + idx;
            if abs_idx < visible_start {
                new_scrollback.push_back(row);
            } else {
                new_visible.push_back(row);
            }
        }

        while new_visible.len() < new_rows {
            new_visible.push_back(Row::new(new_cols, def_fg, def_bg));
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.visible = new_visible;
        self.scrollback = new_scrollback;

        self.cursor_x = new_cursor_x;
        if new_cursor_y < visible_start {
            self.cursor_y = 0; 
        } else {
            self.cursor_y = new_cursor_y - visible_start;
        }
        
        self.cursor_y = self.cursor_y.min(new_rows.saturating_sub(1));
        self.scroll_top = 0;
        self.scroll_bot = new_rows.saturating_sub(1);
        self.scroll_offset = 0;
    }
}
