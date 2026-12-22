use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;
use vte::Perform;
use super::graphics::Graphics;
use super::grid::{Cell, Grid, Row, SemanticType, ITALIC, STRIKE, UL_COLOR, UL_SHIFT};

/// What the shell told us about one prompt→command→exit cycle (a Warp-style block).
#[derive(Default, Clone)]
pub struct CommandMeta {
    pub command: String,
    pub started: Option<Instant>,
    pub duration: Option<Duration>,
    pub exit: Option<i32>,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => { out.push(v); i += 3; }
            (c, _) => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn color_256_to_rgb(color: u16) -> [u8; 3] {
    match color {
        0  => [0,   0,   0  ],
        1  => [205, 49,  49 ],
        2  => [13,  188, 121],
        3  => [229, 229, 16 ],
        4  => [36,  114, 200],
        5  => [188, 63,  188],
        6  => [17,  168, 205],
        7  => [229, 229, 229],
        8  => [102, 102, 102],
        9  => [241, 76,  76 ],
        10 => [35,  209, 139],
        11 => [245, 245, 67 ],
        12 => [59,  142, 234],
        13 => [214, 112, 214],
        14 => [41,  184, 219],
        15 => [255, 255, 255],
        16..=231 => {
            let n = color - 16;
            let r = if (n / 36) == 0 { 0 } else { (n / 36) * 40 + 55 };
            let g = if ((n % 36) / 6) == 0 { 0 } else { ((n % 36) / 6) * 40 + 55 };
            let b = if (n % 6) == 0 { 0 } else { (n % 6) * 40 + 55 };
            [r as u8, g as u8, b as u8]
        }
        232..=255 => {
            let gray = (color - 232) * 10 + 8;
            [gray as u8, gray as u8, gray as u8]
        }
        _ => [255, 255, 255],
    }
}

fn basic_color(code: u16) -> [u8; 3] {
    match code {
        30 | 40  => [0,   0,   0  ],
        31 | 41  => [205, 49,  49 ],
        32 | 42  => [13,  188, 121],
        33 | 43  => [229, 229, 16 ],
        34 | 44  => [36,  114, 200],
        35 | 45  => [188, 63,  188],
        36 | 46  => [17,  168, 205],
        37 | 47  => [229, 229, 229],
        90 | 100 => [102, 102, 102],
        91 | 101 => [241, 76,  76 ],
        92 | 102 => [35,  209, 139],
        93 | 103 => [245, 245, 67 ],
        94 | 104 => [59,  142, 234],
        95 | 105 => [214, 112, 214],
        96 | 106 => [41,  184, 219],
        97 | 107 => [255, 255, 255],
        _        => [255, 255, 255],
    }
}

fn brighten(color: [u8; 3]) -> [u8; 3] {
    match color {
        [0,   0,   0  ] => [102, 102, 102],
        [205, 49,  49 ] => [241, 76,  76 ],
        [13,  188, 121] => [35,  209, 139],
        [229, 229, 16 ] => [245, 245, 67 ],
        [36,  114, 200] => [59,  142, 234],
        [188, 63,  188] => [214, 112, 214],
        [17,  168, 205] => [41,  184, 219],
        [229, 229, 229] => [255, 255, 255],
        other           => other,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum CursorStyle {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ShellState {
    Unknown,
    Prompt,
    Input,
    Executing,
    Finished(i32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HintKind {
    Url,
    Path,
    Hash,
}

/// Something worth opening or copying on screen: (display row, start col, end col, text, kind).
pub type Hint = (usize, usize, usize, String, HintKind);

/// Scrollback search. Matches are (row id, see `Grid::dropped`, start col, end col) over scrollback + visible,
/// sorted by row; `current` indexes the focused one.
#[derive(Default)]
pub struct Search {
    pub query: String,
    /// Filter mode: rows of this block without a match are hidden, Warp-style live grep.
    pub filter: Option<u32>,
    pub matches: Vec<(usize, usize, usize)>,
    pub current: usize,
}

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    pub primary: Grid,
    pub alt: Grid,
    pub use_alt_screen: bool,
    pub dirty: bool,
    pub current_fg: [u8; 3],
    pub current_bg: [u8; 3],
    pub default_fg: [u8; 3],
    pub default_bg: [u8; 3],
    pub hide_cursor: bool,
    pub saved_cursor_x: usize,
    pub saved_cursor_y: usize,
    bold: bool,
    inverse: bool,
    pub(super) pending_wrap: bool,
    /// DECAWM (?7): off means printing at the last column overwrites it instead of wrapping.
    autowrap: bool,
    /// G0 is the DEC special graphics set (ESC ( 0): ncurses draws its boxes with it.
    dec_graphics: bool,
    /// Last printed char, for REP (CSI b), which ncurses uses for long runs like box edges.
    last_char: char,
    pub app_cursor: bool,
    /// Active xterm mouse tracking mode (1000/1002/1003), 0 when off.
    pub mouse_mode: u16,
    pub mouse_sgr: bool,
    /// Bytes the terminal must send back to the PTY (DSR/DA replies).
    pub responses: Vec<u8>,
    pub title: Option<String>,
    /// Selection in display coordinates: ((row, col), (row, col)), unordered.
    pub selection: Option<((usize, usize), (usize, usize))>,
    /// Working directory reported via OSC 7, used to open new tabs in the same place.
    pub cwd: Option<String>,
    pub commands: HashMap<u32, CommandMeta>,
    pub(super) cmd_id: u32,
    pub selected_block: Option<u32>,
    /// Id of a command that just finished; drained by the app for tab/desktop notifications.
    pub finished: Option<u32>,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub bracketed_paste: bool,
    pub shell_state: ShellState,
    pub search: Option<Search>,
    /// SGR attributes beyond color/bold for the next printed cells, plus the active OSC 8 link.
    pen: Cell,
    /// OSC 8 targets, deduplicated: `ls --hyperlink` repeats the same files every run.
    pub links: Vec<String>,
    link_ids: HashMap<String, u32>,
    /// OSC 52 clipboard writes, drained by the app: (target is PRIMARY, text).
    pub clipboard_writes: Vec<(bool, String)>,
    /// Kitty keyboard protocol flag stacks for the primary and alternate screens.
    kitty_keys: [Vec<u8>; 2],
    /// Blocks whose output is collapsed to a single "▸ N líneas" row.
    pub folded: HashSet<u32>,
    /// Display row -> (primary row index, folded line count or 0). Empty = identity mapping;
    /// only built while something is folded or filtered, see `refresh_view`.
    view: Vec<(usize, usize)>,
    /// Shown for display rows the view leaves empty.
    blank: Row,
    /// Kitty graphics images and placements.
    pub gfx: Graphics,
    /// Cell size in window pixels, for native-size images and pixel-size queries.
    pub cell_px: (f32, f32),
    /// Synchronized output (?2026) began here: the app is mid-redraw, so frames are held back.
    pub synced: Option<Instant>,
    /// Lines scrolled up past the top of scrollback. Block spacing draws the rows taller than
    /// the window, so the oldest ones can still sit above it there; the renderer clamps this
    /// to what is actually hidden.
    pub overscroll: usize,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, def_fg: [u8; 3], def_bg: [u8; 3]) -> Self {
        Self {
            cols,
            rows,
            primary: Grid::new(cols, rows, def_fg, def_bg),
            alt: Grid::new(cols, rows, def_fg, def_bg),
            use_alt_screen: false,
            dirty: true,
            current_fg: def_fg,
            current_bg: def_bg,
            default_fg: def_fg,
            default_bg: def_bg,
            hide_cursor: false,
            saved_cursor_x: 0,
            saved_cursor_y: 0,
            bold: false,
            inverse: false,
            pending_wrap: false,
            autowrap: true,
            dec_graphics: false,
            last_char: ' ',
            app_cursor: false,
            mouse_mode: 0,
            mouse_sgr: false,
            responses: Vec::new(),
            title: None,
            selection: None,
            search: None,
            pen: Cell::blank(def_fg, def_bg),
            links: Vec::new(),
            link_ids: HashMap::new(),
            clipboard_writes: Vec::new(),
            kitty_keys: [Vec::new(), Vec::new()],
            folded: HashSet::new(),
            view: Vec::new(),
            blank: Row::new(cols, def_fg, def_bg),
            gfx: Graphics::default(),
            cell_px: (8.0, 16.0),
            synced: None,
            overscroll: 0,
            cwd: None,
            commands: HashMap::new(),
            cmd_id: 0,
            selected_block: None,
            finished: None,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            bracketed_paste: false,
            shell_state: ShellState::Unknown,
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        self.cols = new_cols;
        self.rows = new_rows;
        self.primary.reflow(new_cols, new_rows, self.default_fg, self.default_bg);
        self.alt.reflow(new_cols, new_rows, self.default_fg, self.default_bg);
        self.blank = Row::new(new_cols, self.default_fg, self.default_bg);
        self.refresh_view();
        self.dirty = true;
    }

    pub(super) fn screen(&self) -> &Grid {
        if self.use_alt_screen { &self.alt } else { &self.primary }
    }

    pub(super) fn screen_mut(&mut self) -> &mut Grid {
        if self.use_alt_screen { &mut self.alt } else { &mut self.primary }
    }

    /// Index into the screen's scrollback + visible rows for display row `y`; None = blank row.
    fn index_of(&self, y: usize) -> Option<usize> {
        if !self.view.is_empty() {
            return self.view.get(y).map(|v| v.0);
        }
        let g = self.screen();
        Some(g.scrollback.len() - g.scroll_offset + y.min(self.rows.saturating_sub(1)))
    }

    fn row_at(g: &Grid, i: usize) -> &Row {
        g.scrollback.get(i).unwrap_or_else(|| &g.visible[(i - g.scrollback.len()).min(g.visible.len() - 1)])
    }

    pub fn is_cursor(&self, x: usize, y: usize) -> bool {
        let g = self.screen();
        g.scroll_offset == 0 && g.cursor_x == x && self.index_of(y) == Some(g.scrollback.len() + g.cursor_y)
    }

    /// Display row holding the cursor, or the last row while scrolled back.
    pub fn cursor_row(&self) -> usize {
        let g = self.screen();
        (0..self.rows).find(|&y| self.is_cursor(g.cursor_x, y)).unwrap_or(self.rows - 1)
    }

    pub fn get_cell(&self, x: usize, y: usize) -> &Cell {
        let cells = &self.row(y).cells;
        &cells[x.min(cells.len() - 1)]
    }

    fn same_output(a: &Row, b: &Row) -> bool {
        a.cmd == b.cmd && b.semantic_type == SemanticType::Output
    }

    /// First output row of a folded block: it stays, drawn as the "▸ N líneas" placeholder.
    fn fold_head(&self, i: usize) -> bool {
        let g = &self.primary;
        let r = Self::row_at(g, i);
        r.semantic_type == SemanticType::Output && self.folded.contains(&r.cmd) && (i == 0 || !Self::same_output(r, Self::row_at(g, i - 1)))
    }

    fn hidden(&self, i: usize) -> bool {
        let g = &self.primary;
        let r = Self::row_at(g, i);
        if r.semantic_type != SemanticType::Output || r.cmd == 0 {
            return false;
        }
        let filtered = self.search.as_ref().is_some_and(|s| {
            s.filter == Some(r.cmd) && !s.query.is_empty() && s.matches.binary_search_by_key(&(g.dropped + i), |m| m.0).is_err()
        });
        filtered || (self.folded.contains(&r.cmd) && !self.fold_head(i))
    }

    /// Rebuilds the display-row mapping, walking up from the bottom row and skipping hidden rows
    /// so folded/filtered blocks free their space for the history above them.
    pub fn refresh_view(&mut self) {
        self.view.clear();
        let filtering = self.search.as_ref().is_some_and(|s| s.filter.is_some());
        if self.use_alt_screen || (self.folded.is_empty() && !filtering) {
            return;
        }
        let g = &self.primary;
        let total = g.scrollback.len() + g.visible.len();
        let mut i = total - g.scroll_offset;
        let mut view = Vec::with_capacity(self.rows);
        while view.len() < self.rows && i > 0 {
            i -= 1;
            if self.hidden(i) {
                continue;
            }
            let n = if self.fold_head(i) {
                let head = Self::row_at(g, i);
                (i..total).take_while(|&j| Self::same_output(head, Self::row_at(g, j))).count()
            } else {
                0
            };
            view.push((i, n));
        }
        view.reverse();
        self.view = view;
        self.dirty = true;
    }

    /// (block id, hidden line count) when display row `y` is a fold placeholder.
    pub fn folded_at(&self, y: usize) -> Option<(u32, usize)> {
        let &(i, n) = self.view.get(y).filter(|v| v.1 > 0)?;
        Some((Self::row_at(&self.primary, i).cmd, n))
    }

    pub fn toggle_fold(&mut self, id: u32) {
        if !self.folded.remove(&id) {
            self.folded.insert(id);
        }
        self.refresh_view();
    }

    pub fn scroll_offset(&self) -> usize {
        self.screen().scroll_offset
    }

    fn ordered_selection(&self) -> Option<((usize, usize), (usize, usize))> {
        self.selection.map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    pub fn is_selected(&self, x: usize, y: usize) -> bool {
        self.ordered_selection().is_some_and(|(s, e)| (y, x) >= s && (y, x) <= e)
    }

    pub fn selection_text(&self) -> String {
        let Some((s, e)) = self.ordered_selection() else { return String::new() };
        let mut out = String::new();
        for y in s.0..=e.0.min(self.rows.saturating_sub(1)) {
            let row = self.row(y);
            let to = if y == e.0 { e.1 + 1 } else { row.cells.len() }.min(row.cells.len());
            let from = if y == s.0 { s.1.min(to) } else { 0 };
            let line: String = row.cells[from..to].iter().map(|c| c.c).filter(|&c| c != '\0').collect();
            // Soft-wrapped rows are one logical line: no trim, no newline.
            if row.is_wrapped && y != e.0 {
                out.push_str(&line);
            } else {
                out.push_str(line.trim_end());
                if y != e.0 { out.push('\n'); }
            }
        }
        out
    }

    /// Theme switch: recolor cells that use the old defaults so existing output follows the theme.
    pub fn set_default_colors(&mut self, fg: [u8; 3], bg: [u8; 3]) {
        let (old_fg, old_bg) = (self.default_fg, self.default_bg);
        for grid in [&mut self.primary, &mut self.alt] {
            for row in grid.scrollback.iter_mut().chain(grid.visible.iter_mut()) {
                for cell in &mut row.cells {
                    if cell.fg == old_fg { cell.fg = fg; }
                    if cell.bg == old_bg { cell.bg = bg; }
                }
                row.touch();
            }
        }
        self.blank = Row::new(self.cols, fg, bg);
        if self.current_fg == old_fg { self.current_fg = fg; }
        if self.current_bg == old_bg { self.current_bg = bg; }
        self.default_fg = fg;
        self.default_bg = bg;
        self.dirty = true;
    }

    pub(super) fn current_semantic(&self) -> SemanticType {
        match self.shell_state {
            ShellState::Prompt => SemanticType::Prompt,
            ShellState::Input => SemanticType::Input,
            ShellState::Executing | ShellState::Finished(_) => SemanticType::Output,
            ShellState::Unknown => SemanticType::None,
        }
    }

    /// LF/IND semantics shared by print-wrap, C0 LF and ESC D/E: honours the scroll region.
    pub(super) fn linefeed(&mut self) {
        let (rows, def_fg, fill_bg) = (self.rows, self.default_fg, self.current_bg);
        let (sem, cmd) = (self.current_semantic(), self.cmd_id);
        let screen = self.screen_mut();
        let bot = screen.scroll_bot.min(rows - 1);
        if screen.cursor_y == bot {
            screen.scroll_up(def_fg, fill_bg);
        } else if screen.cursor_y < rows - 1 {
            screen.cursor_y += 1;
        }
        let cy = screen.cursor_y;
        screen.visible[cy].semantic_type = sem;
        screen.visible[cy].cmd = cmd;
    }

    /// Display row `y` (scrollback offset applied).
    pub fn row(&self, y: usize) -> &Row {
        self.index_of(y).map_or(&self.blank, |i| Self::row_at(self.screen(), i))
    }

    /// Blocks live on the primary screen only; scans scrollback + visible in order.
    fn block_rows(&self) -> impl Iterator<Item = (usize, &Row)> {
        self.primary.scrollback.iter().chain(self.primary.visible.iter()).enumerate()
    }

    pub fn block_at(&self, y: usize) -> Option<u32> {
        let id = self.row(y).cmd;
        (!self.use_alt_screen && id != 0).then_some(id)
    }

    /// Output text of a block, soft-wraps joined and trailing blank lines dropped.
    pub fn block_output(&self, id: u32) -> String {
        let mut out = String::new();
        for (_, row) in self.block_rows().filter(|(_, r)| r.cmd == id && r.semantic_type == SemanticType::Output) {
            let line: String = row.cells.iter().map(|c| c.c).filter(|&c| c != '\0').collect();
            if row.is_wrapped {
                out.push_str(&line);
            } else {
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
        out.trim_end().to_string()
    }

    /// Moves the block selection to the previous/next finished command and scrolls it into view.
    pub fn select_block(&mut self, dir: i32) {
        let mut ids: Vec<u32> = self.block_rows().map(|(_, r)| r.cmd).filter(|id| self.commands.get(id).is_some_and(|m| m.exit.is_some())).collect();
        ids.dedup();
        let Some(&last) = ids.last() else { return };
        let next = match self.selected_block.and_then(|s| ids.iter().position(|&i| i == s)) {
            Some(i) => ids[(i as i32 + dir).clamp(0, ids.len() as i32 - 1) as usize],
            None => last,
        };
        self.selected_block = Some(next);
        let Some(top) = self.block_rows().find(|(_, r)| r.cmd == next).map(|(i, _)| i) else { return };
        let g = &mut self.primary;
        let view_top = g.scrollback.len() - g.scroll_offset;
        if top < view_top || top >= view_top + g.rows {
            g.scroll_offset = g.scrollback.len().saturating_sub(top).min(g.scrollback.len());
            self.refresh_view();
        }
        self.dirty = true;
    }

    /// Column span [start, end) of the whitespace-delimited token under (row, col), so paths and
    /// URLs come out whole. Single-row only.
    pub fn word_at(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        let cells = &self.row(row).cells;
        // '\0' is the trailing half of a wide char: part of the word, not a separator.
        let sep = |i: usize| cells[i].c.is_whitespace() || "<>\"'`│".contains(cells[i].c);
        if col >= cells.len() || sep(col) {
            return None;
        }
        let start = (0..col).rev().find(|&i| sep(i)).map_or(0, |i| i + 1);
        let end = (col..cells.len()).find(|&i| sep(i)).unwrap_or(cells.len());
        Some((start, end))
    }

    /// Recomputes matches (case-insensitive) for the current query, limited to the selected
    /// block when there is one, Warp-style. Keeps focus on the newest match.
    // shortcut: matches never span soft-wrapped rows, and output that arrives later isn't
    // searched until the query changes; join wrapped rows / refresh on output if that bites.
    pub fn search_refresh(&mut self) {
        let Some(search) = self.search.as_ref() else { return };
        let query: Vec<char> = search.query.chars().flat_map(char::to_lowercase).collect();
        let block = search.filter.or(self.selected_block).filter(|_| !self.use_alt_screen);
        let screen = self.screen();
        let base = screen.dropped;
        let mut matches = Vec::new();
        if !query.is_empty() {
            for (abs, row) in screen.scrollback.iter().chain(screen.visible.iter()).enumerate() {
                if block.is_some_and(|id| row.cmd != id) {
                    continue;
                }
                // (lowercased char, col); wide-char tails are skipped so columns stay exact.
                let chars: Vec<(char, usize)> = row.cells.iter().enumerate()
                    .filter(|(_, c)| c.c != '\0')
                    .map(|(i, c)| (c.c.to_lowercase().next().unwrap_or(c.c), i))
                    .collect();
                let mut i = 0;
                while i + query.len() <= chars.len() {
                    if chars[i..i + query.len()].iter().map(|p| p.0).eq(query.iter().copied()) {
                        let end = chars.get(i + query.len()).map_or(row.cells.len(), |p| p.1);
                        matches.push((base + abs, chars[i].1, end));
                        i += query.len();
                    } else {
                        i += 1;
                    }
                }
            }
        }
        let search = self.search.as_mut().expect("checked above");
        search.current = matches.len().saturating_sub(1);
        search.matches = matches;
        self.refresh_view();
        self.search_step(0);
    }

    /// Moves focus `dir` matches (negative = older) and scrolls so it sits mid-screen.
    pub fn search_step(&mut self, dir: isize) {
        let alt = self.use_alt_screen;
        let rows = self.rows;
        let Some(search) = self.search.as_mut() else { return };
        let n = search.matches.len();
        if n == 0 {
            return;
        }
        search.current = (search.current as isize + dir).rem_euclid(n as isize) as usize;
        let abs = search.matches[search.current].0;
        // Filtering already packs the matching rows into view; jumping would just hide them.
        if !alt && search.filter.is_none() {
            let g = &mut self.primary;
            g.scroll_offset = (g.dropped + g.scrollback.len() + rows / 2).saturating_sub(abs).min(g.scrollback.len());
            self.refresh_view();
        }
        self.dirty = true;
    }

    /// Search row id of display row `y` (usize::MAX for blank rows, which never match).
    fn display_to_abs(&self, y: usize) -> usize {
        self.index_of(y).map_or(usize::MAX, |i| self.screen().dropped + i)
    }

    /// Matches on display row `y` as (start col, end col, is focused).
    pub fn search_hits(&self, y: usize) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
        let abs = self.display_to_abs(y);
        let s = self.search.as_ref();
        let m = s.map_or(&[][..], |s| &s.matches[..]);
        let from = m.partition_point(|h| h.0 < abs);
        m[from..].iter().enumerate().take_while(move |(_, h)| h.0 == abs)
            .map(move |(i, h)| (h.1, h.2, s.is_some_and(|s| s.current == from + i)))
    }

    /// Display row of the focused match, if it is on screen.
    pub fn search_focus(&self) -> Option<usize> {
        let s = self.search.as_ref()?;
        let abs = s.matches.get(s.current)?.0;
        (0..self.rows).find(|&y| self.display_to_abs(y) == abs)
    }

    /// URLs, OSC 8 links, existing paths and git hashes in the visible rows, for keyboard hints.
    pub fn hint_targets(&self) -> Vec<Hint> {
        let home = std::env::var("HOME").ok();
        let resolve = |t: &str| -> Option<String> {
            let p = match t.strip_prefix("~/") {
                Some(rest) => format!("{}/{rest}", home.as_deref()?),
                None if t.starts_with('/') => t.to_string(),
                None => format!("{}/{t}", self.cwd.as_deref()?),
            };
            std::path::Path::new(&p).exists().then_some(p)
        };
        let mut out = Vec::new();
        for y in 0..self.rows {
            let cells = &self.row(y).cells;
            let mut x = 0;
            while x < cells.len() {
                if let Some(link) = cells[x].link.checked_sub(1) {
                    let end = (x..cells.len()).find(|&i| cells[i].link != cells[x].link).unwrap_or(cells.len());
                    if let Some(url) = self.links.get(link as usize) {
                        out.push((y, x, end, url.clone(), HintKind::Url));
                    }
                    x = end;
                    continue;
                }
                let Some((start, end)) = self.word_at(y, x) else { x += 1; continue };
                x = end;
                // (char, col) so trimming the token keeps exact columns.
                let mut tok: Vec<(char, usize)> = (start..end).filter(|&i| cells[i].c != '\0').map(|i| (cells[i].c, i)).collect();
                let text = |t: &[(char, usize)]| t.iter().map(|p| p.0).collect::<String>();
                let s = text(&tok);
                if let Some(at) = ["https://", "http://", "file://", "ftp://"].iter().filter_map(|p| s.find(p)).min() {
                    let at = s[..at].chars().count();
                    tok.drain(..at);
                    while tok.last().is_some_and(|p| ".,;:!?)]}".contains(p.0)) { tok.pop(); }
                    if tok.len() > 8 {
                        out.push((y, tok[0].1, tok[tok.len() - 1].1 + 1, text(&tok), HintKind::Url));
                    }
                    continue;
                }
                while tok.first().is_some_and(|p| "([{".contains(p.0)) { tok.remove(0); }
                while tok.last().is_some_and(|p| ".,;)]}".contains(p.0)) { tok.pop(); }
                let s = text(&tok);
                if s.len() >= 7 && s.len() <= 40 && s.chars().all(|c| c.is_ascii_hexdigit())
                    && s.chars().any(|c| c.is_ascii_digit()) && s.chars().any(|c| c.is_ascii_alphabetic())
                {
                    out.push((y, tok[0].1, tok[tok.len() - 1].1 + 1, s, HintKind::Hash));
                    continue;
                }
                // Compiler-style "src/x.rs:12:5": hint the file, keep the whole span clickable.
                let path = s.split(':').next().unwrap_or("");
                if path.len() >= 2 && let Some(full) = resolve(path) {
                    out.push((y, tok[0].1, tok[tok.len() - 1].1 + 1, full, HintKind::Path));
                }
            }
        }
        out
    }

    /// http(s)/file URL under display cell (row, col), if any. Single-row only.
    pub fn url_at(&self, row: usize, col: usize) -> Option<String> {
        if let Some(link) = self.row(row).cells.get(col).and_then(|c| c.link.checked_sub(1)) {
            return self.links.get(link as usize).cloned();
        }
        let (start, end) = self.word_at(row, col)?;
        let token: String = self.row(row).cells[start..end].iter().map(|c| c.c).filter(|&c| c != '\0').collect();
        let at = ["https://", "http://", "file://"].iter().filter_map(|p| token.find(p)).min()?;
        let url = token[at..].trim_end_matches(|c| ".,;:!?)]}".contains(c));
        (url.len() > 8).then(|| url.to_string())
    }

    fn set_dec_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.app_cursor = on,
            25 => self.hide_cursor = !on,
            7 => self.autowrap = on,
            1048 if on => (self.saved_cursor_x, self.saved_cursor_y) = (self.screen().cursor_x, self.screen().cursor_y),
            1048 => {
                let (x, y) = (self.saved_cursor_x.min(self.cols - 1), self.saved_cursor_y.min(self.rows - 1));
                let g = self.screen_mut();
                (g.cursor_x, g.cursor_y) = (x, y);
            }
            // 47/1047 are the older alt-screen modes; treating them as 1049 also restores the cursor, which is harmless.
            47 | 1047 | 1049 if on && !self.use_alt_screen => {
                self.saved_cursor_x = self.primary.cursor_x;
                self.saved_cursor_y = self.primary.cursor_y;
                self.use_alt_screen = true;
                self.alt = Grid::new(self.cols, self.rows, self.default_fg, self.default_bg);
            }
            47 | 1047 | 1049 if !on && self.use_alt_screen => {
                self.use_alt_screen = false;
                self.primary.cursor_x = self.saved_cursor_x.min(self.cols.saturating_sub(1));
                self.primary.cursor_y = self.saved_cursor_y.min(self.rows.saturating_sub(1));
            }
            1000 | 1002 | 1003 => self.mouse_mode = if on { mode } else { 0 },
            1006 => self.mouse_sgr = on,
            2004 => self.bracketed_paste = on,
            2026 => self.synced = on.then(Instant::now),
            _ => {}
        }
    }

    /// DECRQM state: 1 set, 2 reset, 0 unknown. Apps probe 2026 this way before using it.
    fn dec_mode(&self, mode: u16) -> u8 {
        let on = match mode {
            1 => self.app_cursor,
            7 => self.autowrap,
            25 => !self.hide_cursor,
            1000 | 1002 | 1003 => self.mouse_mode == mode,
            1006 => self.mouse_sgr,
            1049 => self.use_alt_screen,
            2004 => self.bracketed_paste,
            2026 => self.synced.is_some(),
            _ => return 0,
        };
        if on { 1 } else { 2 }
    }

    pub fn scroll(&mut self, mut lines: isize) {
        if self.use_alt_screen { return; }
        let max_offset = self.primary.scrollback.len();
        let current = self.primary.scroll_offset as isize;
        if lines < 0 && self.overscroll > 0 {
            let back = self.overscroll.min(lines.unsigned_abs());
            self.overscroll -= back;
            lines += back as isize;
            self.dirty = true;
        }
        if current + lines > max_offset as isize {
            self.overscroll += (current + lines - max_offset as isize) as usize;
            self.dirty = true;
        }
        let mut new_offset = (current + lines).clamp(0, max_offset as isize) as usize;
        // Step over folded/filtered rows, or the wheel would seem stuck inside them.
        let total = max_offset + self.primary.visible.len();
        while new_offset > 0 && new_offset < max_offset && self.hidden(total - new_offset - 1) {
            new_offset = (new_offset as isize + lines.signum()) as usize;
        }
        if new_offset != self.primary.scroll_offset {
            self.primary.scroll_offset = new_offset;
            self.refresh_view();
            self.dirty = true;
        }
    }

    pub fn snap_to_bottom(&mut self) {
        self.overscroll = 0;
        if self.primary.scroll_offset > 0 {
            self.primary.scroll_offset = 0;
            self.refresh_view();
            self.dirty = true;
        }
    }

    fn effective_fg(&self) -> [u8; 3] {
        if self.bold {
            brighten(self.current_fg)
        } else {
            self.current_fg
        }
    }

    /// Active kitty keyboard flags; only "disambiguate" (1) is implemented, so that's all we report.
    pub fn kitty_flags(&self) -> u8 {
        self.kitty_keys[self.use_alt_screen as usize].last().copied().unwrap_or(0)
    }

    fn reset_pen(&mut self) {
        self.current_fg = self.default_fg;
        self.current_bg = self.default_bg;
        self.bold = false;
        self.inverse = false;
        let link = self.pen.link;
        // A hyperlink spans SGR resets: only OSC 8 ends it.
        self.pen = Cell { link, ..Cell::blank(self.default_fg, self.default_bg) };
    }

    /// Color after SGR 38/48/58 at `params[*i]`, in either `38;2;r;g;b` or `38:2::r:g:b` form.
    fn sgr_color(params: &[&[u16]], i: &mut usize) -> Option<[u8; 3]> {
        let p = params[*i];
        let rgb = |v: &[u16]| [v[0] as u8, v[1] as u8, v[2] as u8];
        if p.len() > 1 {
            return match p[1] {
                5 => p.get(2).map(|&n| color_256_to_rgb(n)),
                // The colon form may carry a color-space id before r:g:b.
                2 if p.len() >= 6 => Some(rgb(&p[3..6])),
                2 if p.len() == 5 => Some(rgb(&p[2..5])),
                _ => None,
            };
        }
        let arg = |k: usize| params.get(*i + k).map(|q| q[0]);
        match arg(1)? {
            5 => {
                let n = arg(2)?;
                *i += 2;
                Some(color_256_to_rgb(n))
            }
            2 => {
                let c = [arg(2)?, arg(3)?, arg(4)?];
                *i += 4;
                Some(rgb(&c))
            }
            _ => None,
        }
    }

    fn set_underline(&mut self, style: u8) {
        self.pen.attrs = (self.pen.attrs & ((1 << UL_SHIFT) - 1)) | (style.min(5) << UL_SHIFT);
    }

    fn handle_sgr(&mut self, params: &[&[u16]]) {
        if params.is_empty() {
            self.reset_pen();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            match params[i][0] {
                0 => self.reset_pen(),
                3 => self.pen.attrs |= ITALIC,
                23 => self.pen.attrs &= !ITALIC,
                4 => self.set_underline(params[i].get(1).map_or(1, |&s| s as u8)),
                21 => self.set_underline(2),
                24 => self.set_underline(0),
                9 => self.pen.attrs |= STRIKE,
                29 => self.pen.attrs &= !STRIKE,
                58 => {
                    if let Some(c) = Self::sgr_color(params, &mut i) {
                        self.pen.ul = c;
                        self.pen.attrs |= UL_COLOR;
                    }
                }
                59 => self.pen.attrs &= !UL_COLOR,
                1 => { self.bold = true; }
                2 | 22 => { self.bold = false; }
                7 => self.inverse = true,
                27 => self.inverse = false,
                39 => self.current_fg = self.default_fg,
                49 => self.current_bg = self.default_bg,
                n @ (30..=37 | 90..=97) => self.current_fg = basic_color(n),
                n @ (40..=47 | 100..=107) => self.current_bg = basic_color(n),
                38 => {
                    if let Some(c) = Self::sgr_color(params, &mut i) {
                        self.current_fg = c;
                    }
                }
                48 => {
                    if let Some(c) = Self::sgr_color(params, &mut i) {
                        self.current_bg = c;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

}

impl Perform for Terminal {
    fn print(&mut self, c: char) {
        if matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}') {
            return;
        }
        let c = if self.dec_graphics { dec_special(c) } else { c };
        let char_width = c.width().unwrap_or(1);
        if char_width == 0 {
            return;
        }
        self.last_char = c;
        let cols = self.cols;
        let (mut fg, mut bg) = (self.effective_fg(), self.current_bg);
        if self.inverse {
            std::mem::swap(&mut fg, &mut bg);
        }

        if self.pending_wrap || self.screen().cursor_x + char_width > cols {
            let autowrap = self.autowrap;
            let screen = self.screen_mut();
            if autowrap {
                let cy = screen.cursor_y;
                screen.visible[cy].is_wrapped = true;
                screen.cursor_x = 0;
                self.linefeed();
            } else {
                screen.cursor_x = cols.saturating_sub(char_width);
            }
        }
        self.pending_wrap = false;

        let (sem, bold, cmd) = (self.current_semantic(), self.bold, self.cmd_id);
        let screen = if self.use_alt_screen { &mut self.alt } else { &mut self.primary };
        let (cx, cy) = (screen.cursor_x, screen.cursor_y);
        let cell = Cell { c, fg, bg, bold, ..self.pen };
        *screen.get_cell_mut(cx, cy) = cell;
        if char_width == 2 && cx + 1 < cols {
            *screen.get_cell_mut(cx + 1, cy) = Cell { c: '\0', ..cell };
        }
        screen.visible[cy].semantic_type = sem;
        screen.visible[cy].cmd = cmd;
        screen.cursor_x += char_width;
        if screen.cursor_x >= cols {
            screen.cursor_x = cols - 1;
            self.pending_wrap = self.autowrap;
        }
        self.dirty = true;
    }

    fn execute(&mut self, byte: u8) {
        self.pending_wrap = false;
        let cols = self.cols;
        match byte {
            10 | 11 | 12 => self.linefeed(),
            9 => {
                let screen = self.screen_mut();
                screen.cursor_x = (((screen.cursor_x / 8) + 1) * 8).min(cols.saturating_sub(1));
            }
            13 => self.screen_mut().cursor_x = 0,
            8 => {
                let screen = self.screen_mut();
                screen.cursor_x = screen.cursor_x.saturating_sub(1);
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn csi_dispatch(&mut self, params: &consts::Params, intermediates: &[u8], _ignore: bool, action: char) {
        let mut args = params.iter().map(|param| param[0]);
        self.pending_wrap = false;
        self.dirty = true;

        match (intermediates, action) {
            ([], _) => {}
            ([b'?'], 'h' | 'l') => {
                for mode in args {
                    self.set_dec_mode(mode, action == 'h');
                }
                return;
            }
            ([b' '], 'q') => {
                let (style, blink) = match args.next().unwrap_or(0) {
                    0 | 1 => (CursorStyle::Block, true),
                    2 => (CursorStyle::Block, false),
                    3 => (CursorStyle::Underline, true),
                    4 => (CursorStyle::Underline, false),
                    5 => (CursorStyle::Bar, true),
                    6 => (CursorStyle::Bar, false),
                    _ => return,
                };
                self.cursor_style = style;
                self.cursor_blink = blink;
                return;
            }
            // Kitty keyboard protocol: push (>), pop (<), set (=) and query (?).
            ([b'>'], 'u') => {
                let stack = &mut self.kitty_keys[self.use_alt_screen as usize];
                // Bounded like kitty does, so a misbehaving app can't grow it forever.
                if stack.len() >= 16 { stack.remove(0); }
                stack.push(args.next().unwrap_or(0) as u8 & 1);
                return;
            }
            ([b'<'], 'u') => {
                let stack = &mut self.kitty_keys[self.use_alt_screen as usize];
                let n = (args.next().unwrap_or(1).max(1) as usize).min(stack.len());
                stack.truncate(stack.len() - n);
                return;
            }
            ([b'='], 'u') => {
                let (flags, mode) = (args.next().unwrap_or(0) as u8 & 1, args.next().unwrap_or(1));
                let stack = &mut self.kitty_keys[self.use_alt_screen as usize];
                let cur = stack.last().copied().unwrap_or(0);
                let new = match mode { 2 => cur | flags, 3 => cur & !flags, _ => flags };
                match stack.last_mut() { Some(top) => *top = new, None => stack.push(new) }
                return;
            }
            ([b'?', b'$'], 'p') => {
                let mode = args.next().unwrap_or(0);
                let reply = format!("\x1b[?{mode};{}$y", self.dec_mode(mode));
                self.responses.extend_from_slice(reply.as_bytes());
                return;
            }
            ([b'?'], 'u') => {
                let reply = format!("\x1b[?{}u", self.kitty_flags());
                self.responses.extend_from_slice(reply.as_bytes());
                return;
            }
            // Private/intermediate variants (CSI > m, ...) must never fall through as plain SGR/motion.
            _ => return,
        }

        let cols = self.cols;
        let rows = self.rows;
        let screen = if self.use_alt_screen { &mut self.alt } else { &mut self.primary };

        match action {
            'K' => {
                let cy = screen.cursor_y;
                let fill_fg = self.current_fg;
                let fill_bg = self.current_bg;
                match args.next().unwrap_or(0) {
                    0 => for x in screen.cursor_x..cols {
                        let cell = screen.get_cell_mut(x, cy);
                        *cell = Cell::blank(fill_fg, fill_bg);
                    },
                    1 => for x in 0..=screen.cursor_x {
                        let cell = screen.get_cell_mut(x, cy);
                        *cell = Cell::blank(fill_fg, fill_bg);
                    },
                    2 => for x in 0..cols {
                        let cell = screen.get_cell_mut(x, cy);
                        *cell = Cell::blank(fill_fg, fill_bg);
                    },
                    _ => {}
                }
            }
            'J' => {
                let cy = screen.cursor_y;
                let cx = screen.cursor_x;
                let fill_fg = self.current_fg;
                let fill_bg = self.current_bg;
                match args.next().unwrap_or(0) {
                    0 => {
                        for x in cx..cols {
                            let cell = screen.get_cell_mut(x, cy);
                            *cell = Cell::blank(fill_fg, fill_bg);
                        }
                        for y in (cy + 1)..rows {
                            screen.visible[y].semantic_type = SemanticType::None; 
                            for x in 0..cols {
                                let cell = screen.get_cell_mut(x, y);
                                *cell = Cell::blank(fill_fg, fill_bg);
                            }
                        }
                    }
                    1 => {
                        for y in 0..cy {
                            screen.visible[y].semantic_type = SemanticType::None;    
                            for x in 0..cols {
                                let cell = screen.get_cell_mut(x, y);
                                *cell = Cell::blank(fill_fg, fill_bg);
                            }
                        }
                        for x in 0..=cx {
                            let cell = screen.get_cell_mut(x, cy);
                            *cell = Cell::blank(fill_fg, fill_bg);
                        }
                    }
                    2 => {
                        for y in 0..rows {
                            screen.visible[y].semantic_type = SemanticType::None;    
                            // Kitty semantics: clearing the screen also removes the images on it.
                            screen.visible[y].imgs.clear();
                            for x in 0..cols {
                                let cell = screen.get_cell_mut(x, y);
                                *cell = Cell::blank(fill_fg, fill_bg);
                            }
                        }
                    }
                    3 => {
                        for y in 0..rows {
                            screen.visible[y].semantic_type = SemanticType::None; 
                            screen.visible[y].imgs.clear();
                            for x in 0..cols {
                                let cell = screen.get_cell_mut(x, y);
                                *cell = Cell::blank(fill_fg, fill_bg);
                            }
                        }
                        screen.scrollback.clear();
                        screen.scroll_offset = 0;
                        screen.cursor_x = 0;
                        screen.cursor_y = 0;
                    }
                    _ => {}
                }
            }
            'A' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = screen.cursor_y.saturating_sub(n);
            }
            'B' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = (screen.cursor_y + n).min(rows - 1);
            }
            'C' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_x = (screen.cursor_x + n).min(cols - 1);
            }
            'D' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_x = screen.cursor_x.saturating_sub(n);
            }
            'E' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = (screen.cursor_y + n).min(rows - 1);
                screen.cursor_x = 0;
            }
            'F' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = screen.cursor_y.saturating_sub(n);
                screen.cursor_x = 0;
            }
            'G' => {
                let col = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_x = (col - 1).min(cols - 1);
            }
            'H' | 'f' => {
                let row = args.next().unwrap_or(1).max(1) as usize;
                let col = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = (row - 1).min(rows - 1);
                screen.cursor_x = (col - 1).min(cols - 1);
            }
            'd' => {
                let row = args.next().unwrap_or(1).max(1) as usize;
                screen.cursor_y = (row - 1).min(rows - 1);
            }
            // IL/DL rotate whole rows inside the scroll region, so wrap flags, block tags and
            // images move with their text (copying cells left those behind).
            'L' | 'M' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                let cy = screen.cursor_y;
                let bot = screen.scroll_bot.min(rows - 1);
                let (fill_fg, fill_bg) = (self.current_fg, self.current_bg);
                if cy >= screen.scroll_top && cy <= bot {
                    for _ in 0..n.min(bot - cy + 1) {
                        let (from, to) = if action == 'L' { (bot, cy) } else { (cy, bot) };
                        let Some(mut row) = screen.visible.remove(from) else { break };
                        row.clear(fill_fg, fill_bg);
                        screen.visible.insert(to, row);
                    }
                }
                screen.cursor_x = 0;
            }
            'P' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                let cy = screen.cursor_y;
                let cx = screen.cursor_x;
                let fill_fg = self.current_fg;
                let fill_bg = self.current_bg;
                let end = cols.saturating_sub(n);
                for x in cx..end {
                    screen.visible[cy].cells[x] = screen.visible[cy].cells[x + n];
                }
                screen.visible[cy].touch();
                for x in end..cols {
                    let cell = screen.get_cell_mut(x, cy);
                    *cell = Cell::blank(fill_fg, fill_bg);
                }
            }
            'X' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                let cy = screen.cursor_y;
                let cx = screen.cursor_x;
                let fill_fg = self.current_fg;
                let fill_bg = self.current_bg;
                for x in cx..(cx + n).min(cols) {
                    let cell = screen.get_cell_mut(x, cy);
                    *cell = Cell::blank(fill_fg, fill_bg);
                }
            }
            '@' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                let cy = screen.cursor_y;
                let cx = screen.cursor_x;
                let fill_fg = self.current_fg;
                let fill_bg = self.current_bg;
                let shift_end = cols.saturating_sub(n);
                for x in (cx..shift_end).rev() {
                    screen.visible[cy].cells[x + n] = screen.visible[cy].cells[x];
                }
                screen.visible[cy].touch();
                for x in cx..(cx + n).min(cols) {
                    let cell = screen.get_cell_mut(x, cy);
                    *cell = Cell::blank(fill_fg, fill_bg);
                }
            }
            'S' => {
                // Past the region height more scrolling only pushes blank rows into history.
                let n = (args.next().unwrap_or(1).max(1) as usize).min(rows);
                let fill_bg = self.current_bg;
                let def_fg = self.default_fg;
                for _ in 0..n {
                    screen.scroll_up(def_fg, fill_bg);
                }
            }
            'T' => {
                // Past the region height more scrolling only pushes blank rows into history.
                let n = (args.next().unwrap_or(1).max(1) as usize).min(rows);
                let fill_bg = self.current_bg;
                let def_fg = self.default_fg;
                for _ in 0..n {
                    screen.scroll_down(def_fg, fill_bg);
                }
            }
            'r' => {
                let top = args.next().unwrap_or(1).max(1) as usize - 1;
                let bot = match args.next() {
                    Some(b) if b > 0 => (b as usize - 1).min(rows - 1),
                    _ => rows - 1,
                };
                // DECSTBM with an empty/inverted region is ignored, as in xterm.
                if top < bot {
                    screen.scroll_top = top;
                    screen.scroll_bot = bot;
                    screen.cursor_x = 0;
                    screen.cursor_y = 0;
                }
            }
            'b' => {
                let n = (args.next().unwrap_or(1).max(1) as usize).min(cols * rows);
                // Already mapped through the charset when first printed.
                let (c, dec) = (self.last_char, std::mem::replace(&mut self.dec_graphics, false));
                for _ in 0..n {
                    self.print(c);
                }
                self.dec_graphics = dec;
            }
            'Z' => {
                let n = args.next().unwrap_or(1).max(1) as usize;
                for _ in 0..n.min(cols) {
                    screen.cursor_x = screen.cursor_x.saturating_sub(1) / 8 * 8;
                }
            }
            // SCOSC/SCORC (DECSLRM would need left/right margin mode, which we don't support).
            's' => (self.saved_cursor_x, self.saved_cursor_y) = (screen.cursor_x, screen.cursor_y),
            'u' => {
                screen.cursor_x = self.saved_cursor_x.min(cols - 1);
                screen.cursor_y = self.saved_cursor_y.min(rows - 1);
            }
            'n' => {
                let reply = match args.next().unwrap_or(0) {
                    5 => "\x1b[0n".to_string(),
                    6 => format!("\x1b[{};{}R", screen.cursor_y + 1, screen.cursor_x + 1),
                    _ => String::new(),
                };
                self.responses.extend_from_slice(reply.as_bytes());
            }
            // VT220 + ANSI color. kitten's parser ignores a bare `?6c`: it wants `;`-separated attributes.
            'c' if args.next().unwrap_or(0) == 0 => self.responses.extend_from_slice(b"\x1b[?62;22c"),
            // XTWINOPS size reports: image tools (chafa, timg) use them when TIOCGWINSZ has no pixels.
            't' => {
                let (cw, ch) = self.cell_px;
                let reply = match args.next().unwrap_or(0) {
                    14 => format!("\x1b[4;{};{}t", (rows as f32 * ch) as u32, (cols as f32 * cw) as u32),
                    16 => format!("\x1b[6;{};{}t", ch as u32, cw as u32),
                    18 => format!("\x1b[8;{rows};{cols}t"),
                    _ => String::new(),
                };
                self.responses.extend_from_slice(reply.as_bytes());
            }
            'm' => {
                // Full params, not just the first value, so colon sub-params (4:3, 58:2::r:g:b) survive.
                let params: Vec<&[u16]> = params.iter().collect();
                self.handle_sgr(&params);
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn hook(&mut self, _params: &consts::Params, _intermediates: &[u8], _ignore: bool, _action: char) {}
    fn put(&mut self, _byte: u8) {}
    fn unhook(&mut self) {}
    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        match params {
            [b"0" | b"2", rest @ ..] if !rest.is_empty() => {
                // Titles may contain ';', which vte splits into separate params.
                self.title = Some(String::from_utf8_lossy(&rest.join(&b';')).into_owned());
            }
            [b"7", rest @ ..] if !rest.is_empty() => {
                let url = String::from_utf8_lossy(&rest.join(&b';')).into_owned();
                // file://host/path -> /path
                if let Some(path) = url.strip_prefix("file://").and_then(|r| r.find('/').map(|i| &r[i..])) {
                    self.cwd = Some(percent_decode(path));
                }
            }
            // OSC 8 ; params ; URI — an empty URI closes the link.
            [b"8", _params, uri @ ..] => {
                let uri = String::from_utf8_lossy(&uri.join(&b';')).into_owned();
                self.pen.link = if uri.is_empty() {
                    0
                } else if let Some(&id) = self.link_ids.get(&uri) {
                    id
                } else {
                    self.links.push(uri.clone());
                    let id = self.links.len() as u32;
                    self.link_ids.insert(uri, id);
                    id
                };
            }
            // OSC 52 ; targets ; base64 — write-only: answering "?" would let any program
            // (or a file you cat) read your clipboard.
            [b"52", targets, data] if *data != b"?" => {
                if let Some(text) = base64_decode(data).and_then(|b| String::from_utf8(b).ok()) {
                    let primary = !targets.is_empty() && targets.iter().all(|&t| t == b'p' || t == b's');
                    self.clipboard_writes.push((primary, text));
                }
            }
            // Our integration sends the command line here (same id VS Code uses).
            [b"633", b"E", rest @ ..] => {
                if let Some(meta) = self.commands.get_mut(&self.cmd_id) {
                    meta.command = String::from_utf8_lossy(&rest.join(&b';')).trim().to_string();
                }
            }
            [b"133", kind, rest @ ..] => {
                match *kind {
                    b"A" => {
                        // A prompt opens a new block. Old metadata is pruned; rows that outlive it just lose their badge.
                        self.shell_state = ShellState::Prompt;
                        self.cmd_id += 1;
                        let id = self.cmd_id;
                        self.commands.retain(|&k, _| k + 5000 > id);
                        self.commands.insert(id, CommandMeta::default());
                    }
                    b"B" => self.shell_state = ShellState::Input,
                    b"C" => {
                        self.shell_state = ShellState::Executing;
                        if let Some(meta) = self.commands.get_mut(&self.cmd_id) {
                            meta.started = Some(Instant::now());
                        }
                    }
                    b"D" => {
                        let code = rest
                            .first()
                            .and_then(|c| std::str::from_utf8(c).ok()?.parse().ok())
                            .unwrap_or(0);
                        self.shell_state = ShellState::Finished(code);
                        // D also fires on the very first prompt; only report commands that ran.
                        if let Some(meta) = self.commands.get_mut(&self.cmd_id).filter(|m| m.started.is_some() && m.exit.is_none()) {
                            meta.exit = Some(code);
                            meta.duration = meta.started.map(|s| s.elapsed());
                            self.finished = Some(self.cmd_id);
                        }
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if intermediates == b"(" {
            self.dec_graphics = byte == b'0';
            return;
        }
        // ESC # 8, ESC ) 0, ... are charset/DEC sequences, not the single-byte commands below.
        if !intermediates.is_empty() {
            return;
        }
        self.pending_wrap = false;
        self.dirty = true;
        match byte {
            b'7' => {
                let (x, y) = (self.screen().cursor_x, self.screen().cursor_y);
                self.saved_cursor_x = x;
                self.saved_cursor_y = y;
            }
            b'8' => {
                let x = self.saved_cursor_x.min(self.cols.saturating_sub(1));
                let y = self.saved_cursor_y.min(self.rows.saturating_sub(1));
                let screen = self.screen_mut();
                screen.cursor_x = x;
                screen.cursor_y = y;
            }
            b'c' => {
                self.reset_pen();
                self.pen.link = 0;
                self.kitty_keys = [Vec::new(), Vec::new()];
                self.hide_cursor = false;
                self.use_alt_screen = false;
                self.app_cursor = false;
                self.mouse_mode = 0;
                self.mouse_sgr = false;
                self.primary = Grid::new(self.cols, self.rows, self.default_fg, self.default_bg);
                self.alt = Grid::new(self.cols, self.rows, self.default_fg, self.default_bg);
                self.gfx = Graphics::default();
                self.autowrap = true;
                self.dec_graphics = false;
                self.synced = None;
            }
            b'D' => self.linefeed(),
            b'E' => {
                self.screen_mut().cursor_x = 0;
                self.linefeed();
            }
            b'M' => {
                let def_fg = self.default_fg;
                let fill_bg = self.current_bg;
                let screen = self.screen_mut();
                if screen.cursor_y > screen.scroll_top {
                    screen.cursor_y -= 1;
                } else {
                    screen.scroll_down(def_fg, fill_bg);
                }
            }
            _ => {}
        }
    }
}

mod consts {
    pub use vte::Params;
}

/// Standard base64 (padding optional); None on any invalid byte.
/// DEC special graphics (VT100 line drawing) for `ESC ( 0`; other chars pass through.
fn dec_special(c: char) -> char {
    const MAP: &[char; 32] = &[
        '\u{a0}', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼',
        '⎺', '⎻', '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    match c {
        '_'..='~' => MAP[c as usize - '_' as usize],
        _ => c,
    }
}

pub(super) fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(input.len() * 3 / 4), 0u32, 0);
    for &c in input.iter().filter(|&&c| c != b'=') {
        acc = (acc << 6) | val(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(t: &mut Terminal, s: &str) {
        let mut p = vte::Parser::new();
        for b in s.bytes() {
            p.advance(t, b);
        }
    }

    fn term() -> Terminal {
        Terminal::new(10, 4, [255; 3], [0; 3])
    }

    #[test]
    fn private_csi_is_not_sgr_and_cursor_style_works() {
        let mut t = term();
        feed(&mut t, "\x1b[>4;2m\x1b[31mX");
        assert_eq!(t.get_cell(0, 0).fg, [205, 49, 49]);
        feed(&mut t, "\x1b[5 q");
        assert!(t.cursor_style == CursorStyle::Bar);
    }

    #[test]
    fn mouse_modes_toggle() {
        let mut t = term();
        feed(&mut t, "\x1b[?1002h\x1b[?1006h");
        assert_eq!((t.mouse_mode, t.mouse_sgr), (1002, true));
        feed(&mut t, "\x1b[?1002l");
        assert_eq!(t.mouse_mode, 0);
    }

    #[test]
    fn dsr_reports_cursor() {
        let mut t = term();
        feed(&mut t, "ab\x1b[6n");
        assert_eq!(t.responses, b"\x1b[1;3R");
    }

    #[test]
    fn inverted_scroll_region_ignored() {
        let mut t = term();
        feed(&mut t, "\x1b[3;2r");
        assert_eq!((t.primary.scroll_top, t.primary.scroll_bot), (0, 3));
    }

    #[test]
    fn wrapped_selection_joins_lines() {
        let mut t = term();
        feed(&mut t, "0123456789abc\r\nxy");
        t.selection = Some(((2, 1), (0, 0)));
        assert_eq!(t.selection_text(), "0123456789abc\nxy");
    }

    #[test]
    fn word_at_takes_whole_path() {
        let mut t = term();
        feed(&mut t, "ls /a/b.rs x");
        assert_eq!(t.word_at(0, 5), Some((3, 10)));
        assert_eq!(t.word_at(0, 2), None);
    }

    #[test]
    fn search_finds_and_steps() {
        let mut t = term();
        feed(&mut t, "Foo foo\r\nbar");
        t.search = Some(Search { query: "FOO".into(), ..Search::default() });
        t.search_refresh();
        let s = t.search.as_ref().unwrap();
        assert_eq!((s.matches.clone(), s.current), (vec![(0, 0, 3), (0, 4, 7)], 1));
        t.search_step(1);
        assert_eq!(t.search_hits(0).collect::<Vec<_>>(), vec![(0, 3, true), (4, 7, false)]);
        assert_eq!(t.search_focus(), Some(0));
    }

    #[test]
    fn recycled_rows_come_back_blank() {
        let mut t = term();
        t.primary.max_scrollback = 1;
        feed(&mut t, "abcdefghij\r\n\x1b[3Cxy\r\n\r\n\r\n\r\n");
        assert!((0..4).all(|y| t.row(y).cells.iter().all(|c| c.c == ' ')));
        // BCE: a colored fill must reach every column, not just the previously used ones.
        feed(&mut t, "\x1b[41m\r\n\r\n");
        assert_eq!(t.row(3).cells[9].bg, basic_color(41));
    }

    #[test]
    fn fold_and_filter_hide_rows() {
        let mut t = term();
        let block = "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07";
        feed(&mut t, &format!("{block}a1\r\nb2\r\na3\r\nb4\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ "));
        let id = t.block_at(0).unwrap_or_else(|| t.block_at(1).unwrap());
        t.toggle_fold(id);
        let placeholder = (0..4).find(|&y| t.folded_at(y).is_some()).unwrap();
        assert_eq!(t.folded_at(placeholder), Some((id, 4)));
        assert_eq!(t.cursor_row(), placeholder + 1);
        assert!(t.is_cursor(2, placeholder + 1));
        t.toggle_fold(id);
        t.search = Some(Search { query: "a".into(), filter: Some(id), ..Search::default() });
        t.search_refresh();
        let shown: Vec<String> = (0..4).map(|y| t.row(y).cells.iter().map(|c| c.c).collect::<String>().trim().to_string()).collect();
        assert_eq!(shown, ["$ ls", "a1", "a3", "$"]);
    }

    #[test]
    fn sgr_attrs_osc8_osc52() {
        let mut t = term();
        feed(&mut t, "\x1b[3;4:3;58:2::1:2:3mA\x1b[0;9mB\x1b]8;;http://x.io\x07L\x1b[0mM\x1b]8;;\x07N");
        let c = |x| *t.get_cell(x, 0);
        assert_eq!((c(0).attrs & ITALIC, c(0).underline(), c(0).ul), (ITALIC, 3, [1, 2, 3]));
        assert_eq!((c(1).attrs & STRIKE, c(1).underline()), (STRIKE, 0));
        assert_eq!((c(2).link, c(3).link, c(4).link), (1, 1, 0));
        assert_eq!(t.url_at(0, 3).as_deref(), Some("http://x.io"));
        feed(&mut t, "\x1b]52;c;aG9sYQ==\x07\x1b]52;c;?\x07");
        assert_eq!(t.clipboard_writes, vec![(false, "hola".to_string())]);
        feed(&mut t, "\x1b[>1u\x1b[?u");
        assert_eq!((t.kitty_flags(), t.responses.as_slice()), (1, &b"\x1b[?1u"[..]));
        feed(&mut t, "\x1b[<u");
        assert_eq!(t.kitty_flags(), 0);
    }

    #[test]
    fn hints_find_urls_hashes_paths() {
        let mut t = Terminal::new(60, 2, [255; 3], [0; 3]);
        t.cwd = Some(env!("CARGO_MANIFEST_DIR").to_string());
        feed(&mut t, "(https://a.io/x). 5116be9 src/main.rs:3:1 nope/zz");
        let h: Vec<(usize, usize, HintKind)> = t.hint_targets().iter().map(|h| (h.1, h.2, h.4)).collect();
        assert_eq!(h, vec![(1, 15, HintKind::Url), (18, 25, HintKind::Hash), (26, 41, HintKind::Path)]);
    }

    #[test]
    fn failed_command_marks_output() {
        let mut t = term();
        feed(&mut t, "\x1b]133;A\x07$ \x1b]133;B\x07ls x\r\n\x1b]133;C\x07\x1b]633;E;ls x\x07err\r\n\x1b]133;D;2\x07\x1b]133;A\x07$ ");
        let id = t.block_at(1).unwrap();
        assert_eq!(t.row(0).semantic_type, SemanticType::Input);
        assert_eq!(t.block_at(0), Some(id));
        assert_ne!(t.block_at(2), Some(id));
        let meta = &t.commands[&id];
        assert_eq!((meta.exit, meta.command.as_str()), (Some(2), "ls x"));
        assert_eq!(t.block_output(id), "err");
        assert_eq!(t.finished, Some(id));
        t.select_block(-1);
        assert_eq!(t.selected_block, Some(id));
    }

    #[test]
    fn url_and_cwd() {
        let mut t = Terminal::new(40, 3, [255; 3], [0; 3]);
        feed(&mut t, "see (https://x.org/a?b=1). ok\x1b]7;file://host/home/me/my%20dir\x07");
        assert_eq!(t.url_at(0, 10).as_deref(), Some("https://x.org/a?b=1"));
        assert_eq!(t.url_at(0, 2), None);
        assert_eq!(t.cwd.as_deref(), Some("/home/me/my dir"));
    }

    fn line(t: &Terminal, y: usize) -> String {
        t.row(y).cells.iter().map(|c| c.c).collect()
    }

    #[test]
    fn insert_delete_lines_move_whole_rows() {
        let mut t = term();
        // Row 1 soft-wraps into row 2; deleting row 0 must carry that flag up with the text.
        feed(&mut t, "top\r\n0123456789ab\x1b[H\x1b[M");
        assert!(line(&t, 0).starts_with("0123456789") && t.row(0).is_wrapped && !t.row(1).is_wrapped);
        feed(&mut t, "\x1b[2L");
        assert!(line(&t, 2).starts_with("0123456789") && t.row(2).is_wrapped && line(&t, 0).trim().is_empty());
        // SU far past the screen height only clears it; history doesn't fill with blanks.
        let before = t.primary.scrollback.len();
        feed(&mut t, "\x1b[60000S");
        assert_eq!(t.primary.scrollback.len(), before + 4);
    }

    #[test]
    fn scroll_past_top_is_kept_as_overscroll() {
        let mut t = term();
        let text = "x\r\n".repeat(t.rows + 3);
        feed(&mut t, &text);
        // rows + 3 line feeds push 4 lines into scrollback (the cursor ends on a fresh line).
        t.scroll(5);
        assert_eq!((t.scroll_offset(), t.overscroll), (4, 1));
        // Scrolling down gives back the overscroll before moving the offset.
        t.scroll(-3);
        assert_eq!((t.scroll_offset(), t.overscroll), (2, 0));
        t.scroll(4);
        t.snap_to_bottom();
        assert_eq!((t.scroll_offset(), t.overscroll), (0, 0));
    }

    #[test]
    fn synchronized_output_and_decrqm() {
        let mut t = term();
        feed(&mut t, "\x1b[?2026$p\x1b[?2026h\x1b[?2026$p");
        assert!(t.synced.is_some());
        feed(&mut t, "\x1b[?2026l\x1b[?9999$p");
        assert!(t.synced.is_none());
        assert_eq!(String::from_utf8_lossy(&t.responses), "\x1b[?2026;2$y\x1b[?2026;1$y\x1b[?9999;0$y");
    }

    #[test]
    fn ncurses_charset_rep_and_autowrap() {
        let mut t = term();
        // smacs, "lqk" = top box edge, then rmacs, REP of "x" 3 more times.
        feed(&mut t, "\x1b(0lqk\x1b(Bq\x1b[3b");
        assert!(line(&t, 0).starts_with("┌─┐qqqq "), "{}", line(&t, 0));
        // REP keeps repeating the char as printed, even after the charset changed.
        let mut t = term();
        feed(&mut t, "\x1b(0q\x1b(B\x1b[2b");
        assert!(line(&t, 0).starts_with("───"));
        // DECAWM off: printing at the edge overwrites the last column instead of wrapping.
        let mut t = term();
        feed(&mut t, "\x1b[?7l0123456789XY\x1b[?7h");
        assert_eq!(line(&t, 0), "012345678Y");
        assert_eq!(t.screen().cursor_y, 0);
        // SCOSC/SCORC and back-tab.
        feed(&mut t, "\x1b[2;5H\x1b[s\x1b[H\x1b[u");
        assert_eq!((t.screen().cursor_x, t.screen().cursor_y), (4, 1));
        feed(&mut t, "\x1b[1;10H\x1b[Z");
        assert_eq!(t.screen().cursor_x, 8);
    }
}
