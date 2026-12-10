use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::config::{HostConfig, HostProtocol};
use crate::transfer::{
    connect_file_session, join_remote_path, parent_remote_path, EntryKind, FileCommand, FileEvent,
    FileSessionHandle, RemoteEntry, SftpChannelOpener, TransferItem, TransferState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSortBy {
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone)]
pub enum FilePromptKind {
    NewFolder,
    Rename {
        old_path: String,
        old_name: String,
    },
    Chmod {
        path: String,
        name: String,
    },
    ConfirmDelete {
        path: String,
        name: String,
        is_dir: bool,
    },
    ConfirmDeleteMany {
        items: Vec<(String, String, bool)>,
    },
}

#[derive(Debug, Clone)]
pub struct FilePromptModal {
    pub kind: FilePromptKind,
    pub input: TextInput,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileContextAction {
    OpenOrDownload,
    EditInEditor,
    CopyPath,
    Rename,
    Chmod,
    Delete,
}

#[derive(Debug, Clone)]
pub struct FileContextMenu {
    pub x: f64,
    pub y: f64,
    pub entry_path: String,
    pub entry_name: String,
    pub is_dir: bool,
    pub permissions: Option<u32>,
}

pub struct FileManagerState {
    pub protocol: HostProtocol,
    pub handle: Option<FileSessionHandle>,
    pub current_path: String,
    pub path_input: TextInput,
    pub filter_input: TextInput,
    pub entries: Vec<RemoteEntry>,
    pub sort_by: FileSortBy,
    pub sort_asc: bool,
    pub show_hidden: bool,
    pub selected_row: Option<usize>,
    pub selected_rows: BTreeSet<usize>,
    pub selection_anchor: Option<usize>,
    pub scroll_offset: usize,
    pub history_back: Vec<String>,
    pub history_forward: Vec<String>,
    pub loading: bool,
    pub status_banner: Option<(String, bool)>,
    pub transfers: Vec<TransferItem>,
    pub transfer_cancels: HashMap<u64, Arc<AtomicBool>>,
    pub next_transfer_id: u64,
    pub prompt: Option<FilePromptModal>,
    pub context_menu: Option<FileContextMenu>,
    pub drag_hovering: bool,
    pub last_download_dir: PathBuf,
}

impl FileManagerState {
    pub fn new(protocol: HostProtocol) -> Self {
        let download_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            protocol,
            handle: None,
            current_path: "/".into(),
            path_input: TextInput::new("/"),
            filter_input: TextInput::default(),
            entries: Vec::new(),
            sort_by: FileSortBy::Name,
            sort_asc: true,
            show_hidden: false,
            selected_row: None,
            selected_rows: BTreeSet::new(),
            selection_anchor: None,
            scroll_offset: 0,
            history_back: Vec::new(),
            history_forward: Vec::new(),
            loading: true,
            status_banner: None,
            transfers: Vec::new(),
            transfer_cancels: HashMap::new(),
            next_transfer_id: 1,
            prompt: None,
            context_menu: None,
            drag_hovering: false,
            last_download_dir: download_dir,
        }
    }

    pub fn has_parent_row(&self) -> bool {
        self.current_path != "/" && self.filter_input.text.trim().is_empty()
    }

    /// Returns filtered & sorted entries (folders always grouped before files).
    pub fn visible_entries(&self) -> Vec<&RemoteEntry> {
        let q = self.filter_input.text.trim().to_lowercase();
        let mut list: Vec<&RemoteEntry> = self
            .entries
            .iter()
            .filter(|e| {
                if !self.show_hidden && e.name.starts_with('.') {
                    return false;
                }
                if q.is_empty() {
                    true
                } else {
                    e.name.to_lowercase().contains(&q)
                }
            })
            .collect();

        let sort_by = self.sort_by;
        let asc = self.sort_asc;
        list.sort_by(|a, b| {
            let a_dir = a.kind == EntryKind::Directory;
            let b_dir = b.kind == EntryKind::Directory;
            if a_dir != b_dir {
                return b_dir.cmp(&a_dir);
            }
            let ord = match sort_by {
                FileSortBy::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                FileSortBy::Size => a.size.cmp(&b.size),
                FileSortBy::Modified => a.modified.cmp(&b.modified),
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
        list
    }

    pub fn total_rows(&self) -> usize {
        self.visible_entries().len() + usize::from(self.has_parent_row())
    }

    /// Maps a visual row index (accounting for optional `..` row 0) to a cloned `RemoteEntry`.
    pub fn entry_at_row(&self, row_idx: usize) -> Option<RemoteEntry> {
        let has_parent = self.has_parent_row();
        if has_parent {
            if row_idx == 0 {
                return None;
            }
            self.visible_entries().get(row_idx - 1).copied().cloned()
        } else {
            self.visible_entries().get(row_idx).copied().cloned()
        }
    }

    pub fn toggle_sort(&mut self, col: FileSortBy) {
        if self.sort_by == col {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_by = col;
            self.sort_asc = true;
        }
    }

    pub fn alloc_transfer_id(&mut self) -> u64 {
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        id
    }

    pub fn is_row_selected(&self, row_idx: usize) -> bool {
        self.selected_rows.contains(&row_idx) || self.selected_row == Some(row_idx)
    }

    pub fn select_row(&mut self, row_idx: usize, toggle: bool, range: bool) {
        let total = self.total_rows();
        if row_idx >= total {
            return;
        }
        let has_parent = self.has_parent_row();
        if range {
            let anchor = self.selection_anchor.unwrap_or(row_idx);
            let (lo, hi) = if anchor <= row_idx {
                (anchor, row_idx)
            } else {
                (row_idx, anchor)
            };
            self.selected_rows.clear();
            for r in lo..=hi {
                if !(has_parent && r == 0) {
                    self.selected_rows.insert(r);
                }
            }
            self.selected_row = Some(row_idx);
        } else if toggle {
            if has_parent && row_idx == 0 {
                return;
            }
            if !self.selected_rows.remove(&row_idx) {
                self.selected_rows.insert(row_idx);
            }
            self.selected_row = Some(row_idx);
            self.selection_anchor = Some(row_idx);
        } else {
            self.selected_rows.clear();
            if !(has_parent && row_idx == 0) {
                self.selected_rows.insert(row_idx);
            }
            self.selected_row = Some(row_idx);
            self.selection_anchor = Some(row_idx);
        }
    }

    pub fn select_all(&mut self) {
        let total = self.total_rows();
        let start = usize::from(self.has_parent_row());
        self.selected_rows.clear();
        for r in start..total {
            self.selected_rows.insert(r);
        }
        if total > start {
            self.selected_row = Some(start);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_row = None;
        self.selected_rows.clear();
        self.selection_anchor = None;
    }

    pub fn selected_entries(&self) -> Vec<RemoteEntry> {
        let mut out = Vec::new();
        if !self.selected_rows.is_empty() {
            for &r in &self.selected_rows {
                if let Some(e) = self.entry_at_row(r) {
                    out.push(e);
                }
            }
        } else if let Some(r) = self.selected_row {
            if let Some(e) = self.entry_at_row(r) {
                out.push(e);
            }
        }
        out
    }
}

/// Splits a POSIX path into `(label, full_path)` breadcrumb segments.
pub fn breadcrumb_segments(path: &str) -> Vec<(String, String)> {
    let mut segs = vec![("/".to_string(), "/".to_string())];
    let mut acc = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        acc.push('/');
        acc.push_str(part);
        segs.push((part.to_string(), acc.clone()));
    }
    segs
}

/// Single-quote escapes a path for safe POSIX shell `cd '...'` invocation.
pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[derive(Debug, Clone, Copy)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    #[inline]
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FileManagerLayout {
    pub panel: RectF,
    pub toolbar: RectF,
    pub back_btn: RectF,
    pub fwd_btn: RectF,
    pub up_btn: RectF,
    pub home_btn: RectF,
    pub refresh_btn: RectF,
    pub proto_badge: RectF,
    pub bookmark_btn: Option<RectF>,
    pub open_term_btn: Option<RectF>,
    pub upload_btn: RectF,
    pub download_btn: RectF,
    pub mkdir_btn: RectF,
    pub hidden_btn: RectF,
    pub compact_toolbar: bool,

    pub path_bar_area: RectF,
    pub path_input: RectF,
    pub filter_input: RectF,

    pub bookmarks_bar: Option<RectF>,

    pub status_bar: Option<RectF>,
    pub status_close_btn: Option<RectF>,

    pub table_header: RectF,
    pub col_name: RectF,
    pub col_size: RectF,
    pub col_perms: Option<RectF>,
    pub col_modified: Option<RectF>,

    pub list_area: RectF,
    pub row_height: f64,
    pub visible_rows: usize,
    pub scrollbar_track: RectF,

    pub transfer_drawer: Option<RectF>,
    pub transfer_clear_btn: Option<RectF>,
    pub transfer_rows_y: f64,
    pub transfer_row_h: f64,
    pub visible_transfers: usize,
}

impl FileManagerLayout {
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        has_status: bool,
        has_bookmarks: bool,
        is_sftp: bool,
        transfer_count: usize,
        is_disconnected: bool,
    ) -> Self {
        let panel = RectF { x, y, w, h };
        let toolbar_h = 38.0;
        let toolbar = RectF {
            x,
            y,
            w,
            h: toolbar_h,
        };

        let btn_y = y + 6.0;
        let btn_h = 26.0;
        let mut lx = x + 10.0;
        let back_btn = RectF {
            x: lx,
            y: btn_y,
            w: 28.0,
            h: btn_h,
        };
        lx += 32.0;
        let fwd_btn = RectF {
            x: lx,
            y: btn_y,
            w: 28.0,
            h: btn_h,
        };
        lx += 32.0;
        let up_btn = RectF {
            x: lx,
            y: btn_y,
            w: 28.0,
            h: btn_h,
        };
        lx += 32.0;
        let home_btn = RectF {
            x: lx,
            y: btn_y,
            w: 28.0,
            h: btn_h,
        };
        lx += 32.0;
        let refresh_btn = RectF {
            x: lx,
            y: btn_y,
            w: 28.0,
            h: btn_h,
        };
        lx += 36.0;
        let proto_badge = RectF {
            x: lx,
            y: btn_y + 2.0,
            w: 46.0,
            h: 22.0,
        };

        let compact_toolbar = w < 640.0;
        let hidden_w = 30.0;
        let mkdir_w = if compact_toolbar { 32.0 } else { 88.0 };
        let download_w = if compact_toolbar { 32.0 } else { 90.0 };
        let upload_w = if compact_toolbar { 32.0 } else { 98.0 };

        let mut rx = x + w - 10.0;
        rx -= hidden_w;
        let hidden_btn = RectF {
            x: rx,
            y: btn_y,
            w: hidden_w,
            h: btn_h,
        };
        rx -= 6.0 + mkdir_w;
        let mkdir_btn = RectF {
            x: rx,
            y: btn_y,
            w: mkdir_w,
            h: btn_h,
        };
        rx -= 6.0 + download_w;
        let download_btn = RectF {
            x: rx,
            y: btn_y,
            w: download_w,
            h: btn_h,
        };
        rx -= 6.0 + upload_w;
        let upload_btn = RectF {
            x: rx,
            y: btn_y,
            w: upload_w,
            h: btn_h,
        };

        let mut extra_x = proto_badge.x + proto_badge.w + 8.0;
        let bookmark_btn = if extra_x + 28.0 < upload_btn.x - 6.0 {
            let r = RectF {
                x: extra_x,
                y: btn_y,
                w: 28.0,
                h: btn_h,
            };
            extra_x += 34.0;
            Some(r)
        } else {
            None
        };
        let open_term_btn = if is_sftp && extra_x + 28.0 < upload_btn.x - 6.0 {
            Some(RectF {
                x: extra_x,
                y: btn_y,
                w: 28.0,
                h: btn_h,
            })
        } else {
            None
        };

        // Path + Filter bar
        let path_bar_y = y + toolbar_h;
        let path_bar_h = 38.0;
        let path_bar_area = RectF {
            x,
            y: path_bar_y,
            w,
            h: path_bar_h,
        };
        let filter_w = (w * 0.28).clamp(130.0, 230.0);
        let path_w = (w - 28.0 - filter_w).max(120.0);
        let path_input = RectF {
            x: x + 10.0,
            y: path_bar_y + 4.0,
            w: path_w,
            h: 30.0,
        };
        let filter_input = RectF {
            x: x + 18.0 + path_w,
            y: path_bar_y + 4.0,
            w: (w - 28.0 - path_w).max(60.0),
            h: 30.0,
        };

        let mut cur_y = path_bar_y + path_bar_h;

        let bookmarks_bar = if has_bookmarks {
            let r = RectF {
                x,
                y: cur_y,
                w,
                h: 26.0,
            };
            cur_y += 26.0;
            Some(r)
        } else {
            None
        };

        let (status_bar, status_close_btn) = if has_status {
            let sb = RectF {
                x: x + 10.0,
                y: cur_y + 2.0,
                w: (w - 20.0).max(40.0),
                h: 24.0,
            };
            let close = RectF {
                x: sb.x + sb.w - 22.0,
                y: sb.y + 3.0,
                w: 18.0,
                h: 18.0,
            };
            cur_y += 28.0;
            (Some(sb), Some(close))
        } else {
            (None, None)
        };

        // Table Header
        let table_header_h = 28.0;
        let table_header = RectF {
            x,
            y: cur_y,
            w,
            h: table_header_h,
        };
        let show_mod = w >= 680.0;
        let show_perms = w >= 520.0;
        let mod_w = if show_mod { 132.0 } else { 0.0 };
        let perms_w = if show_perms { 96.0 } else { 0.0 };
        let size_w = 90.0;
        let right_pad = 14.0;
        let name_w = (w - size_w - perms_w - mod_w - right_pad - 10.0).max(100.0);

        let col_name = RectF {
            x: x + 10.0,
            y: cur_y,
            w: name_w,
            h: table_header_h,
        };
        let col_size = RectF {
            x: col_name.x + col_name.w,
            y: cur_y,
            w: size_w,
            h: table_header_h,
        };
        let col_perms = if show_perms {
            Some(RectF {
                x: col_size.x + col_size.w,
                y: cur_y,
                w: perms_w,
                h: table_header_h,
            })
        } else {
            None
        };
        let col_modified = if show_mod {
            Some(RectF {
                x: col_size.x + col_size.w + perms_w,
                y: cur_y,
                w: mod_w,
                h: table_header_h,
            })
        } else {
            None
        };

        cur_y += table_header_h;

        // Bottom regions: disconnected banner + transfer drawer
        let banner_h = if is_disconnected { 46.0 } else { 0.0 };
        let visible_transfers = transfer_count.min(3);
        let transfer_row_h = 30.0;
        let transfer_drawer_h = if visible_transfers > 0 {
            28.0 + (visible_transfers as f64) * transfer_row_h + 6.0
        } else {
            0.0
        };

        let list_h = (y + h - cur_y - transfer_drawer_h - banner_h).max(40.0);
        let list_area = RectF {
            x,
            y: cur_y,
            w: (w - 12.0).max(40.0),
            h: list_h,
        };
        let row_height = 30.0;
        let visible_rows = (list_h / row_height).floor().max(1.0) as usize;
        let scrollbar_track = RectF {
            x: x + w - 10.0,
            y: cur_y + 4.0,
            w: 7.0,
            h: (list_h - 8.0).max(16.0),
        };

        let (transfer_drawer, transfer_clear_btn, transfer_rows_y) = if visible_transfers > 0 {
            let dy = y + h - banner_h - transfer_drawer_h;
            let drawer = RectF {
                x,
                y: dy,
                w,
                h: transfer_drawer_h,
            };
            let clear = RectF {
                x: x + w - 104.0,
                y: dy + 4.0,
                w: 94.0,
                h: 20.0,
            };
            (Some(drawer), Some(clear), dy + 26.0)
        } else {
            (None, None, 0.0)
        };

        Self {
            panel,
            toolbar,
            back_btn,
            fwd_btn,
            up_btn,
            home_btn,
            refresh_btn,
            proto_badge,
            bookmark_btn,
            open_term_btn,
            upload_btn,
            download_btn,
            mkdir_btn,
            hidden_btn,
            compact_toolbar,
            path_bar_area,
            path_input,
            filter_input,
            bookmarks_bar,
            status_bar,
            status_close_btn,
            table_header,
            col_name,
            col_size,
            col_perms,
            col_modified,
            list_area,
            row_height,
            visible_rows,
            scrollbar_track,
            transfer_drawer,
            transfer_clear_btn,
            transfer_rows_y,
            transfer_row_h,
            visible_transfers,
        }
    }

    pub fn row_action_rects(&self, row_y: f64) -> (RectF, RectF, RectF) {
        let right = self.list_area.x + self.list_area.w - 6.0;
        let del = RectF {
            x: right - 22.0,
            y: row_y + 4.0,
            w: 22.0,
            h: 22.0,
        };
        let ren = RectF {
            x: right - 48.0,
            y: row_y + 4.0,
            w: 22.0,
            h: 22.0,
        };
        let dl = RectF {
            x: right - 74.0,
            y: row_y + 4.0,
            w: 22.0,
            h: 22.0,
        };
        (dl, ren, del)
    }

    pub fn transfer_cancel_rect(&self, idx: usize) -> RectF {
        let ry = self.transfer_rows_y + (idx as f64) * self.transfer_row_h;
        RectF {
            x: self.panel.x + self.panel.w - 30.0,
            y: ry + 4.0,
            w: 20.0,
            h: 20.0,
        }
    }

    pub fn breadcrumb_rects(&self, path: &str) -> Vec<(String, String, RectF)> {
        let segs = breadcrumb_segments(path);
        let mut out = Vec::with_capacity(segs.len());
        let mut cx = self.path_input.x + 6.0;
        let max_x = self.path_input.x + self.path_input.w - 26.0;
        for (label, full) in segs {
            let seg_w = ((label.chars().count() as f64) * 7.2 + 14.0).clamp(24.0, 150.0);
            if cx + seg_w > max_x && !out.is_empty() {
                break;
            }
            out.push((
                label,
                full,
                RectF {
                    x: cx,
                    y: self.path_input.y + 3.0,
                    w: seg_w,
                    h: 24.0,
                },
            ));
            cx += seg_w + 10.0;
        }
        out
    }

    pub fn bookmark_pill_rects(&self, bookmarks: &[String]) -> Vec<(String, RectF)> {
        let Some(bar) = self.bookmarks_bar else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cx = bar.x + 10.0;
        let max_x = bar.x + bar.w - 10.0;
        for bm in bookmarks {
            let label = if bm == "/" {
                "/".to_string()
            } else {
                bm.rsplit('/').next().unwrap_or(bm).to_string()
            };
            let w = ((label.chars().count() as f64) * 6.8 + 22.0).clamp(36.0, 140.0);
            if cx + w > max_x {
                break;
            }
            out.push((
                bm.clone(),
                RectF {
                    x: cx,
                    y: bar.y + 3.0,
                    w,
                    h: 20.0,
                },
            ));
            cx += w + 6.0;
        }
        out
    }

    pub fn scrollbar_thumb_rect(&self, total_rows: usize, scroll_offset: usize) -> RectF {
        if total_rows <= self.visible_rows {
            return self.scrollbar_track;
        }
        let vis_ratio = (self.visible_rows as f64 / total_rows as f64).clamp(0.08, 1.0);
        let thumb_h = (self.scrollbar_track.h * vis_ratio)
            .max(18.0)
            .min(self.scrollbar_track.h);
        let max_scroll = total_rows.saturating_sub(self.visible_rows).max(1) as f64;
        let scroll_ratio = (scroll_offset as f64 / max_scroll).clamp(0.0, 1.0);
        let thumb_y = self.scrollbar_track.y + (self.scrollbar_track.h - thumb_h) * scroll_ratio;
        RectF {
            x: self.scrollbar_track.x,
            y: thumb_y,
            w: self.scrollbar_track.w,
            h: thumb_h,
        }
    }
}

impl AppState {
    /// Opens a standalone SFTP or FTP File Manager tab for the given host.
    pub fn open_file_manager_for_host(
        &mut self,
        mut host: HostConfig,
        protocol: HostProtocol,
        existing_sftp_opener: Option<SftpChannelOpener>,
    ) {
        if self.is_app_locked {
            return;
        }
        let effective_proto = match protocol {
            HostProtocol::Ftp => HostProtocol::Ftp,
            HostProtocol::Ssh | HostProtocol::Sftp => HostProtocol::Sftp,
        };
        if effective_proto == HostProtocol::Sftp {
            if let Some(ref mut jh) = host.jump_host {
                if let Some(ref hid) = jh.host_id {
                    if let Some(source) = self.hosts_doc.hosts.iter().find(|h| &h.id == hid) {
                        jh.hostname = source.hostname.clone();
                        jh.port = source.port;
                        jh.username = source.username.clone();
                        jh.auth = source.auth.clone();
                    }
                }
            }
        }

        let session_id = uuid::Uuid::new_v4().to_string();
        let host_address = format!("{}:{}", host.hostname, host.port);
        let tab_title = format!("{} [{}]", host.name, effective_proto.label());

        let terminal = Terminal::new(
            self.terminal_cols,
            self.terminal_rows,
            self.hosts_doc.settings.scrollback_lines,
        );
        self.tabs.push(SessionTab {
            id: session_id.clone(),
            title: tab_title,
            host_address,
            username: host.username.clone(),
            terminal,
            handle: None,
            file_manager: Some(FileManagerState::new(effective_proto)),
            status: "Connecting...".into(),
            host_id: Some(host.id.clone()),
            host_config: Some(host.clone()),
        });
        self.active_tab = self.tabs.len() - 1;
        self.cancel_active_drag();
        self.start_file_connection(host, session_id, effective_proto, existing_sftp_opener);
    }

    /// Opens an SFTP tab directly from the active connected SSH terminal tab,
    /// multiplexing over the existing authenticated SSH session for instant startup!
    pub fn open_sftp_for_active_ssh_tab(&mut self) {
        if self.is_app_locked {
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        if tab.file_manager.is_some() {
            return;
        }
        let Some(host) = tab.host_config.clone() else {
            return;
        };
        let opener = tab.handle.as_ref().and_then(|h| h.clone_sftp_opener());
        self.open_file_manager_for_host(host, HostProtocol::Sftp, opener);
    }

    pub(super) fn start_file_connection(
        &mut self,
        host: HostConfig,
        session_id: String,
        protocol: HostProtocol,
        existing_sftp_opener: Option<SftpChannelOpener>,
    ) {
        let event_tx = self.event_tx.clone();
        let task_id = session_id.clone();
        let task = self.tokio_handle.spawn(async move {
            match connect_file_session(
                host,
                task_id.clone(),
                protocol,
                existing_sftp_opener,
                event_tx.clone(),
            )
            .await
            {
                Ok(handle) => {
                    let _ = event_tx
                        .send(AppEvent::FileConnectedHandle {
                            session_id: task_id,
                            handle,
                        })
                        .await;
                }
                Err(error) => {
                    let _ = event_tx
                        .send(AppEvent::File(FileEvent::Disconnected {
                            session_id: task_id,
                            error: Some(error),
                        }))
                        .await;
                }
            }
        });
        self.pending_connections
            .insert(session_id, task.abort_handle());
    }

    pub fn active_file_manager(&self) -> Option<&FileManagerState> {
        self.tabs
            .get(self.active_tab)
            .and_then(|t| t.file_manager.as_ref())
    }

    pub fn active_file_manager_mut(&mut self) -> Option<&mut FileManagerState> {
        self.tabs
            .get_mut(self.active_tab)
            .and_then(|t| t.file_manager.as_mut())
    }

    pub fn fm_navigate(&mut self, path: String, record_history: bool) {
        let Some(fm) = self.active_file_manager_mut() else {
            return;
        };
        if record_history && fm.current_path != path {
            let prev = fm.current_path.clone();
            fm.history_back.push(prev);
            fm.history_forward.clear();
        }
        fm.loading = true;
        fm.clear_selection();
        fm.scroll_offset = 0;
        fm.context_menu = None;
        if let Some(handle) = &fm.handle {
            if let Err(e) = handle.send_cmd(FileCommand::ListDir { path }) {
                fm.loading = false;
                fm.status_banner = Some((e, true));
            }
        }
    }

    pub fn fm_go_back(&mut self) {
        let target = self.active_file_manager_mut().and_then(|fm| {
            let prev = fm.history_back.pop()?;
            let cur = fm.current_path.clone();
            fm.history_forward.push(cur);
            Some(prev)
        });
        if let Some(path) = target {
            self.fm_navigate(path, false);
        }
    }

    pub fn fm_go_forward(&mut self) {
        let target = self.active_file_manager_mut().and_then(|fm| {
            let next = fm.history_forward.pop()?;
            let cur = fm.current_path.clone();
            fm.history_back.push(cur);
            Some(next)
        });
        if let Some(path) = target {
            self.fm_navigate(path, false);
        }
    }

    pub fn fm_go_up(&mut self) {
        let parent = self
            .active_file_manager()
            .map(|fm| parent_remote_path(&fm.current_path));
        if let Some(p) = parent {
            self.fm_navigate(p, true);
        }
    }

    pub fn fm_go_home(&mut self) {
        self.fm_navigate(".".into(), true);
    }

    pub fn fm_refresh(&mut self) {
        let cur = self.active_file_manager().map(|fm| fm.current_path.clone());
        if let Some(p) = cur {
            self.fm_navigate(p, false);
        }
    }

    pub fn fm_toggle_hidden(&mut self) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.show_hidden = !fm.show_hidden;
            fm.scroll_offset = 0;
            fm.clear_selection();
        }
    }

    pub fn active_fm_bookmarks(&self) -> Vec<String> {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return Vec::new();
        };
        let Some(hid) = &tab.host_id else {
            return Vec::new();
        };
        self.hosts_doc
            .hosts
            .iter()
            .find(|h| &h.id == hid)
            .map(|h| h.bookmarks.clone())
            .unwrap_or_default()
    }

    pub fn fm_toggle_bookmark(&mut self) {
        let lang = self.hosts_doc.settings.language;
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let (Some(hid), Some(fm)) = (&tab.host_id, &tab.file_manager) else {
            return;
        };
        let hid = hid.clone();
        let path = fm.current_path.clone();

        let mut proposed = self.hosts_doc.clone();
        let Some(host) = proposed.hosts.iter_mut().find(|h| h.id == hid) else {
            return;
        };
        let added = if let Some(pos) = host.bookmarks.iter().position(|p| p == &path) {
            host.bookmarks.remove(pos);
            false
        } else {
            if host.bookmarks.len() < 12 {
                host.bookmarks.push(path.clone());
            }
            true
        };
        if let Err(e) = self.commit_document(proposed) {
            if let Some(fm) = self.active_file_manager_mut() {
                fm.status_banner = Some((e, true));
            }
            return;
        }
        if let Some(fm) = self.active_file_manager_mut() {
            fm.status_banner = Some((
                if added {
                    format!(
                        "★ {}: {path}",
                        tr(lang, "Закладка добавлена", "Bookmark pinned")
                    )
                } else {
                    format!(
                        "{}: {path}",
                        tr(lang, "Закладка удалена", "Bookmark removed")
                    )
                },
                false,
            ));
        }
    }

    /// Switches to an open SSH terminal tab for the same host (or opens one) and runs `cd <current_path>`.
    pub fn fm_open_terminal_here(&mut self) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(fm) = &tab.file_manager else {
            return;
        };
        if fm.protocol == HostProtocol::Ftp {
            return;
        }
        let target_path = fm.current_path.clone();
        let host_id = tab.host_id.clone();
        let host_addr = tab.host_address.clone();
        let host_cfg = tab.host_config.clone();
        let cd_cmd = format!("cd {}\r", shell_single_quote(&target_path));

        // Find existing connected SSH terminal tab for the same host
        if let Some(idx) = self.tabs.iter().position(|t| {
            t.file_manager.is_none()
                && t.handle.is_some()
                && ((host_id.is_some() && t.host_id == host_id) || t.host_address == host_addr)
        }) {
            self.select_tab(idx);
            self.send_to_active_terminal(&cd_cmd);
            return;
        }

        // Otherwise open a new SSH terminal for this host
        if let Some(mut host) = host_cfg {
            host.protocol = HostProtocol::Ssh;
            self.connect_to_host(host);
        }
    }

    pub fn fm_edit_selected_file(&mut self) {
        let entry = self.active_file_manager().and_then(|fm| {
            fm.selected_entries()
                .into_iter()
                .find(|e| e.kind != EntryKind::Directory)
        });
        if let Some(e) = entry {
            self.fm_edit_remote_file(e);
        }
    }

    pub fn fm_edit_remote_file(&mut self, entry: RemoteEntry) {
        if entry.kind == EntryKind::Directory {
            return;
        }
        if let Some(fm) = self.active_file_manager_mut() {
            if let Some(handle) = &fm.handle {
                if let Err(e) = handle.send_cmd(FileCommand::EditRemoteFile {
                    remote_path: entry.path,
                    file_name: entry.name,
                }) {
                    fm.status_banner = Some((e, true));
                }
            }
        }
    }

    pub fn fm_activate_row(&mut self, row_idx: usize) {
        enum RowAction {
            OpenDir(String),
            Download(Box<RemoteEntry>),
        }
        let action = {
            let Some(fm) = self.active_file_manager() else {
                return;
            };
            if fm.has_parent_row() && row_idx == 0 {
                Some(RowAction::OpenDir(parent_remote_path(&fm.current_path)))
            } else {
                fm.entry_at_row(row_idx).map(|entry| {
                    if entry.kind == EntryKind::Directory {
                        RowAction::OpenDir(entry.path)
                    } else {
                        RowAction::Download(Box::new(entry))
                    }
                })
            }
        };

        match action {
            Some(RowAction::OpenDir(dir_path)) => self.fm_navigate(dir_path, true),
            Some(RowAction::Download(entry)) => self.fm_download_entry(*entry, true),
            None => {}
        }
    }

    pub fn fm_trigger_upload_dialog(&mut self) {
        let lang = self.hosts_doc.settings.language;
        let title = tr(
            lang,
            "Выберите файлы для загрузки",
            "Select files to upload",
        );
        if let Some(files) = rfd::FileDialog::new().set_title(title).pick_files() {
            self.fm_upload_paths(files);
        }
    }

    pub fn fm_upload_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let Some(fm) = self.active_file_manager_mut() else {
            return;
        };
        let remote_dir = fm.current_path.clone();
        for local_path in paths {
            let tid = fm.alloc_transfer_id();
            let cancel = Arc::new(AtomicBool::new(false));
            fm.transfer_cancels.insert(tid, cancel.clone());
            if let Some(handle) = &fm.handle {
                if let Err(e) = handle.send_cmd(FileCommand::Upload {
                    transfer_id: tid,
                    local_path,
                    remote_dir: remote_dir.clone(),
                    cancel,
                }) {
                    fm.status_banner = Some((e, true));
                    break;
                }
            }
        }
    }

    pub fn fm_trigger_download_selected(&mut self) {
        let entries = self
            .active_file_manager()
            .map(|fm| fm.selected_entries())
            .unwrap_or_default();
        if entries.is_empty() {
            let lang = self.hosts_doc.settings.language;
            if let Some(fm) = self.active_file_manager_mut() {
                fm.status_banner = Some((
                    tr(
                        lang,
                        "Выберите файл или папку для скачивания",
                        "Select a file or folder to download",
                    )
                    .to_string(),
                    false,
                ));
            }
            return;
        }
        let lang = self.hosts_doc.settings.language;
        let default_dir = self
            .active_file_manager()
            .map(|fm| fm.last_download_dir.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let mut dlg =
            rfd::FileDialog::new().set_title(tr(lang, "Куда сохранить", "Save to folder"));
        if default_dir.exists() {
            dlg = dlg.set_directory(&default_dir);
        }
        let Some(local_dir) = dlg.pick_folder() else {
            return;
        };
        if let Some(fm) = self.active_file_manager_mut() {
            fm.last_download_dir = local_dir.clone();
            for entry in entries {
                let tid = fm.alloc_transfer_id();
                let cancel = Arc::new(AtomicBool::new(false));
                fm.transfer_cancels.insert(tid, cancel.clone());
                if let Some(handle) = &fm.handle {
                    if let Err(e) = handle.send_cmd(FileCommand::Download {
                        transfer_id: tid,
                        remote_path: entry.path,
                        is_dir: entry.kind == EntryKind::Directory,
                        local_dir: local_dir.clone(),
                        cancel,
                    }) {
                        fm.status_banner = Some((e, true));
                        break;
                    }
                }
            }
        }
    }

    pub fn fm_download_entry(&mut self, entry: RemoteEntry, pick_folder: bool) {
        let lang = self.hosts_doc.settings.language;
        let default_dir = self
            .active_file_manager()
            .map(|fm| fm.last_download_dir.clone())
            .unwrap_or_else(|| PathBuf::from("."));

        let local_dir = if pick_folder {
            let title = tr(lang, "Куда сохранить", "Save to folder");
            let mut dlg = rfd::FileDialog::new().set_title(title);
            if default_dir.exists() {
                dlg = dlg.set_directory(&default_dir);
            }
            match dlg.pick_folder() {
                Some(dir) => dir,
                None => return,
            }
        } else {
            default_dir
        };

        let Some(fm) = self.active_file_manager_mut() else {
            return;
        };
        fm.last_download_dir = local_dir.clone();
        let tid = fm.alloc_transfer_id();
        let cancel = Arc::new(AtomicBool::new(false));
        fm.transfer_cancels.insert(tid, cancel.clone());
        if let Some(handle) = &fm.handle {
            if let Err(e) = handle.send_cmd(FileCommand::Download {
                transfer_id: tid,
                remote_path: entry.path,
                is_dir: entry.kind == EntryKind::Directory,
                local_dir,
                cancel,
            }) {
                fm.status_banner = Some((e, true));
            }
        }
    }

    pub fn fm_open_mkdir_prompt(&mut self) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = None;
            fm.prompt = Some(FilePromptModal {
                kind: FilePromptKind::NewFolder,
                input: TextInput::default(),
                error: None,
            });
            self.focused_input = Some(InputFieldId::FilePromptInput);
            self.caret_visible = true;
            self.caret_blink_time = Instant::now();
        }
    }

    pub fn fm_open_rename_prompt(&mut self, entry: RemoteEntry) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = None;
            let mut input = TextInput::new(&entry.name);
            input.select_all();
            fm.prompt = Some(FilePromptModal {
                kind: FilePromptKind::Rename {
                    old_path: entry.path,
                    old_name: entry.name,
                },
                input,
                error: None,
            });
            self.focused_input = Some(InputFieldId::FilePromptInput);
            self.caret_visible = true;
            self.caret_blink_time = Instant::now();
        }
    }

    pub fn fm_open_chmod_prompt(&mut self, entry: RemoteEntry) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = None;
            let initial = entry
                .permissions
                .map(|m| format!("{:03o}", m & 0o777))
                .unwrap_or_else(|| "644".into());
            let mut input = TextInput::new(initial);
            input.select_all();
            fm.prompt = Some(FilePromptModal {
                kind: FilePromptKind::Chmod {
                    path: entry.path,
                    name: entry.name,
                },
                input,
                error: None,
            });
            self.focused_input = Some(InputFieldId::FilePromptInput);
            self.caret_visible = true;
            self.caret_blink_time = Instant::now();
        }
    }

    pub fn fm_open_delete_prompt(&mut self, entry: RemoteEntry) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = None;
            fm.prompt = Some(FilePromptModal {
                kind: FilePromptKind::ConfirmDelete {
                    path: entry.path,
                    name: entry.name,
                    is_dir: entry.kind == EntryKind::Directory,
                },
                input: TextInput::default(),
                error: None,
            });
            self.focused_input = None;
        }
    }

    pub fn fm_open_delete_selected_prompt(&mut self) {
        let entries = self
            .active_file_manager()
            .map(|fm| fm.selected_entries())
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        if entries.len() == 1 {
            self.fm_open_delete_prompt(entries.into_iter().next().unwrap());
            return;
        }
        let items: Vec<(String, String, bool)> = entries
            .into_iter()
            .map(|e| (e.path, e.name, e.kind == EntryKind::Directory))
            .collect();
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = None;
            fm.prompt = Some(FilePromptModal {
                kind: FilePromptKind::ConfirmDeleteMany { items },
                input: TextInput::default(),
                error: None,
            });
            self.focused_input = None;
        }
    }

    pub fn fm_submit_prompt(&mut self) {
        let lang = self.hosts_doc.settings.language;
        let Some(fm) = self.active_file_manager_mut() else {
            return;
        };
        let Some(prompt) = fm.prompt.clone() else {
            return;
        };
        let current_dir = fm.current_path.clone();
        let val = prompt.input.text.trim().to_string();

        let cmd = match prompt.kind {
            FilePromptKind::NewFolder => {
                if val.is_empty() || val.contains('/') {
                    if let Some(p) = &mut fm.prompt {
                        p.error = Some(
                            tr(
                                lang,
                                "Введите корректное имя папки (без /)",
                                "Enter a valid folder name (without /)",
                            )
                            .to_string(),
                        );
                    }
                    return;
                }
                vec![FileCommand::Mkdir {
                    path: join_remote_path(&current_dir, &val),
                }]
            }
            FilePromptKind::Rename { old_path, .. } => {
                if val.is_empty() || val.contains('/') {
                    if let Some(p) = &mut fm.prompt {
                        p.error = Some(
                            tr(
                                lang,
                                "Введите корректное новое имя",
                                "Enter a valid new name",
                            )
                            .to_string(),
                        );
                    }
                    return;
                }
                let parent = parent_remote_path(&old_path);
                vec![FileCommand::Rename {
                    old_path,
                    new_path: join_remote_path(&parent, &val),
                }]
            }
            FilePromptKind::Chmod { path, .. } => {
                let parsed = u32::from_str_radix(&val, 8);
                match parsed {
                    Ok(mode) if mode <= 0o7777 => vec![FileCommand::Chmod { path, mode }],
                    _ => {
                        if let Some(p) = &mut fm.prompt {
                            p.error = Some(
                                tr(
                                    lang,
                                    "Укажите права в восьмеричном формате, например 644 или 755",
                                    "Enter octal mode, e.g. 644 or 755",
                                )
                                .to_string(),
                            );
                        }
                        return;
                    }
                }
            }
            FilePromptKind::ConfirmDelete { path, is_dir, .. } => {
                vec![FileCommand::Delete { path, is_dir }]
            }
            FilePromptKind::ConfirmDeleteMany { items } => items
                .into_iter()
                .map(|(path, _, is_dir)| FileCommand::Delete { path, is_dir })
                .collect(),
        };

        fm.prompt = None;
        self.focused_input = None;
        if let Some(fm) = self.active_file_manager_mut() {
            if let Some(handle) = &fm.handle {
                for c in cmd {
                    if let Err(e) = handle.send_cmd(c) {
                        fm.status_banner = Some((e, true));
                        break;
                    }
                }
            }
        }
    }

    pub fn fm_cancel_transfer(&mut self, transfer_id: u64) {
        if let Some(fm) = self.active_file_manager_mut() {
            if let Some(flag) = fm.transfer_cancels.get(&transfer_id) {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn fm_clear_finished_transfers(&mut self) {
        if let Some(fm) = self.active_file_manager_mut() {
            fm.transfers
                .retain(|t| matches!(t.state, TransferState::Queued | TransferState::Running));
        }
    }

    pub fn fm_open_context_menu(&mut self, x: f64, y: f64, entry: RemoteEntry, w: f64, h: f64) {
        let menu_w = 190.0;
        let menu_h = 158.0;
        let cx = x.min(w - menu_w - 8.0).max(8.0);
        let cy = y.min(h - menu_h - 8.0).max(8.0);
        if let Some(fm) = self.active_file_manager_mut() {
            fm.context_menu = Some(FileContextMenu {
                x: cx,
                y: cy,
                entry_path: entry.path,
                entry_name: entry.name,
                is_dir: entry.kind == EntryKind::Directory,
                permissions: entry.permissions,
            });
        }
    }

    pub fn fm_handle_context_action(&mut self, action: FileContextAction) {
        let menu = self
            .active_file_manager_mut()
            .and_then(|fm| fm.context_menu.take());
        let Some(menu) = menu else {
            return;
        };
        let entry = RemoteEntry {
            name: menu.entry_name,
            path: menu.entry_path,
            kind: if menu.is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            size: 0,
            permissions: menu.permissions,
            permissions_str: String::new(),
            modified: None,
            owner: String::new(),
        };
        match action {
            FileContextAction::OpenOrDownload => {
                if menu.is_dir {
                    self.fm_navigate(entry.path, true);
                } else {
                    self.fm_download_entry(entry, true);
                }
            }
            FileContextAction::EditInEditor => {
                self.fm_edit_remote_file(entry);
            }
            FileContextAction::CopyPath => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(entry.path.clone());
                }
                let lang = self.hosts_doc.settings.language;
                if let Some(fm) = self.active_file_manager_mut() {
                    fm.status_banner = Some((
                        format!(
                            "{}: {}",
                            tr(lang, "Путь скопирован", "Path copied"),
                            entry.path
                        ),
                        false,
                    ));
                }
            }
            FileContextAction::Rename => self.fm_open_rename_prompt(entry),
            FileContextAction::Chmod => self.fm_open_chmod_prompt(entry),
            FileContextAction::Delete => self.fm_open_delete_prompt(entry),
        }
    }

    pub(super) fn handle_file_event(&mut self, ev: FileEvent) {
        match ev {
            FileEvent::Connected {
                session_id,
                protocol,
                initial_path,
                entries,
            } => {
                self.pending_connections.remove(&session_id);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    tab.status = format!("🟢 Connected ({})", protocol.label());
                    if let Some(fm) = &mut tab.file_manager {
                        fm.protocol = protocol;
                        fm.current_path = initial_path.clone();
                        fm.path_input.set(initial_path);
                        fm.entries = entries;
                        fm.loading = false;
                        fm.status_banner = None;
                    }
                }
            }
            FileEvent::Disconnected { session_id, error } => {
                self.pending_connections.remove(&session_id);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.handle = None;
                        fm.loading = false;
                        if let Some(ref err) = error {
                            fm.status_banner = Some((err.clone(), true));
                        }
                    }
                    tab.status = match error {
                        Some(err) => format!("🔴 Ошибка: {err}"),
                        None => "⚪ Отключено".into(),
                    };
                }
            }
            FileEvent::DirListed {
                session_id,
                path,
                entries,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.current_path = path.clone();
                        fm.path_input.set(path);
                        fm.entries = entries;
                        fm.loading = false;
                        fm.scroll_offset = 0;
                    }
                }
            }
            FileEvent::OpSuccess {
                session_id,
                message,
                refresh_path,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.status_banner = Some((message, false));
                        if let Some(path) = refresh_path {
                            if let Some(handle) = &fm.handle {
                                let _ = handle.send_cmd(FileCommand::ListDir { path });
                            }
                        }
                    }
                }
            }
            FileEvent::OpError { session_id, error } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.loading = false;
                        fm.status_banner = Some((error, true));
                    }
                }
            }
            FileEvent::TransferStarted {
                session_id,
                transfer_id,
                direction,
                file_name,
                local_path,
                remote_path,
                total,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.transfers.insert(
                            0,
                            TransferItem {
                                id: transfer_id,
                                direction,
                                file_name,
                                local_path,
                                remote_path,
                                transferred: 0,
                                total,
                                speed_bps: 0.0,
                                state: TransferState::Running,
                                started_at: Instant::now(),
                            },
                        );
                        if fm.transfers.len() > 20 {
                            fm.transfers.truncate(20);
                        }
                    }
                }
            }
            FileEvent::TransferProgress {
                session_id,
                transfer_id,
                transferred,
                total,
                speed_bps,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        if let Some(item) = fm.transfers.iter_mut().find(|t| t.id == transfer_id) {
                            item.transferred = transferred;
                            item.total = total;
                            item.speed_bps = speed_bps;
                        }
                    }
                }
            }
            FileEvent::TransferFinished {
                session_id,
                transfer_id,
                state,
                refresh_dir,
            } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == session_id) {
                    if let Some(fm) = &mut tab.file_manager {
                        fm.transfer_cancels.remove(&transfer_id);
                        if let Some(item) = fm.transfers.iter_mut().find(|t| t.id == transfer_id) {
                            if matches!(state, TransferState::Completed) && item.total > 0 {
                                item.transferred = item.total;
                            }
                            item.state = state.clone();
                        }
                        if let TransferState::Failed(ref err) = state {
                            fm.status_banner = Some((err.clone(), true));
                        }
                        if let Some(dir) = refresh_dir {
                            if dir == fm.current_path {
                                if let Some(handle) = &fm.handle {
                                    let _ = handle.send_cmd(FileCommand::ListDir { path: dir });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(name: &str, kind: EntryKind, size: u64) -> RemoteEntry {
        RemoteEntry {
            name: name.to_string(),
            path: format!("/var/{name}"),
            kind,
            size,
            permissions: Some(0o644),
            permissions_str: "-rw-r--r--".into(),
            modified: Some(1_700_000_000),
            owner: "root".into(),
        }
    }

    #[test]
    fn file_manager_filtering_sorting_and_hidden() {
        let mut fm = FileManagerState::new(HostProtocol::Sftp);
        fm.current_path = "/var".into();
        fm.entries = vec![
            sample_entry(".env", EntryKind::File, 128),
            sample_entry("zeta.log", EntryKind::File, 5000),
            sample_entry("alpha.txt", EntryKind::File, 100),
            sample_entry("backups", EntryKind::Directory, 4096),
        ];

        // Hidden files excluded by default; directories always come first
        let vis = fm.visible_entries();
        assert_eq!(vis.len(), 3);
        assert_eq!(vis[0].name, "backups");
        assert_eq!(vis[1].name, "alpha.txt");
        assert_eq!(vis[2].name, "zeta.log");

        // Toggle hidden shows .env
        fm.show_hidden = true;
        assert_eq!(fm.visible_entries().len(), 4);

        // Sort by size descending (directory still stays on top!)
        fm.toggle_sort(FileSortBy::Size);
        fm.toggle_sort(FileSortBy::Size);
        let vis_sz = fm.visible_entries();
        assert_eq!(vis_sz[0].name, "backups");
        assert_eq!(vis_sz[1].name, "zeta.log");
        assert_eq!(vis_sz[2].name, ".env");
        assert_eq!(vis_sz[3].name, "alpha.txt");

        // Filter works case-insensitively and removes `..` row
        fm.filter_input.set("ZETA");
        assert!(!fm.has_parent_row());
        let vis_f = fm.visible_entries();
        assert_eq!(vis_f.len(), 1);
        assert_eq!(vis_f[0].name, "zeta.log");
    }

    #[test]
    fn add_host_modal_protocol_switch_updates_defaults() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = AppState::new(rt.handle().clone()).unwrap();
        app.open_add_host_dialog();
        assert_eq!(app.add_host_modal.protocol, HostProtocol::Ssh);
        assert_eq!(app.add_host_modal.port.text, "22");

        app.set_add_host_protocol(HostProtocol::Ftp);
        assert_eq!(app.add_host_modal.port.text, "21");
        assert_eq!(app.add_host_modal.auth_mode, AuthModeChoice::Password);
        assert!(!app.add_host_modal.use_jump_host);

        app.set_add_host_protocol(HostProtocol::Sftp);
        assert_eq!(app.add_host_modal.port.text, "22");
    }

    #[test]
    fn file_manager_hit_testing_matches_layout() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = AppState::new(rt.handle().clone()).unwrap();
        let mut fm = FileManagerState::new(HostProtocol::Sftp);
        fm.current_path = "/srv".into();
        fm.loading = false;
        fm.entries = vec![sample_entry("app.conf", EntryKind::File, 2048)];

        app.tabs.push(SessionTab {
            id: "fm-tab".into(),
            title: "Server [SFTP]".into(),
            host_address: "127.0.0.1:22".into(),
            username: "root".into(),
            terminal: Terminal::new(80, 24, 100),
            handle: None,
            file_manager: Some(fm),
            status: "🟢 Connected (SFTP)".into(),
            host_id: None,
            host_config: None,
        });
        app.active_tab = 0;

        let w = 1120.0;
        let h = 720.0;
        let layout = FileManagerLayout::compute(
            app.sidebar_width,
            app.header_height,
            w - app.sidebar_width,
            h - app.header_height - app.footer_height,
            false,
            false,
            true,
            0,
            true,
        );

        let _ = app.update_hover(layout.upload_btn.x + 10.0, layout.upload_btn.y + 10.0, w, h);
        assert_eq!(app.hover, HoverTarget::FmUpload);

        // Left side of path bar hits "/" breadcrumb; empty right area hits FmPathInput
        let _ = app.update_hover(layout.path_input.x + 10.0, layout.path_input.y + 10.0, w, h);
        assert_eq!(app.hover, HoverTarget::FmBreadcrumb(0));

        let _ = app.update_hover(
            layout.path_input.x + layout.path_input.w - 10.0,
            layout.path_input.y + 10.0,
            w,
            h,
        );
        assert_eq!(app.hover, HoverTarget::FmPathInput);

        // Row 0 is "..", row 1 is "app.conf"
        let row1_y = layout.list_area.y + layout.row_height + 10.0;
        let _ = app.update_hover(layout.col_name.x + 40.0, row1_y, w, h);
        assert_eq!(app.hover, HoverTarget::FmRow(1));

        // Inline download button on row 1
        let (dl_r, _, _) = layout.row_action_rects(layout.list_area.y + layout.row_height);
        let _ = app.update_hover(dl_r.x + 8.0, dl_r.y + 8.0, w, h);
        assert_eq!(app.hover, HoverTarget::FmRowDownload(1));
    }

    #[test]
    fn breadcrumbs_multiselect_and_eta_helpers() {
        let segs = breadcrumb_segments("/var/www/html");
        assert_eq!(
            segs,
            vec![
                ("/".into(), "/".into()),
                ("var".into(), "/var".into()),
                ("www".into(), "/var/www".into()),
                ("html".into(), "/var/www/html".into()),
            ]
        );
        assert_eq!(shell_single_quote("/tmp/it's here"), "'/tmp/it'\\''s here'");
        assert_eq!(
            crate::transfer::format_eta(500, 1500, 100.0).as_deref(),
            Some("~10s")
        );
        assert_eq!(
            crate::transfer::format_eta(0, 9000, 100.0).as_deref(),
            Some("~1m 30s")
        );

        let mut fm = FileManagerState::new(HostProtocol::Sftp);
        fm.current_path = "/srv".into();
        fm.entries = vec![
            sample_entry("a.txt", EntryKind::File, 10),
            sample_entry("b.txt", EntryKind::File, 20),
            sample_entry("c.txt", EntryKind::File, 30),
        ];
        // Row 0 is "..", rows 1..=3 are files
        fm.select_row(1, false, false);
        assert_eq!(fm.selected_entries().len(), 1);
        fm.select_row(3, false, true); // Shift+Click range 1..=3
        assert_eq!(fm.selected_entries().len(), 3);
        fm.select_row(2, true, false); // Cmd+Click toggle off row 2
        assert_eq!(fm.selected_entries().len(), 2);
        fm.select_all();
        assert_eq!(fm.selected_entries().len(), 3);
    }
}
