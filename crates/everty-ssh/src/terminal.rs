use everty_ui::Color;
use std::collections::VecDeque;
use vte::{Params, Parser, Perform};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub underline: bool,
}

pub const DEFAULT_TERM_FG: Color = Color::rgba(226, 232, 240, 255);
pub const DEFAULT_TERM_BG: Color = Color::rgba(8, 13, 25, 255);

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: DEFAULT_TERM_FG,
            bg: DEFAULT_TERM_BG,
            bold: false,
            underline: false,
        }
    }
}

pub struct TerminalScreen {
    pub cols: usize,
    pub rows: usize,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    pub application_cursor_keys: bool,
    pub wrap_next: bool,
    pending_command: Option<String>,
    pending_history_id: Option<String>,
    last_history_id: Option<String>,
    executed_commands: Vec<String>,
    saved_cursor: (usize, usize),

    current_fg: Color,
    current_bg: Color,
    default_fg: Color,
    default_bg: Color,
    bold: bool,
    underline: bool,

    screen: Vec<Vec<Cell>>,
    pub is_alt_screen: bool,
    primary_screen: Vec<Vec<Cell>>,
    alt_screen: Vec<Vec<Cell>>,
    primary_cursor: (usize, usize),
    primary_saved_cursor: (usize, usize),
    alt_cursor: (usize, usize),
    alt_saved_cursor: (usize, usize),
    pub scroll_top: usize,
    pub scroll_bottom: usize,
    pub pending_responses: Vec<Vec<u8>>,

    scrollback: VecDeque<Vec<Cell>>,
    max_scrollback: usize,
    pub scroll_offset: usize, // 0 = at bottom (active screen)
}

impl TerminalScreen {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let default_fg = DEFAULT_TERM_FG;
        let default_bg = DEFAULT_TERM_BG;
        let primary_screen = vec![vec![Cell::default(); cols]; rows];
        let alt_screen = vec![vec![Cell::default(); cols]; rows];
        let screen = primary_screen.clone();

        Self {
            cols,
            rows,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: true,
            bracketed_paste: false,
            application_cursor_keys: false,
            wrap_next: false,
            pending_command: None,
            pending_history_id: None,
            last_history_id: None,
            executed_commands: Vec::new(),
            saved_cursor: (0, 0),
            current_fg: default_fg,
            current_bg: default_bg,
            default_fg,
            default_bg,
            bold: false,
            underline: false,
            screen,
            is_alt_screen: false,
            primary_screen,
            alt_screen,
            primary_cursor: (0, 0),
            primary_saved_cursor: (0, 0),
            alt_cursor: (0, 0),
            alt_saved_cursor: (0, 0),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            pending_responses: Vec::new(),
            scrollback: VecDeque::with_capacity(max_scrollback),
            max_scrollback,
            scroll_offset: 0,
        }
    }

    pub fn enter_alt_screen(&mut self, clear: bool) {
        if !self.is_alt_screen {
            self.primary_screen = std::mem::replace(&mut self.screen, self.alt_screen.clone());
            self.primary_cursor = (self.cursor_x, self.cursor_y);
            self.primary_saved_cursor = (self.cursor_x, self.cursor_y);
            self.saved_cursor = (self.cursor_x, self.cursor_y);
            self.is_alt_screen = true;

            for row in &mut self.screen {
                row.resize(
                    self.cols,
                    Cell {
                        ch: ' ',
                        fg: self.default_fg,
                        bg: self.default_bg,
                        bold: false,
                        underline: false,
                    },
                );
            }
            while self.screen.len() < self.rows {
                self.screen.push(vec![
                    Cell {
                        ch: ' ',
                        fg: self.default_fg,
                        bg: self.default_bg,
                        bold: false,
                        underline: false,
                    };
                    self.cols
                ]);
            }
            if self.screen.len() > self.rows {
                self.screen.truncate(self.rows);
            }

            if clear {
                for row in &mut self.screen {
                    for cell in row.iter_mut() {
                        *cell = Cell::default();
                    }
                }
                self.cursor_x = 0;
                self.cursor_y = 0;
                self.saved_cursor = (0, 0);
            } else {
                self.cursor_x = self.alt_cursor.0.min(self.cols.saturating_sub(1));
                self.cursor_y = self.alt_cursor.1.min(self.rows.saturating_sub(1));
                self.saved_cursor = self.alt_saved_cursor;
            }
            self.scroll_top = 0;
            self.scroll_bottom = self.rows.saturating_sub(1);
            self.wrap_next = false;
        } else if clear {
            for row in &mut self.screen {
                for cell in row.iter_mut() {
                    *cell = Cell::default();
                }
            }
            self.cursor_x = 0;
            self.cursor_y = 0;
            self.saved_cursor = (0, 0);
            self.wrap_next = false;
        }
    }

    pub fn exit_alt_screen(&mut self, restore_cursor: bool) {
        if self.is_alt_screen {
            self.alt_screen = std::mem::replace(&mut self.screen, self.primary_screen.clone());
            self.alt_cursor = (self.cursor_x, self.cursor_y);
            self.alt_saved_cursor = self.saved_cursor;
            self.is_alt_screen = false;

            // Ensure restored active screen has rows at least `self.cols` wide
            for row in &mut self.screen {
                if self.cols > row.len() {
                    row.resize(
                        self.cols,
                        Cell {
                            ch: ' ',
                            fg: self.default_fg,
                            bg: self.default_bg,
                            bold: false,
                            underline: false,
                        },
                    );
                }
            }
            while self.screen.len() < self.rows {
                self.screen.push(vec![
                    Cell {
                        ch: ' ',
                        fg: self.default_fg,
                        bg: self.default_bg,
                        bold: false,
                        underline: false,
                    };
                    self.cols
                ]);
            }
            if self.screen.len() > self.rows {
                self.screen.truncate(self.rows);
            }

            if restore_cursor {
                self.cursor_x = self.primary_saved_cursor.0.min(self.cols.saturating_sub(1));
                self.cursor_y = self.primary_saved_cursor.1.min(self.rows.saturating_sub(1));
                self.saved_cursor = self.primary_saved_cursor;
            } else {
                self.cursor_x = self.primary_cursor.0.min(self.cols.saturating_sub(1));
                self.cursor_y = self.primary_cursor.1.min(self.rows.saturating_sub(1));
                self.saved_cursor = self.primary_saved_cursor;
            }
            self.scroll_top = 0;
            self.scroll_bottom = self.rows.saturating_sub(1);
            self.wrap_next = false;
            self.application_cursor_keys = false;
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if cols == 0 || rows == 0 {
            return;
        }
        let old_rows = self.rows;
        self.cols = cols;
        self.rows = rows;
        self.scroll_top = 0;
        self.scroll_bottom = rows.saturating_sub(1);

        let is_alt = self.is_alt_screen;
        let default_fg = self.default_fg;
        let default_bg = self.default_bg;

        // 1. Primary Screen & Scrollback:
        // Always protect the persistent primary buffer from destructive truncation,
        // and exchange rows with scrollback whether active or in background.
        let primary = if is_alt {
            &mut self.primary_screen
        } else {
            &mut self.screen
        };

        // Horizontal: Expand rows if wider; NEVER truncate existing cells when shrinking!
        for row in primary.iter_mut() {
            if cols > row.len() {
                row.resize(
                    cols,
                    Cell {
                        ch: ' ',
                        fg: default_fg,
                        bg: default_bg,
                        bold: false,
                        underline: false,
                    },
                );
            }
        }

        // Vertical adjustment for primary screen using scrollback:
        if rows < old_rows {
            // Height decreased: move top rows into scrollback so bottom active lines/prompt stay in view
            let cursor_y = if is_alt {
                self.primary_cursor.1
            } else {
                self.cursor_y
            };
            let last_used = primary
                .iter()
                .rposition(|row| row.iter().any(|c| c.ch != ' ' || c.bg != default_bg))
                .unwrap_or(0);
            let bottom_active = last_used.max(cursor_y);
            if bottom_active >= rows {
                let overflow = (bottom_active + 1 - rows).min(primary.len());
                for _ in 0..overflow {
                    let top_row = primary.remove(0);
                    if self.scrollback.len() >= self.max_scrollback {
                        self.scrollback.pop_front();
                    }
                    self.scrollback.push_back(top_row);
                }
                if is_alt {
                    self.primary_cursor.1 = self.primary_cursor.1.saturating_sub(overflow);
                    self.primary_saved_cursor.1 =
                        self.primary_saved_cursor.1.saturating_sub(overflow);
                } else {
                    self.cursor_y = self.cursor_y.saturating_sub(overflow);
                }
            }
        } else if rows > old_rows && (is_alt || self.scroll_offset == 0) {
            // Height increased: pull lines from scrollback to top of screen so prompt stays anchored
            let diff = rows - old_rows;
            let pull_count = diff.min(self.scrollback.len());
            for _ in 0..pull_count {
                if let Some(mut row) = self.scrollback.pop_back() {
                    if cols > row.len() {
                        row.resize(
                            cols,
                            Cell {
                                ch: ' ',
                                fg: default_fg,
                                bg: default_bg,
                                bold: false,
                                underline: false,
                            },
                        );
                    }
                    primary.insert(0, row);
                }
            }
            if is_alt {
                self.primary_cursor.1 =
                    (self.primary_cursor.1 + pull_count).min(rows.saturating_sub(1));
                self.primary_saved_cursor.1 =
                    (self.primary_saved_cursor.1 + pull_count).min(rows.saturating_sub(1));
            } else {
                self.cursor_y = (self.cursor_y + pull_count).min(rows.saturating_sub(1));
            }
        }

        // Ensure primary screen has exactly `rows` rows
        while primary.len() < rows {
            primary.push(vec![
                Cell {
                    ch: ' ',
                    fg: default_fg,
                    bg: default_bg,
                    bold: false,
                    underline: false,
                };
                cols
            ]);
        }
        if primary.len() > rows {
            primary.truncate(rows);
        }

        // Clamp primary cursor coordinates
        if is_alt {
            self.primary_cursor.0 = self.primary_cursor.0.min(cols.saturating_sub(1));
            self.primary_cursor.1 = self.primary_cursor.1.min(rows.saturating_sub(1));
            self.primary_saved_cursor.0 = self.primary_saved_cursor.0.min(cols.saturating_sub(1));
            self.primary_saved_cursor.1 = self.primary_saved_cursor.1.min(rows.saturating_sub(1));
        }

        // 2. Alt Screen Buffer (htop, mc, nano):
        // Alt screen has no scrollback; it is a direct grid that gets redrawn by the TUI on SIGWINCH.
        let alt = if is_alt {
            &mut self.screen
        } else {
            &mut self.alt_screen
        };

        for row in alt.iter_mut() {
            row.resize(
                cols,
                Cell {
                    ch: ' ',
                    fg: default_fg,
                    bg: default_bg,
                    bold: false,
                    underline: false,
                },
            );
        }
        while alt.len() < rows {
            alt.push(vec![
                Cell {
                    ch: ' ',
                    fg: default_fg,
                    bg: default_bg,
                    bold: false,
                    underline: false,
                };
                cols
            ]);
        }
        if alt.len() > rows {
            alt.truncate(rows);
        }

        // Clamp active screen cursor
        self.cursor_x = self.cursor_x.min(cols.saturating_sub(1));
        self.cursor_y = self.cursor_y.min(rows.saturating_sub(1));
        self.wrap_next = false;
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.is_alt_screen {
            return;
        }
        let max = self.scrollback.len();
        self.scroll_offset = (self.scroll_offset + lines).min(max);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        if self.is_alt_screen {
            return;
        }
        if self.scroll_offset >= lines {
            self.scroll_offset -= lines;
        } else {
            self.scroll_offset = 0;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    pub fn get_row(&self, visual_y: usize) -> Option<&[Cell]> {
        if visual_y >= self.rows {
            return None;
        }

        if self.is_alt_screen || self.scroll_offset == 0 {
            self.screen
                .get(visual_y)
                .map(|r| &r[..self.cols.min(r.len())])
        } else {
            let total_scrollback = self.scrollback.len();
            if self.scroll_offset > total_scrollback {
                return None;
            }
            let scrollback_start = total_scrollback - self.scroll_offset;
            let offset = scrollback_start + visual_y;
            if offset < total_scrollback {
                self.scrollback
                    .get(offset)
                    .map(|r| &r[..self.cols.min(r.len())])
            } else {
                let screen_idx = offset - total_scrollback;
                self.screen
                    .get(screen_idx)
                    .map(|r| &r[..self.cols.min(r.len())])
            }
        }
    }

    fn linefeed(&mut self) {
        let top = self.scroll_top;
        let bottom = self.scroll_bottom;

        if self.cursor_y == bottom {
            if top < bottom && bottom < self.screen.len() {
                let scrolled_row = self.screen.remove(top);
                if !self.is_alt_screen && top == 0 && bottom == self.rows.saturating_sub(1) {
                    if self.scrollback.len() >= self.max_scrollback {
                        self.scrollback.pop_front();
                    }
                    self.scrollback.push_back(scrolled_row);
                }
                self.screen.insert(
                    bottom,
                    vec![
                        Cell {
                            ch: ' ',
                            fg: self.default_fg,
                            bg: self.default_bg,
                            bold: false,
                            underline: false,
                        };
                        self.cols
                    ],
                );
            }
        } else if self.cursor_y + 1 < self.rows {
            self.cursor_y += 1;
        }
    }

    fn reset_sgr(&mut self) {
        self.current_fg = self.default_fg;
        self.current_bg = self.default_bg;
        self.bold = false;
        self.underline = false;
    }

    pub fn ansi_color(code: u16, bright: bool) -> Color {
        match (code, bright) {
            (0, false) => Color::rgba(0, 0, 0, 255),
            (0, true) => Color::rgba(100, 100, 100, 255),
            (1, false) => Color::rgba(220, 50, 47, 255),
            (1, true) => Color::rgba(255, 100, 95, 255),
            (2, false) => Color::rgba(40, 180, 99, 255),
            (2, true) => Color::rgba(72, 219, 137, 255),
            (3, false) => Color::rgba(212, 172, 13, 255),
            (3, true) => Color::rgba(245, 215, 66, 255),
            (4, false) => Color::rgba(41, 128, 185, 255),
            (4, true) => Color::rgba(93, 173, 226, 255),
            (5, false) => Color::rgba(142, 68, 173, 255),
            (5, true) => Color::rgba(187, 143, 206, 255),
            (6, false) => Color::rgba(22, 160, 133, 255),
            (6, true) => Color::rgba(72, 201, 176, 255),
            (7, false) => Color::rgba(200, 200, 200, 255),
            (7, true) => Color::rgba(255, 255, 255, 255),
            _ => Color::rgba(220, 225, 230, 255),
        }
    }

    pub fn color_from_256(index: u16) -> Color {
        if index < 16 {
            Self::ansi_color(index % 8, index >= 8)
        } else if index < 232 {
            let idx = index - 16;
            let r = (idx / 36) * 51;
            let g = ((idx % 36) / 6) * 51;
            let b = (idx % 6) * 51;
            Color::rgba(r as u8, g as u8, b as u8, 255)
        } else {
            let gray = (index - 232) * 10 + 8;
            Color::rgba(gray as u8, gray as u8, gray as u8, 255)
        }
    }
}

impl Perform for TerminalScreen {
    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if self.is_alt_screen || params.first() != Some(&b"633".as_slice()) {
            return;
        }
        match params.get(1).copied() {
            Some(b"E") => {
                self.pending_history_id = params
                    .get(3)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .filter(|id| id.starts_with("everty-history:") && id.len() <= 128)
                    .map(str::to_owned);
                self.pending_command = if self.pending_history_id.is_some()
                    && self.pending_history_id == self.last_history_id
                {
                    None
                } else {
                    params.get(2).and_then(|bytes| decode_shell_command(bytes))
                };
            }
            Some(b"C") => {
                if let Some(command) = self.pending_command.take() {
                    self.last_history_id = self.pending_history_id.take();
                    if self.executed_commands.len() < 64 {
                        self.executed_commands.push(command);
                    }
                }
            }
            Some(b"A") => {
                self.pending_command = None;
                self.pending_history_id = None;
            }
            Some(b"P") => {
                if let Some(id) = params
                    .get(2)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|value| value.strip_prefix("EvertyHistoryId="))
                {
                    if id.starts_with("everty-history:") && id.len() <= 128 {
                        self.last_history_id = Some(id.into());
                    }
                }
            }
            _ => {}
        }
    }

    fn print(&mut self, c: char) {
        if self.wrap_next {
            self.cursor_x = 0;
            self.linefeed();
            self.wrap_next = false;
        }

        let x = self.cursor_x;
        let y = self.cursor_y;

        if y < self.screen.len() && x < self.cols {
            if let Some(row) = self.screen.get_mut(y) {
                if row.len() < self.cols {
                    row.resize(
                        self.cols,
                        Cell {
                            ch: ' ',
                            fg: self.default_fg,
                            bg: self.default_bg,
                            bold: false,
                            underline: false,
                        },
                    );
                }
                if x < row.len() {
                    row[x] = Cell {
                        ch: c,
                        fg: self.current_fg,
                        bg: self.current_bg,
                        bold: self.bold,
                        underline: self.underline,
                    };
                    if self.cursor_x + 1 >= self.cols {
                        self.wrap_next = true;
                    } else {
                        self.cursor_x += 1;
                    }
                }
            }
        }
    }

    fn execute(&mut self, byte: u8) {
        self.wrap_next = false;
        match byte {
            b'\n' | 0x0C => {
                self.linefeed();
            }
            b'\r' => {
                self.cursor_x = 0;
            }
            b'\t' => {
                let next_tab = (self.cursor_x / 8 + 1) * 8;
                self.cursor_x = next_tab.min(self.cols.saturating_sub(1));
            }
            0x08 => {
                if self.cursor_x > 0 {
                    self.cursor_x -= 1;
                }
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        // Collect primary sub-parameter safely without indexing panic
        let mut p: Vec<u16> = Vec::new();
        for sub in params.iter() {
            for &val in sub {
                p.push(val);
            }
        }

        let is_private = intermediates.contains(&b'?');

        if is_private {
            match action {
                'h' => {
                    // DEC Private Mode Set
                    for &val in &p {
                        match val {
                            1 => self.application_cursor_keys = true,
                            25 => self.cursor_visible = true,
                            2004 => self.bracketed_paste = true,
                            47 | 1047 => self.enter_alt_screen(false),
                            1048 => self.saved_cursor = (self.cursor_x, self.cursor_y),
                            1049 => self.enter_alt_screen(true),
                            _ => {}
                        }
                    }
                    return;
                }
                'l' => {
                    // DEC Private Mode Reset
                    for &val in &p {
                        match val {
                            1 => self.application_cursor_keys = false,
                            25 => self.cursor_visible = false,
                            2004 => self.bracketed_paste = false,
                            47 | 1047 => self.exit_alt_screen(false),
                            1048 => {
                                self.cursor_x =
                                    self.saved_cursor.0.min(self.cols.saturating_sub(1));
                                self.cursor_y =
                                    self.saved_cursor.1.min(self.rows.saturating_sub(1));
                            }
                            1049 => self.exit_alt_screen(true),
                            _ => {}
                        }
                    }
                    return;
                }
                _ => {}
            }
        }

        match action {
            'm' => {
                if p.is_empty() {
                    self.reset_sgr();
                    return;
                }
                let mut i = 0;
                while i < p.len() {
                    match p[i] {
                        0 => self.reset_sgr(),
                        1 => self.bold = true,
                        4 => self.underline = true,
                        22 => self.bold = false,
                        24 => self.underline = false,
                        30..=37 => self.current_fg = Self::ansi_color(p[i] - 30, false),
                        39 => self.current_fg = self.default_fg,
                        40..=47 => self.current_bg = Self::ansi_color(p[i] - 40, false),
                        49 => self.current_bg = self.default_bg,
                        90..=97 => self.current_fg = Self::ansi_color(p[i] - 90, true),
                        100..=107 => self.current_bg = Self::ansi_color(p[i] - 100, true),
                        38 => {
                            if i + 2 < p.len() && p[i + 1] == 5 {
                                self.current_fg = Self::color_from_256(p[i + 2]);
                                i += 2;
                            } else if i + 4 < p.len() && p[i + 1] == 2 {
                                self.current_fg = Color::rgba(
                                    p[i + 2] as u8,
                                    p[i + 3] as u8,
                                    p[i + 4] as u8,
                                    255,
                                );
                                i += 4;
                            }
                        }
                        48 => {
                            if i + 2 < p.len() && p[i + 1] == 5 {
                                self.current_bg = Self::color_from_256(p[i + 2]);
                                i += 2;
                            } else if i + 4 < p.len() && p[i + 1] == 2 {
                                self.current_bg = Color::rgba(
                                    p[i + 2] as u8,
                                    p[i + 3] as u8,
                                    p[i + 4] as u8,
                                    255,
                                );
                                i += 4;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
            'A' => {
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                self.cursor_y = self.cursor_y.saturating_sub(n);
            }
            'B' => {
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                self.cursor_y = (self.cursor_y + n).min(self.rows.saturating_sub(1));
            }
            'C' => {
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                self.cursor_x = (self.cursor_x + n).min(self.cols.saturating_sub(1));
            }
            'D' => {
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                self.cursor_x = self.cursor_x.saturating_sub(n);
            }
            'G' => {
                // CHA: Cursor Horizontal Absolute
                self.wrap_next = false;
                let col = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                self.cursor_x = col.min(self.cols.saturating_sub(1));
            }
            'd' => {
                // VPA: Vertical Position Absolute
                self.wrap_next = false;
                let row = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                self.cursor_y = row.min(self.rows.saturating_sub(1));
            }
            'H' | 'f' => {
                self.wrap_next = false;
                let r = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                let c = p.get(1).copied().unwrap_or(1).max(1) as usize - 1;
                self.cursor_y = r.min(self.rows.saturating_sub(1));
                self.cursor_x = c.min(self.cols.saturating_sub(1));
            }
            'J' => {
                self.wrap_next = false;
                let mode = p.first().copied().unwrap_or(0);
                match mode {
                    0 => {
                        let cur_y = self.cursor_y;
                        let cur_x = self.cursor_x;
                        if cur_y < self.screen.len() {
                            for x in cur_x..self.cols {
                                if x < self.screen[cur_y].len() {
                                    self.screen[cur_y][x] = Cell::default();
                                }
                            }
                        }
                        for y in (cur_y + 1)..self.rows {
                            if y < self.screen.len() {
                                for x in 0..self.cols {
                                    if x < self.screen[y].len() {
                                        self.screen[y][x] = Cell::default();
                                    }
                                }
                            }
                        }
                    }
                    1 => {
                        let cur_y = self.cursor_y;
                        let cur_x = self.cursor_x;
                        for y in 0..cur_y {
                            if y < self.screen.len() {
                                for x in 0..self.cols {
                                    if x < self.screen[y].len() {
                                        self.screen[y][x] = Cell::default();
                                    }
                                }
                            }
                        }
                        if cur_y < self.screen.len() {
                            for x in 0..=cur_x.min(self.cols.saturating_sub(1)) {
                                if x < self.screen[cur_y].len() {
                                    self.screen[cur_y][x] = Cell::default();
                                }
                            }
                        }
                    }
                    2 => {
                        for row in &mut self.screen {
                            for cell in row.iter_mut() {
                                *cell = Cell::default();
                            }
                        }
                    }
                    3 => {
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                    }
                    _ => {}
                }
            }
            'K' => {
                self.wrap_next = false;
                let mode = p.first().copied().unwrap_or(0);
                let cur_y = self.cursor_y;
                let cur_x = self.cursor_x;
                if cur_y < self.screen.len() {
                    match mode {
                        0 => {
                            let end = self.cols.max(self.screen[cur_y].len());
                            for x in cur_x..end {
                                if x < self.screen[cur_y].len() {
                                    self.screen[cur_y][x] = Cell::default();
                                }
                            }
                        }
                        1 => {
                            for x in 0..=cur_x.min(self.cols.saturating_sub(1)) {
                                if x < self.screen[cur_y].len() {
                                    self.screen[cur_y][x] = Cell::default();
                                }
                            }
                        }
                        2 => {
                            for cell in self.screen[cur_y].iter_mut() {
                                *cell = Cell::default();
                            }
                        }
                        _ => {}
                    }
                }
            }
            'X' => {
                // ECH: Erase Character
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let cur_y = self.cursor_y;
                let cur_x = self.cursor_x;
                if cur_y < self.screen.len() {
                    let end = (cur_x + n).min(self.cols);
                    for x in cur_x..end {
                        if x < self.screen[cur_y].len() {
                            self.screen[cur_y][x] = Cell::default();
                        }
                    }
                }
            }
            'P' => {
                // DCH: Delete Character
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let cur_y = self.cursor_y;
                let cur_x = self.cursor_x;
                if cur_y < self.screen.len() && cur_x < self.cols {
                    let row = &mut self.screen[cur_y];
                    let n = n.min(self.cols.saturating_sub(cur_x));
                    for x in cur_x..(self.cols - n) {
                        row[x] = row[x + n];
                    }
                    for x in (self.cols - n)..self.cols {
                        row[x] = Cell::default();
                    }
                }
            }
            '@' => {
                // ICH: Insert Character
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let cur_y = self.cursor_y;
                let cur_x = self.cursor_x;
                if cur_y < self.screen.len() && cur_x < self.cols {
                    let row = &mut self.screen[cur_y];
                    let n = n.min(self.cols.saturating_sub(cur_x));
                    for x in (cur_x + n..self.cols).rev() {
                        row[x] = row[x - n];
                    }
                    for x in cur_x..(cur_x + n) {
                        row[x] = Cell::default();
                    }
                }
            }
            'M' => {
                // DL: Delete Line
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let cur_y = self.cursor_y;
                let top = self.scroll_top;
                let bottom = self.scroll_bottom;
                if cur_y >= top && cur_y <= bottom && bottom < self.screen.len() {
                    let n = n.min(bottom - cur_y + 1);
                    for _ in 0..n {
                        self.screen.remove(cur_y);
                        self.screen.insert(
                            bottom,
                            vec![
                                Cell {
                                    ch: ' ',
                                    fg: self.default_fg,
                                    bg: self.default_bg,
                                    bold: false,
                                    underline: false,
                                };
                                self.cols
                            ],
                        );
                    }
                }
            }
            'L' => {
                // IL: Insert Line
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let cur_y = self.cursor_y;
                let top = self.scroll_top;
                let bottom = self.scroll_bottom;
                if cur_y >= top && cur_y <= bottom && bottom < self.screen.len() {
                    let n = n.min(bottom - cur_y + 1);
                    for _ in 0..n {
                        self.screen.remove(bottom);
                        self.screen.insert(
                            cur_y,
                            vec![
                                Cell {
                                    ch: ' ',
                                    fg: self.default_fg,
                                    bg: self.default_bg,
                                    bold: false,
                                    underline: false,
                                };
                                self.cols
                            ],
                        );
                    }
                }
            }
            'S' => {
                // SU: Scroll Up
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let top = self.scroll_top;
                let bottom = self.scroll_bottom;
                if top < bottom && bottom < self.screen.len() {
                    let n = n.min(bottom - top + 1);
                    for _ in 0..n {
                        let row = self.screen.remove(top);
                        if !self.is_alt_screen && top == 0 && bottom == self.rows.saturating_sub(1)
                        {
                            if self.scrollback.len() >= self.max_scrollback {
                                self.scrollback.pop_front();
                            }
                            self.scrollback.push_back(row);
                        }
                        self.screen.insert(
                            bottom,
                            vec![
                                Cell {
                                    ch: ' ',
                                    fg: self.default_fg,
                                    bg: self.default_bg,
                                    bold: false,
                                    underline: false,
                                };
                                self.cols
                            ],
                        );
                    }
                }
            }
            'T' => {
                // SD: Scroll Down
                self.wrap_next = false;
                let n = p.first().copied().unwrap_or(1).max(1) as usize;
                let top = self.scroll_top;
                let bottom = self.scroll_bottom;
                if top < bottom && bottom < self.screen.len() {
                    let n = n.min(bottom - top + 1);
                    for _ in 0..n {
                        self.screen.remove(bottom);
                        self.screen.insert(
                            top,
                            vec![
                                Cell {
                                    ch: ' ',
                                    fg: self.default_fg,
                                    bg: self.default_bg,
                                    bold: false,
                                    underline: false,
                                };
                                self.cols
                            ],
                        );
                    }
                }
            }
            'r' => {
                // DECSTBM: Set Top and Bottom Margins
                self.wrap_next = false;
                let top = p.first().copied().unwrap_or(1).max(1) as usize - 1;
                let bot = p.get(1).copied().unwrap_or(self.rows as u16).max(1) as usize - 1;
                if top < bot && bot < self.rows {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
                self.cursor_x = 0;
                self.cursor_y = self.scroll_top;
            }
            'n' => {
                // DSR: Device Status Report
                let mode = p.first().copied().unwrap_or(0);
                match mode {
                    5 => {
                        self.pending_responses.push(b"\x1b[0n".to_vec());
                    }
                    6 => {
                        let r = (self.cursor_y + 1).min(self.rows);
                        let c = (self.cursor_x + 1).min(self.cols);
                        let resp = format!("\x1b[{r};{c}R");
                        self.pending_responses.push(resp.into_bytes());
                    }
                    _ => {}
                }
            }
            'c' => {
                // DA: Device Attributes
                if !is_private {
                    self.pending_responses.push(b"\x1b[?6c".to_vec());
                }
            }
            's' => {
                self.saved_cursor = (self.cursor_x, self.cursor_y);
            }
            'u' => {
                self.wrap_next = false;
                self.cursor_x = self.saved_cursor.0.min(self.cols.saturating_sub(1));
                self.cursor_y = self.saved_cursor.1.min(self.rows.saturating_sub(1));
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        self.wrap_next = false;
        match byte {
            b'7' => {
                // DECSC: Save Cursor
                self.saved_cursor = (self.cursor_x, self.cursor_y);
            }
            b'8' => {
                // DECRC: Restore Cursor
                self.cursor_x = self.saved_cursor.0.min(self.cols.saturating_sub(1));
                self.cursor_y = self.saved_cursor.1.min(self.rows.saturating_sub(1));
            }
            b'M' => {
                // RI: Reverse Index
                let top = self.scroll_top;
                let bottom = self.scroll_bottom;
                if self.cursor_y == top {
                    if top < bottom && bottom < self.screen.len() {
                        self.screen.remove(bottom);
                        self.screen.insert(
                            top,
                            vec![
                                Cell {
                                    ch: ' ',
                                    fg: self.default_fg,
                                    bg: self.default_bg,
                                    bold: false,
                                    underline: false,
                                };
                                self.cols
                            ],
                        );
                    }
                } else if self.cursor_y > 0 {
                    self.cursor_y -= 1;
                }
            }
            b'c' => {
                // RIS: Reset to Initial State
                self.screen = vec![vec![Cell::default(); self.cols]; self.rows];
                self.primary_screen = self.screen.clone();
                self.alt_screen = self.screen.clone();
                self.is_alt_screen = false;
                self.cursor_x = 0;
                self.cursor_y = 0;
                self.saved_cursor = (0, 0);
                self.scroll_top = 0;
                self.scroll_bottom = self.rows.saturating_sub(1);
                self.wrap_next = false;
                self.application_cursor_keys = false;
                self.scrollback.clear();
                self.scroll_offset = 0;
            }
            _ => {}
        }
    }
}

fn decode_shell_command(encoded: &[u8]) -> Option<String> {
    if encoded.len() > 16 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < encoded.len() {
        if encoded[i] == b'\\' {
            match encoded.get(i + 1) {
                Some(b'\\') => {
                    bytes.push(b'\\');
                    i += 2;
                }
                Some(b'x') if i + 3 < encoded.len() => {
                    let hex = std::str::from_utf8(&encoded[i + 2..i + 4]).ok()?;
                    bytes.push(u8::from_str_radix(hex, 16).ok()?);
                    i += 4;
                }
                _ => return None,
            }
        } else {
            bytes.push(encoded[i]);
            i += 1;
        }
    }
    let command = String::from_utf8(bytes).ok()?;
    if command.trim().is_empty()
        || command.starts_with(' ')
        || command.len() > 4096
        || command
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return None;
    }
    Some(command)
}

pub struct Terminal {
    pub screen: TerminalScreen,
    parser: Parser,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        Self {
            screen: TerminalScreen::new(cols, rows, max_scrollback),
            parser: Parser::new(),
        }
    }

    pub fn take_executed_commands(&mut self) -> Vec<String> {
        std::mem::take(&mut self.screen.executed_commands)
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.screen, bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.screen.resize(cols, rows);
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.screen.scroll_up(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.screen.scroll_down(lines);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.screen.scroll_to_bottom();
    }

    pub fn get_row(&self, visual_y: usize) -> Option<&[Cell]> {
        self.screen.get_row(visual_y)
    }

    pub fn cols(&self) -> usize {
        self.screen.cols
    }

    pub fn rows(&self) -> usize {
        self.screen.rows
    }

    pub fn cursor_pos(&self) -> (usize, usize) {
        (self.screen.cursor_x, self.screen.cursor_y)
    }

    pub fn application_cursor_keys(&self) -> bool {
        self.screen.application_cursor_keys
    }

    pub fn is_alt_screen(&self) -> bool {
        self.screen.is_alt_screen
    }

    pub fn take_pending_responses(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.screen.pending_responses)
    }

    pub fn scrollback_len(&self) -> usize {
        self.screen.scrollback.len()
    }

    pub fn scroll_offset(&self) -> usize {
        self.screen.scroll_offset
    }

    pub fn set_scroll_offset(&mut self, offset: usize) {
        let max = self.screen.scrollback.len();
        self.screen.scroll_offset = offset.min(max);
    }

    pub fn visual_to_abs_row(&self, visual_y: usize) -> usize {
        if self.is_alt_screen() {
            visual_y.min(self.screen.rows.saturating_sub(1))
        } else {
            self.screen
                .scrollback
                .len()
                .saturating_sub(self.screen.scroll_offset)
                + visual_y
        }
    }

    pub fn get_abs_row(&self, abs_row: usize) -> Option<&[Cell]> {
        if self.is_alt_screen() {
            self.screen
                .screen
                .get(abs_row)
                .map(|r| &r[..self.screen.cols.min(r.len())])
        } else {
            let total_sb = self.screen.scrollback.len();
            if abs_row < total_sb {
                self.screen
                    .scrollback
                    .get(abs_row)
                    .map(|r| &r[..self.screen.cols.min(r.len())])
            } else {
                let screen_idx = abs_row - total_sb;
                self.screen
                    .screen
                    .get(screen_idx)
                    .map(|r| &r[..self.screen.cols.min(r.len())])
            }
        }
    }

    pub fn get_abs_text_range(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let ((c1, r1), (c2, r2)) = if start.1 < end.1 || (start.1 == end.1 && start.0 <= end.0) {
            (start, end)
        } else {
            (end, start)
        };

        let mut lines = Vec::new();
        for r in r1..=r2 {
            if let Some(row) = self.get_abs_row(r) {
                let start_col = if r == r1 { c1 } else { 0 };
                let end_col = if r == r2 {
                    (c2 + 1).min(row.len())
                } else {
                    row.len()
                };
                if start_col < end_col && start_col < row.len() {
                    let text: String = row[start_col..end_col].iter().map(|c| c.ch).collect();
                    lines.push(text.trim_end().to_string());
                } else {
                    lines.push(String::new());
                }
            }
        }
        lines.join("\n")
    }

    pub fn get_text_range(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let ((c1, r1), (c2, r2)) = if start.1 < end.1 || (start.1 == end.1 && start.0 <= end.0) {
            (start, end)
        } else {
            (end, start)
        };

        let mut lines = Vec::new();
        for r in r1..=r2 {
            if let Some(row) = self.get_row(r) {
                let start_col = if r == r1 { c1 } else { 0 };
                let end_col = if r == r2 {
                    (c2 + 1).min(row.len())
                } else {
                    row.len()
                };
                if start_col < end_col && start_col < row.len() {
                    let text: String = row[start_col..end_col].iter().map(|c| c.ch).collect();
                    lines.push(text.trim_end().to_string());
                } else {
                    lines.push(String::new());
                }
            }
        }
        lines.join("\n")
    }

    pub fn search(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let total_sb = self.screen.scrollback.len();
        let total_lines = total_sb + self.screen.rows;
        let mut matches = Vec::new();

        let query_cmp = if case_sensitive {
            q.to_string()
        } else {
            q.to_lowercase()
        };

        for abs_row in 0..total_lines {
            let row_cells: Option<&[Cell]> = if abs_row < total_sb {
                self.screen.scrollback.get(abs_row).map(|r| r.as_slice())
            } else {
                let s_idx = abs_row - total_sb;
                if s_idx < self.screen.screen.len() {
                    Some(&self.screen.screen[s_idx])
                } else {
                    None
                }
            };

            if let Some(cells) = row_cells {
                let row_str: String = cells.iter().map(|c| c.ch).collect();
                let compare_str = if case_sensitive {
                    row_str.clone()
                } else {
                    row_str.to_lowercase()
                };

                if !query_cmp.is_empty() {
                    let mut start_idx = 0;
                    while let Some(found_idx) = compare_str[start_idx..].find(&query_cmp) {
                        let byte_start = start_idx + found_idx;
                        let col_start = compare_str[..byte_start].chars().count();
                        let col_end = col_start + query_cmp.chars().count();
                        matches.push(SearchMatch {
                            abs_row,
                            col_start,
                            col_end,
                        });
                        start_idx = byte_start + query_cmp.len();
                        if start_idx >= compare_str.len() {
                            break;
                        }
                    }
                }
            }
        }

        matches
    }

    pub fn scroll_to_abs_row(&mut self, abs_row: usize) {
        let total_sb = self.screen.scrollback.len();
        if abs_row >= total_sb {
            self.screen.scroll_offset = 0;
        } else {
            let center_offset = self.screen.rows / 2;
            let target_offset = total_sb.saturating_sub(abs_row);
            let adjusted = target_offset.saturating_add(center_offset).min(total_sb);
            self.screen.scroll_offset = adjusted;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub abs_row: usize,
    pub col_start: usize,
    pub col_end: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_history_ids_suppress_ignored_commands_without_deduplicating_other_integrations() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"\x1b]633;P;EvertyHistoryId=everty-history:1:10\x07");
        term.write_bytes(b"\x1b]633;E;old command;everty-history:1:10\x07\x1b]633;C\x07");
        assert!(term.take_executed_commands().is_empty());
        for id in ["11", "11", "12"] {
            term.write_bytes(
                format!("\x1b]633;E;echo new;everty-history:1:{id}\x07\x1b]633;C\x07").as_bytes(),
            );
        }
        assert_eq!(term.take_executed_commands(), ["echo new", "echo new"]);
        for _ in 0..2 {
            term.write_bytes(b"\x1b]633;E;other shell;constant-nonce\x07\x1b]633;C\x07");
        }
        assert_eq!(
            term.take_executed_commands(),
            ["other shell", "other shell"]
        );
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[test]
    fn bundled_bash_hook_reports_real_commands_and_respects_ignorespace() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        #[cfg(windows)]
        let bash = std::env::var_os("EVERTYSSH_BASH")
            .unwrap_or_else(|| r"C:\Program Files\Git\bin\bash.exe".into());
        #[cfg(not(windows))]
        let bash = std::ffi::OsString::from("bash");
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/shell-integration.bash")
            .to_string_lossy()
            .replace('\\', "/")
            .replace('\'', "'\\''");
        let script = format!("HISTFILE=/dev/null\nHISTCONTROL=ignorespace\nsource '{source}'\nprintf '%s\\n' hello\n echo hidden-secret\nprintf '%s\\n' 'semi;colon'\nprintf '%s\\n' 'Привет'\nexit\n");
        let mut child = Command::new(bash)
            .args(["--noprofile", "--norc", "-i"])
            .env("HISTFILE", "/dev/null")
            .env("PS1", "")
            .env("PROMPT_COMMAND", "")
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(&output.stdout);
        term.write_bytes(&output.stderr);
        assert_eq!(
            term.take_executed_commands(),
            [
                "printf '%s\\n' hello",
                "printf '%s\\n' 'semi;colon'",
                "printf '%s\\n' 'Привет'",
                "exit"
            ]
        );
    }

    #[test]
    fn bracketed_paste_mode_survives_split_packets_and_resets() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"\x1b[?20");
        assert!(!term.screen.bracketed_paste);
        term.write_bytes(b"04h");
        assert!(term.screen.bracketed_paste);
        term.write_bytes(b"\x1b[?2004l");
        assert!(!term.screen.bracketed_paste);
    }

    #[test]
    fn shell_history_requires_execution_marker_and_decodes_edited_command() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"password typed in sudo\r\n");
        assert!(term.take_executed_commands().is_empty());
        term.write_bytes(b"\x1b]633;E;echo \\x3b ");
        term.write_bytes("привет".as_bytes());
        term.write_bytes(b"\x07");
        assert!(term.take_executed_commands().is_empty());
        term.write_bytes(b"\x1b]633;C\x07");
        assert_eq!(term.take_executed_commands(), ["echo ; привет"]);
        term.write_bytes(b"\x1b]633;C\x07");
        assert!(term.take_executed_commands().is_empty());
        term.write_bytes(b"\x1b]633;E; secret\x07\x1b]633;C\x07");
        assert!(term.take_executed_commands().is_empty());
    }

    #[test]
    fn test_terminal_basic_print_and_ansi() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"Hello, EvertySSH!\r\n");
        assert_eq!(term.screen.cursor_y, 1);
        assert_eq!(term.screen.cursor_x, 0);

        let row0 = term.get_row(0).unwrap();
        let text: String = row0[..17].iter().map(|c| c.ch).collect();
        assert_eq!(text, "Hello, EvertySSH!");

        term.write_bytes(b"\x1b[32mActive\x1b[0m");
        let row1 = term.get_row(1).unwrap();
        assert_eq!(row1[0].ch, 'A');
        assert_eq!(row1[0].fg, TerminalScreen::ansi_color(2, false));
    }

    #[test]
    fn test_terminal_search() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"nginx error in /var/log/nginx.log\r\nconnection timeout\r\n");
        let matches = term.search("nginx", false);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].abs_row, 0);
        assert_eq!(matches[0].col_start, 0);
        assert_eq!(matches[0].col_end, 5);
        assert_eq!(matches[1].col_start, 24);
        assert_eq!(matches[1].col_end, 29);

        let matches_case = term.search("NGINX", true);
        assert_eq!(matches_case.len(), 0);
    }

    #[test]
    fn test_terminal_prompt_sequence() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"\x1b[?2004h");
        term.write_bytes(b"\x1b]0;root@rigid-purple: ~\x07root@rigid-purple:~# ");
        let row = term.get_row(0).unwrap();
        let s: String = row.iter().map(|c| c.ch).collect();
        println!("Terminal row 0: {:?}", s.trim_end());
        assert!(s.contains("root@rigid-purple"));
    }

    #[test]
    fn test_terminal_resize_shrink_keeps_prompt_visible() {
        let mut term = Terminal::new(80, 10, 100);
        // Fill 10 rows with commands and output, ending with a prompt
        for i in 0..9 {
            term.write_bytes(format!("line {}\r\n", i).as_bytes());
        }
        term.write_bytes(b"vaali@viewracebeta:~$ ");

        // Prompt is at row 9 (bottom row of 10 rows)
        let (cx, cy) = term.cursor_pos();
        assert_eq!(cy, 9);
        assert_eq!(cx, 22);

        let row9: String = term.get_row(9).unwrap().iter().map(|c| c.ch).collect();
        assert!(row9.starts_with("vaali@viewracebeta:~$ "));

        // Shrink height from 10 to 5 rows
        term.resize(80, 5);

        // Prompt MUST still be visible at the bottom (row 4)
        assert_eq!(term.rows(), 5);
        let (_, new_cy) = term.cursor_pos();
        assert_eq!(new_cy, 4);

        let new_row4: String = term.get_row(4).unwrap().iter().map(|c| c.ch).collect();
        assert!(new_row4.starts_with("vaali@viewracebeta:~$ "));

        // Previous rows must have moved to scrollback
        assert!(term.scrollback_len() >= 5);
    }

    #[test]
    fn test_terminal_resize_expand_pulls_from_scrollback() {
        let mut term = Terminal::new(80, 5, 100);
        for i in 0..10 {
            term.write_bytes(format!("output {}\r\n", i).as_bytes());
        }
        term.write_bytes(b"user@host:~$ ");

        // Prompt is at bottom row 4
        let (_, cy) = term.cursor_pos();
        assert_eq!(cy, 4);

        // Expand height from 5 to 8 rows
        term.resize(80, 8);
        assert_eq!(term.rows(), 8);

        // Prompt stays at bottom row (row 7) because 3 rows were pulled from scrollback
        let (_, new_cy) = term.cursor_pos();
        assert_eq!(new_cy, 7);
        let bottom_row: String = term.get_row(7).unwrap().iter().map(|c| c.ch).collect();
        assert!(bottom_row.starts_with("user@host:~$ "));
    }

    #[test]
    fn test_terminal_cha_and_ech_readline_history_replacement() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"user@host:~$ docker-compose up -d");
        let (cx, cy) = term.cursor_pos();
        assert_eq!(cy, 0);
        assert_eq!(cx, 33);

        // Readline history cycling: moves to col 14 (CHA), writes "ls", erases 20 remaining chars (ECH)
        term.write_bytes(b"\x1b[14Gls\x1b[20X");
        let row0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(row0[..16].to_string(), "user@host:~$ ls ");
        // Ensure trailing characters of docker-compose up -d were erased
        assert_eq!(row0[16..33].trim(), "");
    }

    #[test]
    fn test_terminal_dch_and_ich() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"hello world");
        // Move to column 7 ("w") and delete 5 characters (DCH)
        term.write_bytes(b"\x1b[7G\x1b[5P");
        let row: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(row[..6].to_string(), "hello ");

        // Insert 5 characters (ICH)
        term.write_bytes(b"\x1b[7G\x1b[5@there");
        let row2: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(row2[..11].to_string(), "hello there");
    }

    #[test]
    fn test_terminal_decsc_decrc_and_ri() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"line 1\r\nline 2\r\nline 3");
        assert_eq!(term.cursor_pos(), (6, 2));

        // Save cursor (DECSC \x1b7)
        term.write_bytes(b"\x1b7");
        term.write_bytes(b"\x1b[1;1H");
        assert_eq!(term.cursor_pos(), (0, 0));

        // Restore cursor (DECRC \x1b8)
        term.write_bytes(b"\x1b8");
        assert_eq!(term.cursor_pos(), (6, 2));

        // Reverse Index (RI \x1bM) moves cursor up
        term.write_bytes(b"\x1bM");
        assert_eq!(term.cursor_pos(), (6, 1));
    }

    #[test]
    fn test_terminal_horizontal_resize_preserves_content() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"A very long line with important server output data here\r\n");

        // Shrink horizontally to 40 columns
        term.resize(40, 24);
        assert_eq!(term.cols(), 40);
        let row_shrunk: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(row_shrunk, "A very long line with important server o");

        // Re-expand back to 80 columns: content was not destroyed or turned into spaces
        term.resize(80, 24);
        assert_eq!(term.cols(), 80);
        let row_expanded: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert!(row_expanded.starts_with("A very long line with important server output data here"));
    }

    #[test]
    fn test_terminal_application_cursor_keys_mode() {
        let mut term = Terminal::new(80, 24, 100);
        assert!(!term.application_cursor_keys());

        // Enable DECCKM (\x1b[?1h)
        term.write_bytes(b"\x1b[?1h");
        assert!(term.application_cursor_keys());

        // Disable DECCKM (\x1b[?1l)
        term.write_bytes(b"\x1b[?1l");
        assert!(!term.application_cursor_keys());
    }

    #[test]
    fn test_terminal_autowrap_glitch() {
        let mut term = Terminal::new(10, 5, 100);
        // Write exactly 10 characters (filling row 0)
        term.write_bytes(b"0123456789");
        assert_eq!(term.cursor_pos().1, 0);

        // Immediate CRLF should not produce an extra blank row
        term.write_bytes(b"\r\nNEXT");
        assert_eq!(term.cursor_pos().1, 1);
        let row0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        let row1: String = term.get_row(1).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(row0, "0123456789");
        assert_eq!(row1[..4].to_string(), "NEXT");
    }

    #[test]
    fn test_terminal_alt_screen_preserves_primary_and_restores_cursor() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"user@host:~$ echo hello");
        assert_eq!(term.cursor_pos(), (23, 0));

        // Switch to alternate screen via 1049h (btop / mc start)
        term.write_bytes(b"\x1b[?1049h");
        assert!(term.is_alt_screen());
        assert_eq!(term.cursor_pos(), (0, 0));

        // In alt screen, write btop/editor UI
        term.write_bytes(b"BTOP DASHBOARD UI");
        let alt_row0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert!(alt_row0.starts_with("BTOP DASHBOARD UI"));

        // Exit alt screen via 1049l
        term.write_bytes(b"\x1b[?1049l");
        assert!(!term.is_alt_screen());

        // Primary screen is restored with original text and cursor
        let primary_row0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert!(primary_row0.starts_with("user@host:~$ echo hello"));
        assert_eq!(term.cursor_pos(), (23, 0));
    }

    #[test]
    fn test_terminal_decstbm_scrolling_region() {
        let mut term = Terminal::new(80, 10, 100);
        for i in 0..10 {
            if i > 0 {
                term.write_bytes(b"\r\n");
            }
            term.write_bytes(format!("Row {i}").as_bytes());
        }

        // Set scroll region rows 3 to 6 (1-based: top=3, bottom=6)
        term.write_bytes(b"\x1b[3;6r");
        assert_eq!(term.screen.scroll_top, 2);
        assert_eq!(term.screen.scroll_bottom, 5);

        // Move to bottom of region (row 6, 1-based)
        term.write_bytes(b"\x1b[6;1H");
        // Linefeed inside region
        term.write_bytes(b"\r\nNew Inside Region");

        // Row 0 and Row 1 (above region) must be unchanged
        let r0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        let r1: String = term.get_row(1).unwrap().iter().map(|c| c.ch).collect();
        assert!(r0.starts_with("Row 0"));
        assert!(r1.starts_with("Row 1"));

        // Rows 7, 8, 9 (below region) must be unchanged
        let r7: String = term.get_row(7).unwrap().iter().map(|c| c.ch).collect();
        let r8: String = term.get_row(8).unwrap().iter().map(|c| c.ch).collect();
        let r9: String = term.get_row(9).unwrap().iter().map(|c| c.ch).collect();
        assert!(r7.starts_with("Row 7"));
        assert!(r8.starts_with("Row 8"));
        assert!(r9.starts_with("Row 9"));

        // Region scrolled: row 2 was removed, bottom of region now has "New Inside Region"
        let r5: String = term.get_row(5).unwrap().iter().map(|c| c.ch).collect();
        assert!(r5.starts_with("New Inside Region"));
    }

    #[test]
    fn test_terminal_ed2_preserves_cursor() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"\x1b[5;10HHello");
        assert_eq!(term.cursor_pos(), (14, 4));

        // ED 2 clears screen without resetting cursor
        term.write_bytes(b"\x1b[2J");
        assert_eq!(term.cursor_pos(), (14, 4));
        let r4: String = term.get_row(4).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(r4.trim(), "");
    }

    #[test]
    fn test_terminal_dsr_cpr() {
        let mut term = Terminal::new(80, 24, 100);
        term.write_bytes(b"\x1b[8;16H");
        assert_eq!(term.cursor_pos(), (15, 7));

        term.write_bytes(b"\x1b[6n");
        let resps = term.take_pending_responses();
        assert_eq!(resps.len(), 1);
        assert_eq!(resps[0], b"\x1b[8;16R");
    }

    #[test]
    fn test_resize_in_alt_screen_preserves_primary_content_and_columns() {
        let mut term = Terminal::new(80, 24, 100);
        let motd =
            "Welcome to Ubuntu 24.04.2 LTS (GNU/Linux 6.8.0-something-really-long-text-12345)";
        term.write_bytes(format!("{motd}\r\n").as_bytes());
        term.write_bytes(b" * Documentation:  https://help.ubuntu.com/really/long/path/here\r\n");
        term.write_bytes(b"user@host:~$ ");

        // Enter alt screen (like htop)
        term.write_bytes(b"\x1b[?1049h");
        assert!(term.is_alt_screen());
        term.write_bytes(b"htop running here...");

        // Squeeze window horizontally to 40 cols and vertically to 15 rows while in htop
        term.resize(40, 15);
        assert_eq!(term.cols(), 40);

        // Expand window back to 120 cols and 30 rows
        term.resize(120, 30);
        assert_eq!(term.cols(), 120);

        // Exit alt screen (htop exits via Ctrl+C / q)
        term.write_bytes(b"\x1b[?1049l");
        assert!(!term.is_alt_screen());

        // Primary screen must have full un-truncated content!
        let row0: String = term.get_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert!(
            row0.contains(
                "Welcome to Ubuntu 24.04.2 LTS (GNU/Linux 6.8.0-something-really-long-text-12345)"
            ),
            "Expected row0 to preserve long string, got: {row0}"
        );
        let row1: String = term.get_row(1).unwrap().iter().map(|c| c.ch).collect();
        assert!(
            row1.contains("https://help.ubuntu.com/really/long/path/here"),
            "Expected row1 to preserve long URL, got: {row1}"
        );
    }
}
