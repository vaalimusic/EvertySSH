use chrono::{DateTime, Local};
use everty_ui::{Color, IconId, LogicalPoint, LogicalPx, LogicalRect, PaintBuilder};

use crate::app::{
    AppState, FileContextAction, FileManagerLayout, FileManagerState, FilePromptKind, FileSortBy,
    HoverTarget, InputFieldId, RectF, SessionTab,
};
use crate::config::HostProtocol;
use crate::i18n::tr;
use crate::transfer::{
    format_eta, format_size, format_speed, EntryKind, TransferDirection, TransferState,
};
use crate::ui::{
    StyleId, UiRenderer, ICON_ALERT_ID, ICON_CLOSE_ID, ICON_DOWNLOAD_ID, ICON_EDIT_ID, ICON_EYE_ID,
    ICON_EYE_OFF_ID, ICON_FILE_ID, ICON_FOLDER_ID, ICON_FOLDER_PLUS_ID, ICON_HOME_ID, ICON_LEFT_ID,
    ICON_LINK_ID, ICON_REFRESH_ID, ICON_RIGHT_ID, ICON_STAR_ID, ICON_TERM_ID, ICON_TRASH_ID,
    ICON_UPLOAD_ID, ICON_UP_ID,
};

fn to_lr(r: RectF) -> LogicalRect {
    LogicalRect::from_xywh(r.x, r.y, r.w, r.h)
}

fn format_timestamp(ts: Option<i64>) -> String {
    let Some(secs) = ts else {
        return "—".to_string();
    };
    DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%d.%m.%Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".to_string())
}

impl UiRenderer {
    #[allow(clippy::too_many_arguments)]
    pub fn render_file_manager(
        &mut self,
        builder: &mut PaintBuilder,
        app: &AppState,
        tab_idx: usize,
        tab: &SessionTab,
        fm: &FileManagerState,
        is_active_panel: bool,
        term_rect: LogicalRect,
        accent_mint: Color,
        accent_emerald: Color,
        card_border: Color,
        text_main: Color,
        text_dim: Color,
        text_muted: Color,
        bg_app: Color,
    ) {
        let lang = app.hosts_doc.settings.language;
        let is_disconnected = fm.handle.is_none() && !fm.loading;
        let bookmarks: Vec<String> = tab
            .host_id
            .as_ref()
            .and_then(|hid| app.hosts_doc.hosts.iter().find(|h| &h.id == hid))
            .map(|h| h.bookmarks.clone())
            .unwrap_or_default();
        let is_bookmarked = bookmarks.iter().any(|b| b == &fm.current_path);

        let layout = FileManagerLayout::compute(
            term_rect.origin.x.0,
            term_rect.origin.y.0,
            term_rect.size.width.0,
            term_rect.size.height.0,
            fm.status_banner.is_some(),
            !bookmarks.is_empty(),
            fm.protocol != HostProtocol::Ftp,
            fm.transfers.len(),
            is_disconnected,
        );

        builder.fill_rect(term_rect, bg_app, 0.0);

        // 1. Top Toolbar
        builder.fill_rect(to_lr(layout.toolbar), Color::rgba(13, 21, 39, 250), 0.0);
        builder.stroke_rect(
            LogicalRect::from_xywh(
                layout.toolbar.x,
                layout.toolbar.y + layout.toolbar.h - 1.0,
                layout.toolbar.w,
                1.0,
            ),
            card_border,
            1.0,
            0.0,
        );

        let draw_icon_btn = |b: &mut PaintBuilder,
                             rect: RectF,
                             icon: IconId,
                             hovered: bool,
                             enabled: bool,
                             active: bool| {
            let bg = if active {
                Color::rgba(45, 212, 191, 220)
            } else if hovered && enabled {
                Color::rgba(30, 48, 80, 240)
            } else {
                Color::rgba(18, 29, 52, 210)
            };
            let border = if active || (hovered && enabled) {
                accent_mint
            } else {
                card_border
            };
            let ic = if active {
                Color::rgba(8, 13, 25, 255)
            } else if !enabled {
                Color::rgba(70, 86, 112, 160)
            } else if hovered {
                accent_mint
            } else {
                text_main
            };
            b.fill_rect(to_lr(rect), bg, 5.0);
            b.stroke_rect(to_lr(rect), border, 1.0, 5.0);
            b.icon(
                icon,
                LogicalRect::from_xywh(rect.x + (rect.w - 14.0) / 2.0, rect.y + 6.0, 14.0, 14.0),
                ic,
            );
        };

        draw_icon_btn(
            builder,
            layout.back_btn,
            ICON_LEFT_ID,
            is_active_panel && app.hover == HoverTarget::FmBack,
            !fm.history_back.is_empty(),
            false,
        );
        draw_icon_btn(
            builder,
            layout.fwd_btn,
            ICON_RIGHT_ID,
            is_active_panel && app.hover == HoverTarget::FmForward,
            !fm.history_forward.is_empty(),
            false,
        );
        draw_icon_btn(
            builder,
            layout.up_btn,
            ICON_UP_ID,
            is_active_panel && app.hover == HoverTarget::FmUp,
            fm.current_path != "/",
            false,
        );
        draw_icon_btn(
            builder,
            layout.home_btn,
            ICON_HOME_ID,
            is_active_panel && app.hover == HoverTarget::FmHome,
            fm.handle.is_some(),
            false,
        );
        draw_icon_btn(
            builder,
            layout.refresh_btn,
            ICON_REFRESH_ID,
            is_active_panel && app.hover == HoverTarget::FmRefresh,
            fm.handle.is_some(),
            false,
        );

        // Protocol pill badge (SFTP sky-blue / FTP amber)
        let (badge_bg, badge_fg, badge_border) = match fm.protocol {
            HostProtocol::Ftp => (
                Color::rgba(56, 38, 14, 240),
                Color::rgba(251, 191, 36, 255),
                Color::rgba(251, 191, 36, 150),
            ),
            _ => (
                Color::rgba(14, 42, 68, 240),
                Color::rgba(56, 189, 248, 255),
                Color::rgba(56, 189, 248, 150),
            ),
        };
        if layout.proto_badge.x + layout.proto_badge.w < layout.upload_btn.x - 8.0 {
            builder.fill_rect(to_lr(layout.proto_badge), badge_bg, 4.0);
            builder.stroke_rect(to_lr(layout.proto_badge), badge_border, 1.0, 4.0);
            let proto_txt = self.shape_cached(fm.protocol.label(), StyleId::Small, None);
            let pw = proto_txt.metrics.size.width.0;
            builder.text(
                LogicalPoint::new(
                    layout.proto_badge.x + (layout.proto_badge.w - pw) / 2.0,
                    layout.proto_badge.y + 3.5,
                ),
                proto_txt,
                badge_fg,
            );
        }

        // Bookmark Star button & Open Terminal Here (>_) button
        if let Some(bm_r) = layout.bookmark_btn {
            let bm_h = is_active_panel && app.hover == HoverTarget::FmBookmarkToggle;
            let bm_bg = if is_bookmarked {
                Color::rgba(56, 42, 14, 240)
            } else if bm_h {
                Color::rgba(30, 48, 80, 240)
            } else {
                Color::rgba(18, 29, 52, 210)
            };
            let bm_border = if is_bookmarked || bm_h {
                Color::rgba(251, 191, 36, 220)
            } else {
                card_border
            };
            let bm_ic = if is_bookmarked || bm_h {
                Color::rgba(251, 191, 36, 255)
            } else {
                text_dim
            };
            builder.fill_rect(to_lr(bm_r), bm_bg, 5.0);
            builder.stroke_rect(to_lr(bm_r), bm_border, 1.0, 5.0);
            builder.icon(
                ICON_STAR_ID,
                LogicalRect::from_xywh(bm_r.x + 7.0, bm_r.y + 6.0, 14.0, 14.0),
                bm_ic,
            );
        }

        if let Some(tr_r) = layout.open_term_btn {
            let tr_h = is_active_panel && app.hover == HoverTarget::FmOpenTerminal;
            builder.fill_rect(
                to_lr(tr_r),
                if tr_h {
                    accent_mint
                } else {
                    Color::rgba(18, 29, 52, 210)
                },
                5.0,
            );
            builder.stroke_rect(
                to_lr(tr_r),
                if tr_h { accent_mint } else { card_border },
                1.0,
                5.0,
            );
            builder.icon(
                ICON_TERM_ID,
                LogicalRect::from_xywh(tr_r.x + 7.0, tr_r.y + 6.0, 14.0, 14.0),
                if tr_h {
                    Color::rgba(8, 13, 25, 255)
                } else {
                    accent_mint
                },
            );
        }

        // Right toolbar action buttons
        let is_up_hover = is_active_panel && app.hover == HoverTarget::FmUpload;
        builder.fill_rect(
            to_lr(layout.upload_btn),
            if is_up_hover {
                accent_emerald
            } else {
                accent_mint
            },
            5.0,
        );
        if layout.compact_toolbar {
            builder.icon(
                ICON_UPLOAD_ID,
                LogicalRect::from_xywh(
                    layout.upload_btn.x + 9.0,
                    layout.upload_btn.y + 6.0,
                    14.0,
                    14.0,
                ),
                Color::rgba(8, 13, 25, 255),
            );
        } else {
            builder.icon(
                ICON_UPLOAD_ID,
                LogicalRect::from_xywh(
                    layout.upload_btn.x + 9.0,
                    layout.upload_btn.y + 6.0,
                    14.0,
                    14.0,
                ),
                Color::rgba(8, 13, 25, 255),
            );
            let up_lbl = self.shape_cached(tr(lang, "Загрузить", "Upload"), StyleId::Small, None);
            builder.text(
                LogicalPoint::new(layout.upload_btn.x + 27.0, layout.upload_btn.y + 5.5),
                up_lbl,
                Color::rgba(8, 13, 25, 255),
            );
        }

        // Download button
        let is_dl_hover = is_active_panel && app.hover == HoverTarget::FmDownload;
        builder.fill_rect(
            to_lr(layout.download_btn),
            if is_dl_hover {
                Color::rgba(30, 48, 80, 240)
            } else {
                Color::rgba(18, 29, 52, 220)
            },
            5.0,
        );
        builder.stroke_rect(
            to_lr(layout.download_btn),
            if is_dl_hover {
                accent_mint
            } else {
                card_border
            },
            1.0,
            5.0,
        );
        builder.icon(
            ICON_DOWNLOAD_ID,
            LogicalRect::from_xywh(
                layout.download_btn.x + 9.0,
                layout.download_btn.y + 6.0,
                14.0,
                14.0,
            ),
            if is_dl_hover { accent_mint } else { text_main },
        );
        if !layout.compact_toolbar {
            let dl_lbl = self.shape_cached(tr(lang, "Скачать", "Download"), StyleId::Small, None);
            builder.text(
                LogicalPoint::new(layout.download_btn.x + 27.0, layout.download_btn.y + 5.5),
                dl_lbl,
                if is_dl_hover { accent_mint } else { text_main },
            );
        }

        // New Folder button
        let is_mk_hover = is_active_panel && app.hover == HoverTarget::FmMkdir;
        builder.fill_rect(
            to_lr(layout.mkdir_btn),
            if is_mk_hover {
                Color::rgba(30, 48, 80, 240)
            } else {
                Color::rgba(18, 29, 52, 220)
            },
            5.0,
        );
        builder.stroke_rect(
            to_lr(layout.mkdir_btn),
            if is_mk_hover {
                accent_mint
            } else {
                card_border
            },
            1.0,
            5.0,
        );
        builder.icon(
            ICON_FOLDER_PLUS_ID,
            LogicalRect::from_xywh(
                layout.mkdir_btn.x + 9.0,
                layout.mkdir_btn.y + 6.0,
                14.0,
                14.0,
            ),
            if is_mk_hover {
                accent_mint
            } else {
                Color::rgba(251, 191, 36, 240)
            },
        );
        if !layout.compact_toolbar {
            let mk_lbl = self.shape_cached(tr(lang, "+ Папка", "+ Folder"), StyleId::Small, None);
            builder.text(
                LogicalPoint::new(layout.mkdir_btn.x + 27.0, layout.mkdir_btn.y + 5.5),
                mk_lbl,
                if is_mk_hover { accent_mint } else { text_main },
            );
        }

        // Toggle Hidden button
        draw_icon_btn(
            builder,
            layout.hidden_btn,
            if fm.show_hidden {
                ICON_EYE_ID
            } else {
                ICON_EYE_OFF_ID
            },
            is_active_panel && app.hover == HoverTarget::FmToggleHidden,
            true,
            fm.show_hidden,
        );

        // 2. Path Bar (Clickable Breadcrumbs or Editable Input) + Quick Filter Bar
        builder.fill_rect(
            to_lr(layout.path_bar_area),
            Color::rgba(11, 18, 34, 250),
            0.0,
        );
        let path_focused = is_active_panel && app.focused_input == Some(InputFieldId::FilePath);
        let path_hover = is_active_panel && app.hover == HoverTarget::FmPathInput;
        if path_focused {
            self.draw_input_box(
                builder,
                &fm.path_input,
                to_lr(layout.path_input),
                true,
                path_hover,
                "/",
                false,
                app.caret_visible,
                accent_mint,
                card_border,
                text_main,
                text_muted,
            );
        } else {
            builder.fill_rect(to_lr(layout.path_input), Color::rgba(20, 32, 58, 255), 4.0);
            builder.stroke_rect(
                to_lr(layout.path_input),
                if path_hover {
                    Color::rgba(45, 212, 191, 140)
                } else {
                    card_border
                },
                1.0,
                4.0,
            );
            builder.push_clip(to_lr(layout.path_input));
            let crumbs = layout.breadcrumb_rects(&fm.current_path);
            let total_crumbs = crumbs.len();
            for (idx, (label, _full, cr)) in crumbs.into_iter().enumerate() {
                let is_last = idx + 1 == total_crumbs;
                let is_ch = is_active_panel && app.hover == HoverTarget::FmBreadcrumb(idx);
                if is_ch {
                    builder.fill_rect(to_lr(cr), Color::rgba(32, 54, 88, 255), 4.0);
                } else if is_last {
                    builder.fill_rect(to_lr(cr), Color::rgba(24, 44, 72, 220), 4.0);
                }
                let cl = self.shape_clamped_cached(
                    &label,
                    if is_last {
                        StyleId::SansBold
                    } else {
                        StyleId::Small
                    },
                    LogicalPx((cr.w - 8.0).max(12.0)),
                    1,
                );
                builder.text(
                    LogicalPoint::new(cr.x + 6.0, cr.y + if is_last { 3.0 } else { 4.5 }),
                    cl,
                    if is_ch || is_last {
                        accent_mint
                    } else {
                        text_main
                    },
                );
                if !is_last {
                    let sep = self.shape_cached("›", StyleId::Small, None);
                    builder.text(
                        LogicalPoint::new(cr.x + cr.w + 2.0, cr.y + 4.0),
                        sep,
                        text_muted,
                    );
                }
            }
            let _ = builder.pop_clip();
        }

        let filter_focused = is_active_panel && app.focused_input == Some(InputFieldId::FileFilter);
        let filter_hover = is_active_panel && app.hover == HoverTarget::FmFilterInput;
        self.draw_input_box(
            builder,
            &fm.filter_input,
            to_lr(layout.filter_input),
            filter_focused,
            filter_hover,
            tr(lang, "Фильтр файлов...", "Filter files..."),
            false,
            app.caret_visible && filter_focused,
            accent_mint,
            card_border,
            text_main,
            text_muted,
        );

        // 2.5 Bookmarks Bar (if host has pinned paths)
        if let Some(bm_bar) = layout.bookmarks_bar {
            builder.fill_rect(to_lr(bm_bar), Color::rgba(11, 18, 34, 240), 0.0);
            for (idx, (bm_path, pill_r)) in layout
                .bookmark_pill_rects(&bookmarks)
                .into_iter()
                .enumerate()
            {
                let is_cur = bm_path == fm.current_path;
                let is_h = is_active_panel && app.hover == HoverTarget::FmBookmarkJump(idx);
                builder.fill_rect(
                    to_lr(pill_r),
                    if is_cur {
                        Color::rgba(46, 36, 16, 240)
                    } else if is_h {
                        Color::rgba(28, 44, 72, 240)
                    } else {
                        Color::rgba(18, 29, 52, 220)
                    },
                    4.0,
                );
                builder.stroke_rect(
                    to_lr(pill_r),
                    if is_cur || is_h {
                        Color::rgba(251, 191, 36, 190)
                    } else {
                        card_border
                    },
                    1.0,
                    4.0,
                );
                builder.icon(
                    ICON_STAR_ID,
                    LogicalRect::from_xywh(pill_r.x + 5.0, pill_r.y + 4.0, 11.0, 11.0),
                    Color::rgba(251, 191, 36, 240),
                );
                let label = if bm_path == "/" {
                    "/".to_string()
                } else {
                    bm_path.rsplit('/').next().unwrap_or(&bm_path).to_string()
                };
                let bl = self.shape_clamped_cached(
                    &label,
                    StyleId::Small,
                    LogicalPx((pill_r.w - 22.0).max(12.0)),
                    1,
                );
                builder.text(
                    LogicalPoint::new(pill_r.x + 19.0, pill_r.y + 2.5),
                    bl,
                    if is_cur || is_h {
                        Color::rgba(251, 191, 36, 255)
                    } else {
                        text_dim
                    },
                );
            }
        }

        // 3. Optional Status Toast Strip
        if let (Some((msg, is_err)), Some(sb_rect)) = (&fm.status_banner, layout.status_bar) {
            let (bg, border, fg) = if *is_err {
                (
                    Color::rgba(56, 18, 28, 240),
                    Color::rgba(239, 68, 68, 160),
                    Color::rgba(252, 165, 165, 255),
                )
            } else {
                (
                    Color::rgba(14, 46, 44, 240),
                    Color::rgba(45, 212, 191, 150),
                    accent_mint,
                )
            };
            builder.fill_rect(to_lr(sb_rect), bg, 4.0);
            builder.stroke_rect(to_lr(sb_rect), border, 1.0, 4.0);
            let msg_l = self.shape_clamped_cached(
                msg,
                StyleId::Small,
                LogicalPx((sb_rect.w - 36.0).max(20.0)),
                1,
            );
            builder.text(
                LogicalPoint::new(sb_rect.x + 10.0, sb_rect.y + 4.5),
                msg_l,
                fg,
            );

            if let Some(close_r) = layout.status_close_btn {
                let ch = is_active_panel && app.hover == HoverTarget::FmStatusClose;
                builder.icon(
                    ICON_CLOSE_ID,
                    LogicalRect::from_xywh(close_r.x + 3.0, close_r.y + 3.0, 12.0, 12.0),
                    if ch { text_main } else { fg },
                );
            }
        }

        // 4. Sortable Table Header
        builder.fill_rect(
            to_lr(layout.table_header),
            Color::rgba(14, 23, 42, 255),
            0.0,
        );
        builder.stroke_rect(
            LogicalRect::from_xywh(
                layout.table_header.x,
                layout.table_header.y + layout.table_header.h - 1.0,
                layout.table_header.w,
                1.0,
            ),
            card_border,
            1.0,
            0.0,
        );

        let sort_suffix = |col: FileSortBy| -> &'static str {
            if fm.sort_by == col {
                if fm.sort_asc {
                    " ▲"
                } else {
                    " ▼"
                }
            } else {
                ""
            }
        };

        let name_hdr = format!(
            "{}{}",
            tr(lang, "Имя", "Name"),
            sort_suffix(FileSortBy::Name)
        );
        let is_name_h = is_active_panel && app.hover == HoverTarget::FmSort(FileSortBy::Name);
        let name_hl = self.shape_cached(&name_hdr, StyleId::Small, None);
        builder.text(
            LogicalPoint::new(layout.col_name.x + 8.0, layout.col_name.y + 6.5),
            name_hl,
            if is_name_h || fm.sort_by == FileSortBy::Name {
                accent_mint
            } else {
                text_dim
            },
        );

        let size_hdr = format!(
            "{}{}",
            tr(lang, "Размер", "Size"),
            sort_suffix(FileSortBy::Size)
        );
        let is_size_h = is_active_panel && app.hover == HoverTarget::FmSort(FileSortBy::Size);
        let size_hl = self.shape_cached(&size_hdr, StyleId::Small, None);
        builder.text(
            LogicalPoint::new(layout.col_size.x + 4.0, layout.col_size.y + 6.5),
            size_hl,
            if is_size_h || fm.sort_by == FileSortBy::Size {
                accent_mint
            } else {
                text_dim
            },
        );

        if let Some(perms_col) = layout.col_perms {
            let p_hl = self.shape_cached(tr(lang, "Права", "Perms"), StyleId::Small, None);
            builder.text(
                LogicalPoint::new(perms_col.x + 4.0, perms_col.y + 6.5),
                p_hl,
                text_dim,
            );
        }

        if let Some(mod_col) = layout.col_modified {
            let mod_hdr = format!(
                "{}{}",
                tr(lang, "Изменён", "Modified"),
                sort_suffix(FileSortBy::Modified)
            );
            let is_mod_h =
                is_active_panel && app.hover == HoverTarget::FmSort(FileSortBy::Modified);
            let mod_hl = self.shape_cached(&mod_hdr, StyleId::Small, None);
            builder.text(
                LogicalPoint::new(mod_col.x + 4.0, mod_col.y + 6.5),
                mod_hl,
                if is_mod_h || fm.sort_by == FileSortBy::Modified {
                    accent_mint
                } else {
                    text_dim
                },
            );
        }

        // 5. File List Viewport
        builder.push_clip(to_lr(layout.list_area));

        let entries = fm.visible_entries();
        let has_parent = fm.has_parent_row();
        let total_rows = entries.len() + usize::from(has_parent);

        if fm.loading && total_rows == 0 {
            let load_txt = self.shape_cached(
                tr(lang, "Загрузка каталога...", "Loading directory..."),
                StyleId::Sans,
                None,
            );
            builder.text(
                LogicalPoint::new(layout.list_area.x + 24.0, layout.list_area.y + 24.0),
                load_txt,
                accent_mint,
            );
        } else if total_rows == 0 {
            let empty_msg = if fm.filter_input.text.trim().is_empty() {
                tr(
                    lang,
                    "Папка пуста — перетащите файлы сюда или нажмите «Загрузить»",
                    "Folder is empty — drop files here or click Upload",
                )
            } else {
                tr(lang, "Ничего не найдено по фильтру", "No matching files")
            };
            let emp_l = self.shape_cached(empty_msg, StyleId::Sans, None);
            builder.text(
                LogicalPoint::new(layout.list_area.x + 24.0, layout.list_area.y + 24.0),
                emp_l,
                text_muted,
            );
        } else {
            let start = fm.scroll_offset.min(total_rows.saturating_sub(1));
            let end = (start + layout.visible_rows + 1).min(total_rows);
            for abs_row in start..end {
                let rel = abs_row - start;
                let row_y = layout.list_area.y + (rel as f64) * layout.row_height;
                let row_rect = LogicalRect::from_xywh(
                    layout.list_area.x + 4.0,
                    row_y + 1.0,
                    (layout.list_area.w - 8.0).max(20.0),
                    layout.row_height - 2.0,
                );

                let is_selected = fm.is_row_selected(abs_row);
                let is_row_hover = is_active_panel
                    && matches!(
                        app.hover,
                        HoverTarget::FmRow(r)
                            | HoverTarget::FmRowDownload(r)
                            | HoverTarget::FmRowRename(r)
                            | HoverTarget::FmRowDelete(r)
                            if r == abs_row
                    );

                if is_selected {
                    builder.fill_rect(row_rect, Color::rgba(22, 46, 72, 240), 4.0);
                    builder.stroke_rect(row_rect, Color::rgba(45, 212, 191, 160), 1.0, 4.0);
                    builder.fill_rect(
                        LogicalRect::from_xywh(
                            row_rect.origin.x.0,
                            row_rect.origin.y.0 + 3.0,
                            3.0,
                            row_rect.size.height.0 - 6.0,
                        ),
                        accent_mint,
                        1.5,
                    );
                } else if is_row_hover {
                    builder.fill_rect(row_rect, Color::rgba(20, 34, 60, 220), 4.0);
                } else if abs_row % 2 == 1 {
                    builder.fill_rect(row_rect, Color::rgba(11, 19, 36, 150), 2.0);
                }

                if has_parent && abs_row == 0 {
                    builder.icon(
                        ICON_FOLDER_ID,
                        LogicalRect::from_xywh(layout.col_name.x + 8.0, row_y + 7.0, 16.0, 16.0),
                        Color::rgba(251, 191, 36, 230),
                    );
                    let up_lbl = self.shape_cached("..", StyleId::SansBold, None);
                    builder.text(
                        LogicalPoint::new(layout.col_name.x + 30.0, row_y + 6.0),
                        up_lbl,
                        text_main,
                    );
                    let hint = self.shape_cached(
                        tr(lang, "На уровень вверх", "Parent directory"),
                        StyleId::Small,
                        None,
                    );
                    builder.text(
                        LogicalPoint::new(layout.col_size.x + 4.0, row_y + 7.5),
                        hint,
                        text_muted,
                    );
                    continue;
                }

                let entry_idx = if has_parent { abs_row - 1 } else { abs_row };
                let Some(entry) = entries.get(entry_idx) else {
                    continue;
                };

                let (icon_id, icon_color) = match entry.kind {
                    EntryKind::Directory => (ICON_FOLDER_ID, Color::rgba(251, 191, 36, 250)),
                    EntryKind::Symlink => (ICON_LINK_ID, Color::rgba(56, 189, 248, 240)),
                    EntryKind::File => (ICON_FILE_ID, Color::rgba(148, 163, 184, 230)),
                };
                builder.icon(
                    icon_id,
                    LogicalRect::from_xywh(layout.col_name.x + 8.0, row_y + 7.0, 16.0, 16.0),
                    icon_color,
                );

                // Leave room for inline action buttons when hovered
                let actions_reserve = if is_row_hover { 86.0 } else { 8.0 };
                let name_max_w = (layout.col_name.w
                    - 36.0
                    - if layout.col_modified.is_none() && layout.col_perms.is_none() {
                        actions_reserve
                    } else {
                        8.0
                    })
                .max(30.0);
                let name_l = self.shape_clamped_cached(
                    &entry.name,
                    if entry.kind == EntryKind::Directory {
                        StyleId::SansBold
                    } else {
                        StyleId::Sans
                    },
                    LogicalPx(name_max_w),
                    1,
                );
                builder.text(
                    LogicalPoint::new(layout.col_name.x + 30.0, row_y + 6.0),
                    name_l,
                    if entry.kind == EntryKind::Directory {
                        text_main
                    } else {
                        Color::rgba(226, 232, 240, 255)
                    },
                );

                if !is_row_hover {
                    let size_str = if entry.kind == EntryKind::Directory {
                        "—".to_string()
                    } else {
                        format_size(entry.size)
                    };
                    let size_l = self.shape_cached(&size_str, StyleId::Small, None);
                    builder.text(
                        LogicalPoint::new(layout.col_size.x + 4.0, row_y + 7.5),
                        size_l,
                        text_dim,
                    );

                    if let Some(perms_col) = layout.col_perms {
                        let p_l = self.shape_cached(&entry.permissions_str, StyleId::Mono, None);
                        builder.text(
                            LogicalPoint::new(perms_col.x + 4.0, row_y + 6.0),
                            p_l,
                            text_muted,
                        );
                    }

                    if let Some(mod_col) = layout.col_modified {
                        let m_str = format_timestamp(entry.modified);
                        let m_l = self.shape_cached(&m_str, StyleId::Small, None);
                        builder.text(
                            LogicalPoint::new(mod_col.x + 4.0, row_y + 7.5),
                            m_l,
                            text_muted,
                        );
                    }
                } else {
                    // Still render size on wide layouts
                    if layout.col_modified.is_some() {
                        let size_str = if entry.kind == EntryKind::Directory {
                            "—".to_string()
                        } else {
                            format_size(entry.size)
                        };
                        let size_l = self.shape_cached(&size_str, StyleId::Small, None);
                        builder.text(
                            LogicalPoint::new(layout.col_size.x + 4.0, row_y + 7.5),
                            size_l,
                            text_dim,
                        );
                    }

                    // Inline 1-click hover buttons: Download, Rename, Delete
                    let (dl_r, ren_r, del_r) = layout.row_action_rects(row_y);

                    let dl_h = app.hover == HoverTarget::FmRowDownload(abs_row);
                    builder.fill_rect(
                        to_lr(dl_r),
                        if dl_h {
                            accent_mint
                        } else {
                            Color::rgba(20, 42, 68, 240)
                        },
                        4.0,
                    );
                    builder.stroke_rect(to_lr(dl_r), accent_mint, 1.0, 4.0);
                    builder.icon(
                        ICON_DOWNLOAD_ID,
                        LogicalRect::from_xywh(dl_r.x + 4.0, dl_r.y + 4.0, 14.0, 14.0),
                        if dl_h {
                            Color::rgba(8, 13, 25, 255)
                        } else {
                            accent_mint
                        },
                    );

                    let ren_h = app.hover == HoverTarget::FmRowRename(abs_row);
                    builder.fill_rect(
                        to_lr(ren_r),
                        if ren_h {
                            Color::rgba(56, 189, 248, 255)
                        } else {
                            Color::rgba(18, 36, 62, 240)
                        },
                        4.0,
                    );
                    builder.stroke_rect(to_lr(ren_r), Color::rgba(56, 189, 248, 170), 1.0, 4.0);
                    builder.icon(
                        ICON_EDIT_ID,
                        LogicalRect::from_xywh(ren_r.x + 4.0, ren_r.y + 4.0, 14.0, 14.0),
                        if ren_h {
                            Color::rgba(8, 13, 25, 255)
                        } else {
                            Color::rgba(125, 211, 252, 255)
                        },
                    );

                    let del_h = app.hover == HoverTarget::FmRowDelete(abs_row);
                    builder.fill_rect(
                        to_lr(del_r),
                        if del_h {
                            Color::rgba(239, 68, 68, 255)
                        } else {
                            Color::rgba(46, 20, 30, 240)
                        },
                        4.0,
                    );
                    builder.stroke_rect(to_lr(del_r), Color::rgba(248, 113, 113, 170), 1.0, 4.0);
                    builder.icon(
                        ICON_TRASH_ID,
                        LogicalRect::from_xywh(del_r.x + 4.0, del_r.y + 4.0, 14.0, 14.0),
                        if del_h {
                            Color::rgba(255, 255, 255, 255)
                        } else {
                            Color::rgba(248, 113, 113, 240)
                        },
                    );
                }
            }
        }

        let _ = builder.pop_clip();

        // 5.5 Scrollbar
        builder.fill_rect(
            to_lr(layout.scrollbar_track),
            Color::rgba(14, 22, 38, 120),
            3.0,
        );
        if total_rows > layout.visible_rows {
            let thumb = layout.scrollbar_thumb_rect(total_rows, fm.scroll_offset);
            let is_thumb_h = is_active_panel
                && (app.hover == HoverTarget::FmScrollbarThumb || app.is_dragging_fm_scrollbar);
            builder.fill_rect(
                to_lr(thumb),
                if is_thumb_h {
                    accent_mint
                } else {
                    Color::rgba(100, 116, 139, 170)
                },
                3.0,
            );
        }

        // 6. Live Transfer Queue Drawer
        if let Some(drawer) = layout.transfer_drawer {
            builder.fill_rect(to_lr(drawer), Color::rgba(12, 20, 38, 255), 0.0);
            builder.stroke_rect(
                LogicalRect::from_xywh(drawer.x, drawer.y, drawer.w, 1.0),
                accent_mint,
                1.0,
                0.0,
            );
            let title = format!(
                "{} ({})",
                tr(lang, "Передачи", "Transfers"),
                fm.transfers.len()
            );
            let t_l = self.shape_cached(&title, StyleId::Small, None);
            builder.text(
                LogicalPoint::new(drawer.x + 12.0, drawer.y + 6.0),
                t_l,
                accent_mint,
            );

            if let Some(clear_r) = layout.transfer_clear_btn {
                let ch = is_active_panel && app.hover == HoverTarget::FmTransferClear;
                builder.fill_rect(
                    to_lr(clear_r),
                    if ch {
                        Color::rgba(30, 48, 80, 240)
                    } else {
                        Color::rgba(18, 29, 52, 220)
                    },
                    4.0,
                );
                builder.stroke_rect(
                    to_lr(clear_r),
                    if ch { accent_mint } else { card_border },
                    1.0,
                    4.0,
                );
                let cl_l =
                    self.shape_cached(tr(lang, "Очистить", "Clear done"), StyleId::Small, None);
                builder.text(
                    LogicalPoint::new(clear_r.x + 12.0, clear_r.y + 2.5),
                    cl_l,
                    if ch { accent_mint } else { text_dim },
                );
            }

            for (idx, tr_item) in fm
                .transfers
                .iter()
                .take(layout.visible_transfers)
                .enumerate()
            {
                let ry = layout.transfer_rows_y + (idx as f64) * layout.transfer_row_h;
                let dir_icon = match tr_item.direction {
                    TransferDirection::Upload => ICON_UPLOAD_ID,
                    TransferDirection::Download => ICON_DOWNLOAD_ID,
                };
                let dir_color = match tr_item.direction {
                    TransferDirection::Upload => accent_mint,
                    TransferDirection::Download => Color::rgba(56, 189, 248, 255),
                };
                builder.icon(
                    dir_icon,
                    LogicalRect::from_xywh(drawer.x + 12.0, ry + 7.0, 14.0, 14.0),
                    dir_color,
                );

                let name_w = (drawer.w * 0.28).clamp(90.0, 220.0);
                let fn_l = self.shape_clamped_cached(
                    &tr_item.file_name,
                    StyleId::Small,
                    LogicalPx(name_w),
                    1,
                );
                builder.text(
                    LogicalPoint::new(drawer.x + 32.0, ry + 6.5),
                    fn_l,
                    text_main,
                );

                // Progress Bar
                let bar_x = drawer.x + 38.0 + name_w;
                let info_w = 185.0;
                let bar_w = (drawer.x + drawer.w - info_w - bar_x - 40.0).max(50.0);
                let bar_rect = LogicalRect::from_xywh(bar_x, ry + 9.0, bar_w, 10.0);
                builder.fill_rect(bar_rect, Color::rgba(20, 32, 58, 255), 5.0);
                let pct = tr_item.progress();
                let fill_color = match tr_item.state {
                    TransferState::Completed => accent_emerald,
                    TransferState::Failed(_) => Color::rgba(239, 68, 68, 255),
                    TransferState::Cancelled => Color::rgba(148, 163, 184, 200),
                    _ => accent_mint,
                };
                let fill_w = (bar_w * pct as f64).max(if pct > 0.0 { 4.0 } else { 0.0 });
                if fill_w > 0.0 {
                    builder.fill_rect(
                        LogicalRect::from_xywh(bar_x, ry + 9.0, fill_w, 10.0),
                        fill_color,
                        5.0,
                    );
                }

                // Speed + ETA / Status label
                let info_str = match &tr_item.state {
                    TransferState::Running | TransferState::Queued => {
                        let eta_part =
                            format_eta(tr_item.transferred, tr_item.total, tr_item.speed_bps)
                                .map(|e| format!(" • {e}"))
                                .unwrap_or_default();
                        format!(
                            "{}% • {}{eta_part}",
                            (pct * 100.0).round() as u32,
                            format_speed(tr_item.speed_bps)
                        )
                    }
                    TransferState::Completed => {
                        format!(
                            "✓ {} ({})",
                            tr(lang, "Готово", "Done"),
                            format_size(tr_item.total.max(tr_item.transferred))
                        )
                    }
                    TransferState::Cancelled => tr(lang, "Отменено", "Cancelled").to_string(),
                    TransferState::Failed(_) => tr(lang, "Ошибка", "Failed").to_string(),
                };
                let info_l =
                    self.shape_clamped_cached(&info_str, StyleId::Small, LogicalPx(info_w), 1);
                builder.text(
                    LogicalPoint::new(bar_x + bar_w + 10.0, ry + 6.5),
                    info_l,
                    fill_color,
                );

                // Cancel button for active transfer
                if matches!(
                    tr_item.state,
                    TransferState::Running | TransferState::Queued
                ) {
                    let cancel_r = layout.transfer_cancel_rect(idx);
                    let is_ch =
                        is_active_panel && app.hover == HoverTarget::FmTransferCancel(tr_item.id);
                    builder.fill_rect(
                        to_lr(cancel_r),
                        if is_ch {
                            Color::rgba(239, 68, 68, 230)
                        } else {
                            Color::rgba(25, 38, 65, 220)
                        },
                        4.0,
                    );
                    builder.icon(
                        ICON_CLOSE_ID,
                        LogicalRect::from_xywh(cancel_r.x + 4.0, cancel_r.y + 4.0, 12.0, 12.0),
                        text_main,
                    );
                }
            }
        }

        // 7. Disconnected Reconnect Banner
        if is_disconnected {
            let term_x = term_rect.origin.x.0;
            let term_y = term_rect.origin.y.0;
            let term_w = term_rect.size.width.0;
            let term_h = term_rect.size.height.0;
            let banner_rect =
                LogicalRect::from_xywh(term_x + 8.0, term_y + term_h - 44.0, term_w - 16.0, 38.0);
            let is_error = tab.status.contains("🔴") || tab.status.contains("Ошибка");
            builder.fill_rect(banner_rect, Color::rgba(18, 29, 52, 245), 6.0);
            builder.stroke_rect(
                banner_rect,
                if is_error {
                    Color::rgba(239, 68, 68, 150)
                } else {
                    Color::rgba(45, 212, 191, 130)
                },
                1.2,
                6.0,
            );

            let close_btn_w = if term_w >= 480.0 { 92.0 } else { 32.0 };
            let close_x = term_x + term_w - 12.0 - close_btn_w;
            let close_rect =
                LogicalRect::from_xywh(close_x, term_y + term_h - 39.0, close_btn_w, 28.0);
            builder.fill_rect(
                close_rect,
                if app.hover == HoverTarget::TerminalCloseTab(tab_idx) {
                    Color::rgba(40, 58, 92, 240)
                } else {
                    Color::rgba(25, 38, 65, 220)
                },
                5.0,
            );
            builder.stroke_rect(close_rect, card_border, 1.0, 5.0);
            if term_w >= 480.0 {
                builder.icon(
                    ICON_CLOSE_ID,
                    LogicalRect::from_xywh(close_x + 8.0, term_y + term_h - 32.0, 14.0, 14.0),
                    text_muted,
                );
                let cl = self.shape_cached(tr(lang, "Закрыть", "Close"), StyleId::Sans, None);
                builder.text(
                    LogicalPoint::new(close_x + 26.0, term_y + term_h - 34.0),
                    cl,
                    text_main,
                );
            } else {
                builder.icon(
                    ICON_CLOSE_ID,
                    LogicalRect::from_xywh(close_x + 9.0, term_y + term_h - 32.0, 14.0, 14.0),
                    text_main,
                );
            }

            let (recon_btn_w, recon_label) = if term_w >= 540.0 {
                (180.0, Some(tr(lang, "Переподключиться", "Reconnect")))
            } else if term_w >= 360.0 {
                (105.0, Some(tr(lang, "Повторить", "Retry")))
            } else {
                (32.0, None)
            };
            let recon_x = close_x - 6.0 - recon_btn_w;
            let recon_rect =
                LogicalRect::from_xywh(recon_x, term_y + term_h - 39.0, recon_btn_w, 28.0);
            builder.fill_rect(
                recon_rect,
                if app.hover == HoverTarget::TerminalReconnect(tab_idx) {
                    accent_emerald
                } else {
                    accent_mint
                },
                5.0,
            );
            builder.icon(
                ICON_REFRESH_ID,
                LogicalRect::from_xywh(recon_x + 8.0, term_y + term_h - 33.0, 16.0, 16.0),
                Color::rgba(8, 13, 25, 255),
            );
            if let Some(rl) = recon_label {
                let lbl = self.shape_cached(rl, StyleId::SansBold, None);
                builder.text(
                    LogicalPoint::new(recon_x + 28.0, term_y + term_h - 34.0),
                    lbl,
                    Color::rgba(8, 13, 25, 255),
                );
            }

            builder.icon(
                if is_error {
                    ICON_ALERT_ID
                } else {
                    ICON_REFRESH_ID
                },
                LogicalRect::from_xywh(term_x + 18.0, term_y + term_h - 34.0, 18.0, 18.0),
                if is_error {
                    Color::rgba(248, 113, 113, 240)
                } else {
                    accent_mint
                },
            );
            let clean_status = tab.status.trim_start_matches(|c: char| {
                c == '🔴' || c == '🟢' || c == '⚪' || c == '🟡' || c == ' '
            });
            let max_sw = (recon_x - (term_x + 42.0) - 8.0).max(20.0);
            let sl =
                self.shape_clamped_cached(clean_status, StyleId::SansBold, LogicalPx(max_sw), 1);
            builder.text(
                LogicalPoint::new(term_x + 42.0, term_y + term_h - 33.0),
                sl,
                text_main,
            );
        }

        // 8. Drag & Drop Overlay
        if is_active_panel && fm.drag_hovering {
            builder.fill_rect(term_rect, Color::rgba(8, 22, 42, 210), 0.0);
            let box_rect = LogicalRect::from_xywh(
                term_rect.origin.x.0 + 24.0,
                term_rect.origin.y.0 + 24.0,
                (term_rect.size.width.0 - 48.0).max(120.0),
                (term_rect.size.height.0 - 48.0).max(80.0),
            );
            builder.stroke_rect(box_rect, accent_mint, 2.0, 10.0);
            let msg = format!(
                "{} {}",
                tr(
                    lang,
                    "Отпустите файлы для загрузки в",
                    "Drop files to upload to"
                ),
                fm.current_path
            );
            let drop_l = self.shape_cached(&msg, StyleId::Title, None);
            let dw = drop_l.metrics.size.width.0;
            builder.icon(
                ICON_UPLOAD_ID,
                LogicalRect::from_xywh(
                    term_rect.origin.x.0 + term_rect.size.width.0 / 2.0 - 18.0,
                    term_rect.origin.y.0 + term_rect.size.height.0 / 2.0 - 36.0,
                    36.0,
                    36.0,
                ),
                accent_mint,
            );
            builder.text(
                LogicalPoint::new(
                    term_rect.origin.x.0 + (term_rect.size.width.0 - dw) / 2.0,
                    term_rect.origin.y.0 + term_rect.size.height.0 / 2.0 + 12.0,
                ),
                drop_l,
                text_main,
            );
        }

        // 9. Right-click File Context Menu
        if is_active_panel {
            if let Some(cm) = &fm.context_menu {
                let menu_w = 205.0;
                let item_h = 30.0;
                let mut items = vec![(
                    FileContextAction::OpenOrDownload,
                    if cm.is_dir {
                        tr(lang, "Открыть папку", "Open folder")
                    } else {
                        tr(lang, "Скачать файл", "Download file")
                    },
                    if cm.is_dir {
                        ICON_FOLDER_ID
                    } else {
                        ICON_DOWNLOAD_ID
                    },
                    accent_mint,
                )];
                if !cm.is_dir {
                    items.push((
                        FileContextAction::EditInEditor,
                        tr(lang, "Редактировать (авто)", "Edit in editor (auto)"),
                        ICON_EDIT_ID,
                        accent_emerald,
                    ));
                }
                items.extend([
                    (
                        FileContextAction::CopyPath,
                        tr(lang, "Копировать путь", "Copy path"),
                        ICON_FILE_ID,
                        text_main,
                    ),
                    (
                        FileContextAction::Rename,
                        tr(lang, "Переименовать", "Rename"),
                        ICON_EDIT_ID,
                        Color::rgba(125, 211, 252, 255),
                    ),
                    (
                        FileContextAction::Chmod,
                        tr(lang, "Права (chmod)", "Permissions (chmod)"),
                        ICON_EYE_ID,
                        Color::rgba(251, 191, 36, 255),
                    ),
                    (
                        FileContextAction::Delete,
                        tr(lang, "Удалить", "Delete"),
                        ICON_TRASH_ID,
                        Color::rgba(248, 113, 113, 255),
                    ),
                ]);
                let menu_h = (items.len() as f64) * item_h + 8.0;
                let mrect = LogicalRect::from_xywh(cm.x, cm.y, menu_w, menu_h);
                builder.fill_rect(mrect, Color::rgba(15, 25, 48, 252), 6.0);
                builder.stroke_rect(mrect, accent_mint, 1.2, 6.0);

                for (i, (act, label, icon_id, ic_col)) in items.iter().enumerate() {
                    let iy = cm.y + 4.0 + (i as f64) * item_h;
                    let is_h = app.hover == HoverTarget::FmContextAction(*act);
                    if is_h {
                        builder.fill_rect(
                            LogicalRect::from_xywh(cm.x + 4.0, iy, menu_w - 8.0, item_h - 2.0),
                            Color::rgba(28, 48, 82, 255),
                            4.0,
                        );
                    }
                    builder.icon(
                        *icon_id,
                        LogicalRect::from_xywh(cm.x + 12.0, iy + 7.0, 14.0, 14.0),
                        *ic_col,
                    );
                    let l = self.shape_cached(label, StyleId::Sans, None);
                    builder.text(
                        LogicalPoint::new(cm.x + 34.0, iy + 5.5),
                        l,
                        if matches!(act, FileContextAction::Delete) {
                            Color::rgba(252, 165, 165, 255)
                        } else {
                            text_main
                        },
                    );
                }
            }
        }
    }

    /// Renders active File Manager prompt modal (New Folder, Rename, Chmod, Confirm Delete)
    /// centered over the entire window.
    #[allow(clippy::too_many_arguments)]
    pub fn render_file_prompt_modal(
        &mut self,
        builder: &mut PaintBuilder,
        app: &AppState,
        w: f64,
        h: f64,
        accent_mint: Color,
        card_border: Color,
        text_main: Color,
        text_dim: Color,
        text_muted: Color,
    ) {
        let Some(fm) = app.active_file_manager() else {
            return;
        };
        let Some(prompt) = &fm.prompt else {
            return;
        };
        let lang = app.hosts_doc.settings.language;

        builder.fill_rect(
            LogicalRect::from_xywh(0.0, 0.0, w, h),
            Color::rgba(0, 0, 0, 175),
            0.0,
        );

        let is_delete = matches!(
            prompt.kind,
            FilePromptKind::ConfirmDelete { .. } | FilePromptKind::ConfirmDeleteMany { .. }
        );
        let mw = 440.0f64.min(w - 40.0);
        let mh = if is_delete { 185.0 } else { 195.0 };
        let mx = (w - mw) / 2.0;
        let my = (h - mh) / 2.0;
        let mrect = LogicalRect::from_xywh(mx, my, mw, mh);

        builder.fill_rect(mrect, Color::rgba(14, 23, 42, 255), 8.0);
        builder.stroke_rect(
            mrect,
            if is_delete {
                Color::rgba(239, 68, 68, 220)
            } else {
                accent_mint
            },
            1.5,
            8.0,
        );

        let (title, subtitle, placeholder, confirm_label) = match &prompt.kind {
            FilePromptKind::NewFolder => (
                tr(lang, "Создать новую папку", "Create New Folder").to_string(),
                format!("{}: {}", tr(lang, "Каталог", "Directory"), fm.current_path),
                tr(lang, "Имя папки...", "Folder name..."),
                tr(lang, "Создать", "Create"),
            ),
            FilePromptKind::Rename { old_name, .. } => (
                tr(lang, "Переименовать", "Rename").to_string(),
                format!("{}: {old_name}", tr(lang, "Текущее имя", "Current name")),
                tr(lang, "Новое имя...", "New name..."),
                tr(lang, "Сохранить", "Save"),
            ),
            FilePromptKind::Chmod { name, .. } => (
                tr(lang, "Права доступа (chmod)", "Permissions (chmod)").to_string(),
                format!("{name} (644, 755, 600...)"),
                "644",
                tr(lang, "Применить", "Apply"),
            ),
            FilePromptKind::ConfirmDelete { name, is_dir, .. } => (
                tr(lang, "Подтвердить удаление", "Confirm Delete").to_string(),
                if *is_dir {
                    format!(
                        "{} «{name}»?",
                        tr(
                            lang,
                            "Безвозвратно удалить папку и всё содержимое",
                            "Permanently delete folder and all contents"
                        )
                    )
                } else {
                    format!(
                        "{} «{name}»?",
                        tr(lang, "Безвозвратно удалить файл", "Permanently delete file")
                    )
                },
                "",
                tr(lang, "Удалить", "Delete"),
            ),
            FilePromptKind::ConfirmDeleteMany { items } => (
                tr(lang, "Подтвердить удаление", "Confirm Delete").to_string(),
                format!(
                    "{} ({})?",
                    tr(
                        lang,
                        "Безвозвратно удалить выбранные объекты",
                        "Permanently delete selected items"
                    ),
                    items.len()
                ),
                "",
                tr(lang, "Удалить все", "Delete all"),
            ),
        };

        let tl = self.shape_cached(&title, StyleId::Title, None);
        builder.text(LogicalPoint::new(mx + 24.0, my + 18.0), tl, text_main);

        let sl = self.shape_clamped_cached(&subtitle, StyleId::Small, LogicalPx(mw - 48.0), 2);
        builder.text(LogicalPoint::new(mx + 24.0, my + 48.0), sl, text_dim);

        if !is_delete {
            let inp_rect = LogicalRect::from_xywh(mx + 24.0, my + 78.0, mw - 48.0, 32.0);
            let is_h = app.hover == HoverTarget::FmPromptInput;
            self.draw_input_box(
                builder,
                &prompt.input,
                inp_rect,
                true,
                is_h,
                placeholder,
                false,
                app.caret_visible,
                accent_mint,
                card_border,
                text_main,
                text_muted,
            );
        }

        if let Some(err) = &prompt.error {
            let el = self.shape_clamped_cached(err, StyleId::Small, LogicalPx(mw - 48.0), 1);
            builder.text(
                LogicalPoint::new(mx + 24.0, my + 116.0),
                el,
                Color::rgba(248, 113, 113, 255),
            );
        }

        let btn_y = my + mh - 48.0;
        let cancel_rect = LogicalRect::from_xywh(mx + mw - 230.0, btn_y, 104.0, 32.0);
        let is_cancel_h = app.hover == HoverTarget::FmPromptCancel;
        builder.fill_rect(
            cancel_rect,
            if is_cancel_h {
                Color::rgba(30, 48, 80, 255)
            } else {
                Color::rgba(20, 32, 58, 255)
            },
            5.0,
        );
        builder.stroke_rect(cancel_rect, card_border, 1.0, 5.0);
        let cancel_l = self.shape_cached(tr(lang, "Отмена", "Cancel"), StyleId::Sans, None);
        builder.text(
            LogicalPoint::new(mx + mw - 204.0, btn_y + 6.5),
            cancel_l,
            text_main,
        );

        let confirm_rect = LogicalRect::from_xywh(mx + mw - 118.0, btn_y, 94.0, 32.0);
        let is_ok_h = app.hover == HoverTarget::FmPromptConfirm;
        let ok_bg = if is_delete {
            if is_ok_h {
                Color::rgba(220, 38, 38, 255)
            } else {
                Color::rgba(239, 68, 68, 240)
            }
        } else if is_ok_h {
            Color::rgba(52, 211, 153, 255)
        } else {
            accent_mint
        };
        builder.fill_rect(confirm_rect, ok_bg, 5.0);
        let ok_l = self.shape_cached(confirm_label, StyleId::SansBold, None);
        let ok_w = ok_l.metrics.size.width.0;
        builder.text(
            LogicalPoint::new(confirm_rect.origin.x.0 + (94.0 - ok_w) / 2.0, btn_y + 6.5),
            ok_l,
            if is_delete {
                Color::rgba(255, 255, 255, 255)
            } else {
                Color::rgba(8, 13, 25, 255)
            },
        );
    }
}
