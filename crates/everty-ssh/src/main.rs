#![windows_subsystem = "windows"]

use everty_ui::{DpiScale, PhysicalSize};
use softbuffer::{Context, Surface};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize as WinitPhysicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Window, WindowAttributes, WindowId};

pub mod app;
pub mod backup;
pub mod config;
pub mod config_store;
pub mod db;
pub mod ftp;
pub mod i18n;
pub mod paste;
pub mod secrets;
pub mod sftp;
pub mod ssh;
pub mod terminal;
pub mod transfer;
pub mod ui;
pub mod ui_files;
pub mod updater;

use app::{
    open_browser_url, open_google_search, AppState, AuthModeChoice, ContextMenuItem, HoverTarget,
    InputFieldId, KeyAlgo, SettingsTab, TerminalSelection,
};
use ui::UiRenderer;

struct EvertySshApp {
    window: Option<Arc<Window>>,
    context: Option<Context<Arc<Window>>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    state: AppState,
    ui: UiRenderer,
    modifiers: ModifiersState,
    cursor_pos: (f64, f64),
    last_click_time: Instant,
    click_count: usize,
    last_render_size: (u32, u32),
    current_cursor: CursorIcon,
    last_update_status: updater::UpdateStatus,
}

impl EvertySshApp {
    fn new(tokio_handle: tokio::runtime::Handle) -> Result<Self, String> {
        let ui = UiRenderer::new();
        let mut state = AppState::new(tokio_handle)?;
        state.terminal_char_width = ui.mono_char_w;
        Ok(Self {
            window: None,
            context: None,
            surface: None,
            state,
            ui,
            modifiers: ModifiersState::default(),
            cursor_pos: (0.0, 0.0),
            last_click_time: Instant::now(),
            click_count: 0,
            last_render_size: (0, 0),
            current_cursor: CursorIcon::Default,
            last_update_status: updater::UpdateStatus::Idle,
        })
    }

    fn request_redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn resize_surface(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.last_render_size == (width, height) {
            return;
        }
        self.last_render_size = (width, height);

        if let Some(surface) = &mut self.surface {
            if let (Some(nz_w), Some(nz_h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) {
                let _ = surface.resize(nz_w, nz_h);
            }
        }
    }

    fn render(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };

        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        if self.last_render_size != (width, height) {
            self.resize_surface(width, height);
        }

        let Some(surface) = &mut self.surface else {
            return;
        };

        let scale_factor = window.scale_factor();
        let scale = DpiScale::new(scale_factor).unwrap_or_else(|_| DpiScale::new(1.0).unwrap());
        let phys_size = PhysicalSize::new(width as f64, height as f64);

        let logical_w = width as f64 / scale_factor;
        let logical_h = height as f64 / scale_factor;
        self.state.resize_terminals(logical_w, logical_h);

        if let Ok(pixels) = self.ui.render_frame(&self.state, scale, phys_size) {
            if let Ok(mut buffer) = surface.buffer_mut() {
                let dst_slice = buffer.as_mut();
                let count = dst_slice.len().min(pixels.len() / 4);
                let src_slice = &pixels[..count * 4];
                let dst_slice = &mut dst_slice[..count];

                let mut i = 0;
                let mut j = 0;
                while i + 16 <= src_slice.len() {
                    dst_slice[j] = ((src_slice[i] as u32) << 16)
                        | ((src_slice[i + 1] as u32) << 8)
                        | (src_slice[i + 2] as u32);
                    dst_slice[j + 1] = ((src_slice[i + 4] as u32) << 16)
                        | ((src_slice[i + 5] as u32) << 8)
                        | (src_slice[i + 6] as u32);
                    dst_slice[j + 2] = ((src_slice[i + 8] as u32) << 16)
                        | ((src_slice[i + 9] as u32) << 8)
                        | (src_slice[i + 10] as u32);
                    dst_slice[j + 3] = ((src_slice[i + 12] as u32) << 16)
                        | ((src_slice[i + 13] as u32) << 8)
                        | (src_slice[i + 14] as u32);
                    i += 16;
                    j += 4;
                }
                while i + 4 <= src_slice.len() {
                    dst_slice[j] = ((src_slice[i] as u32) << 16)
                        | ((src_slice[i + 1] as u32) << 8)
                        | (src_slice[i + 2] as u32);
                    i += 4;
                    j += 1;
                }
                let _ = buffer.present();
            }
        }
    }

    fn handle_mouse_click(&mut self, x: f64, y: f64) {
        let scale_factor = self
            .window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0);
        let logical_x = x / scale_factor;
        let logical_y = y / scale_factor;
        let win_size = self
            .window
            .as_ref()
            .map(|w| w.inner_size())
            .unwrap_or(WinitPhysicalSize::new(1120, 720));
        let w = (win_size.width as f64) / scale_factor;
        let h = (win_size.height as f64) / scale_factor;

        let now = Instant::now();
        if now.duration_since(self.last_click_time).as_millis() < 450 {
            self.click_count += 1;
        } else {
            self.click_count = 1;
        }
        self.last_click_time = now;
        let click_count = self.click_count;

        // Ensure hover state is updated right at click coordinates
        self.state.update_hover(logical_x, logical_y, w, h);

        if !matches!(
            self.state.hover,
            HoverTarget::SidebarSearchHost
                | HoverTarget::SidebarSearchSnippet
                | HoverTarget::SidebarSearchCommand
                | HoverTarget::InputContextMenu(_)
                | HoverTarget::FmPathInput
                | HoverTarget::FmFilterInput
                | HoverTarget::FmPromptInput
        ) {
            self.state.focused_input = None;
        }

        // Dismiss file context menu if clicked elsewhere
        if !matches!(self.state.hover, HoverTarget::FmContextAction(_)) {
            if let Some(fm) = self.state.active_file_manager_mut() {
                if fm.context_menu.is_some() {
                    fm.context_menu = None;
                    self.request_redraw();
                }
            }
        }

        // If context menu is open, handle clicks on it or dismiss
        if let HoverTarget::ContextMenu(item) = self.state.hover {
            match item {
                ContextMenuItem::Copy => {
                    self.state.copy_selection_to_clipboard();
                }
                ContextMenuItem::SearchGoogle => {
                    if let Some(text) = self.state.get_selected_text() {
                        open_google_search(&text);
                    }
                }
                ContextMenuItem::Paste => {
                    self.state.paste_clipboard_text();
                }
            }
            self.state.context_menu = None;
            self.request_redraw();
            return;
        }

        // Dismiss context menu if clicked elsewhere
        if self.state.context_menu.is_some() {
            self.state.context_menu = None;
            self.request_redraw();
        }

        match self.state.hover {
            HoverTarget::TerminalScrollbarThumb => {
                self.state.is_dragging_scrollbar = true;
                self.state.scrollbar_drag_start_y = logical_y;
                if let Some(tab) = self.state.tabs.get(self.state.active_tab) {
                    self.state.scrollbar_drag_start_offset = tab.terminal.scroll_offset();
                }
                self.request_redraw();
            }
            HoverTarget::TerminalScrollbarTrack => {
                if let Some(tab) = self.state.tabs.get_mut(self.state.active_tab) {
                    let scrollback_len = tab.terminal.scrollback_len();
                    if scrollback_len > 0 {
                        let header_h = self.state.header_height;
                        let sb_y = header_h + 6.0;
                        let sb_h = (h - header_h - self.state.footer_height - 12.0).max(20.0);
                        let rel_ratio = ((logical_y - sb_y) / sb_h).clamp(0.0, 1.0);
                        let target_offset =
                            ((1.0 - rel_ratio) * (scrollback_len as f64)).round() as usize;
                        tab.terminal.set_scroll_offset(target_offset);
                        self.request_redraw();
                    }
                }
            }
            HoverTarget::ContextMenu(_) => {}
            HoverTarget::SidebarSplitter => {
                self.state.is_dragging_sidebar = true;
                self.state.sidebar_drag_start_x = logical_x;
                self.state.sidebar_drag_start_width = self.state.sidebar_width;
            }
            HoverTarget::HostDeployKey(idx) => {
                self.state.open_key_tool_for_host(idx);
                self.request_redraw();
            }
            HoverTarget::ModalBrowseKey => {
                self.state.browse_key_file_for_add_modal();
                self.request_redraw();
            }
            HoverTarget::ModalGenerateKey => {
                self.state.open_key_tool_generator();
                self.request_redraw();
            }
            HoverTarget::ModalTogglePassword => {
                self.state.add_host_modal.show_password = !self.state.add_host_modal.show_password;
                self.request_redraw();
            }
            HoverTarget::KeyToolAlgo(algo) => {
                self.state.key_tool_modal.algo = algo;
                let def_name = match algo {
                    KeyAlgo::Ed25519 => "id_ed25519",
                    KeyAlgo::Rsa4096 => "id_rsa",
                };
                self.state.key_tool_modal.key_name.set(def_name);
                self.request_redraw();
            }
            HoverTarget::KeyToolField(idx) => {
                self.state.key_tool_modal.active_field = idx;
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let modal_w = 580.0f64.min(w - 40.0);
                let modal_x = (w - modal_w) / 2.0;
                let input_start_x = modal_x + 170.0;
                let fid = InputFieldId::KeyTool(idx);
                self.state
                    .handle_input_click(fid, logical_x, input_start_x, click_count);
                self.request_redraw();
            }
            HoverTarget::KeyToolGenerateBtn => {
                self.state.execute_key_generation();
                self.request_redraw();
            }
            HoverTarget::KeyToolCopyPubBtn => {
                if let Some(pub_key) = &self.state.key_tool_modal.generated_pub_key {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(pub_key.clone());
                    }
                    self.state.key_tool_modal.status_msg =
                        Some("✓ Публичный ключ скопирован в буфер!".into());
                }
                self.request_redraw();
            }
            HoverTarget::KeyToolSendTermBtn => {
                self.state.send_deploy_cmd_to_active_terminal();
                self.request_redraw();
            }
            HoverTarget::KeyToolCopyCmdBtn => {
                if let Some(pub_key) = &self.state.key_tool_modal.generated_pub_key {
                    let cmd = app::make_authorized_keys_cmd(pub_key);
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(cmd);
                    }
                    self.state.key_tool_modal.status_msg =
                        Some("✓ Команда скопирована в буфер!".into());
                }
                self.request_redraw();
            }
            HoverTarget::KeyToolBindHostBtn => {
                self.state.bind_generated_key_to_host();
                self.request_redraw();
            }
            HoverTarget::KeyToolCloseBtn => {
                self.state.key_tool_modal.is_open = false;
                self.request_redraw();
            }
            HoverTarget::TerminalArea => {
                if let Some(pos) = self.state.pos_from_coords(logical_x, logical_y) {
                    self.state
                        .set_active_selection(TerminalSelection::new(pos, pos));
                    self.state.is_mouse_selecting = true;
                    self.state.last_auto_scroll = Instant::now();
                    self.request_redraw();
                }
            }
            HoverTarget::ModalClose => {
                self.state.add_host_modal.is_open = false;
                self.request_redraw();
            }
            HoverTarget::ModalField(idx) => {
                self.state.add_host_modal.active_field = idx;
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let modal_w = 540.0f64.min(w - 40.0);
                let modal_x = (w - modal_w) / 2.0;
                let input_start_x = modal_x + 170.0;
                let fid = InputFieldId::AddHost(idx);
                self.state
                    .handle_input_click(fid, logical_x, input_start_x, click_count);
                self.request_redraw();
            }
            HoverTarget::ModalAuthMode(mode) => {
                self.state.add_host_modal.auth_mode = mode;
                self.request_redraw();
            }
            HoverTarget::ModalToggleJumpHost => {
                self.state.add_host_modal.use_jump_host = !self.state.add_host_modal.use_jump_host;
                if self.state.add_host_modal.use_jump_host
                    && self.state.add_host_modal.jump_host_id.is_none()
                {
                    let hosts = self.state.get_available_jump_hosts();
                    if let Some(first) = hosts.first() {
                        self.state.add_host_modal.jump_host_id = Some(first.id.clone());
                    }
                }
                self.request_redraw();
            }
            HoverTarget::ModalJumpHostPrev => {
                self.state.cycle_jump_host(false);
                self.request_redraw();
            }
            HoverTarget::ModalJumpHostNext => {
                self.state.cycle_jump_host(true);
                self.request_redraw();
            }
            HoverTarget::ModalSave => {
                self.state.save_host_from_modal(false);
                self.request_redraw();
            }
            HoverTarget::ModalConnect => {
                self.state.save_host_from_modal(true);
                self.request_redraw();
            }
            HoverTarget::PaletteItem(idx) => {
                self.state.selected_search_idx = idx;
                if let Some(cmd) = self.state.command_search_results.get(idx) {
                    let cmd_text = cmd.command.clone();
                    self.state.palette_open = false;
                    self.state
                        .open_confirm_run_modal(cmd_text, "Палитра команд (Ctrl+R)".into());
                }
                self.request_redraw();
            }
            HoverTarget::HeaderTab(i) => {
                self.state.select_tab(i);
                self.request_redraw();
            }
            HoverTarget::HeaderTabClose(i) => {
                self.state.active_tab = i;
                self.state.close_active_tab();
                self.request_redraw();
            }
            HoverTarget::HeaderAddBtn
            | HoverTarget::SidebarAddHostBtn
            | HoverTarget::WelcomeAdd => {
                self.state.open_add_host_dialog();
                self.request_redraw();
            }
            HoverTarget::HeaderSearchBtn => {
                self.state.palette_open = !self.state.palette_open;
                if self.state.palette_open {
                    self.state.refresh_command_search();
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();
                }
                self.request_redraw();
            }
            HoverTarget::SidebarNav(tab) => {
                self.state.sidebar_tab = tab;
                self.state.sidebar_scroll_offset = 0.0;
                self.request_redraw();
            }
            HoverTarget::SidebarSearchHost => {
                self.state.focused_input = Some(InputFieldId::HostSearch);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                self.state.handle_input_click(
                    InputFieldId::HostSearch,
                    logical_x,
                    22.0,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::SidebarSearchSnippet => {
                self.state.focused_input = Some(InputFieldId::SnippetSearch);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                self.state.handle_input_click(
                    InputFieldId::SnippetSearch,
                    logical_x,
                    22.0,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::SidebarSearchCommand => {
                self.state.focused_input = Some(InputFieldId::CommandSearch);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                self.state.handle_input_click(
                    InputFieldId::CommandSearch,
                    logical_x,
                    22.0,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::HostConnect(idx) => {
                if let Some(host) = self.state.hosts_doc.hosts.get(idx).cloned() {
                    self.state.connect_to_host(host);
                    self.request_redraw();
                }
            }
            HoverTarget::HostEdit(idx) => {
                self.state.open_edit_host_dialog(idx);
                self.request_redraw();
            }
            HoverTarget::HostDelete(idx) => {
                self.state.open_confirm_delete_host(idx);
                self.request_redraw();
            }
            HoverTarget::HostKeyModalAccept => {
                self.state.accept_host_key();
                self.request_redraw();
            }
            HoverTarget::HostKeyModalReject => {
                self.state.reject_host_key();
                self.request_redraw();
            }
            HoverTarget::HostKeyModalCopy => {
                if let Some(m) = &mut self.state.host_key_modal {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(m.fingerprint.clone());
                        m.copied_feedback = true;
                    }
                }
                self.request_redraw();
            }
            HoverTarget::ConfirmDeleteConfirm => {
                self.state.execute_confirm_delete_host();
                self.request_redraw();
            }
            HoverTarget::ConfirmDeleteCancel => {
                self.state.confirm_delete_modal = None;
                self.request_redraw();
            }
            HoverTarget::HeaderSettingsBtn => {
                self.state.open_settings_modal();
                self.request_redraw();
            }
            HoverTarget::HeaderLangBtn => {
                self.state.toggle_language();
                self.request_redraw();
            }
            HoverTarget::SettingsSetLanguage(lang) => {
                self.state.set_language(lang);
                self.request_redraw();
            }
            HoverTarget::SettingsClose => {
                self.state.settings_modal = None;
                self.request_redraw();
            }
            HoverTarget::SettingsTab(tab) => {
                if let Some(m) = &mut self.state.settings_modal {
                    m.active_tab = tab;
                    match tab {
                        SettingsTab::Security => {
                            let has_existing =
                                self.state.hosts_doc.settings.master_password_hash.is_some();
                            let init_sec = if has_existing { 0 } else { 1 };
                            m.active_security_field = init_sec;
                            self.state.focused_input =
                                Some(InputFieldId::SettingsSecurity(init_sec));
                        }
                        SettingsTab::General => {
                            self.state.focused_input =
                                Some(InputFieldId::SettingsGeneral(m.active_general_field));
                        }
                        _ => {
                            self.state.focused_input = None;
                        }
                    }
                }
                self.request_redraw();
            }
            HoverTarget::SettingsAboutLinkDesk => {
                open_browser_url("https://desk.everty.ru");
            }
            HoverTarget::SettingsAboutLinkEmail => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text("info@everty.ru");
                }
                open_browser_url("mailto:info@everty.ru");
            }
            HoverTarget::SettingsAboutLinkTelegram => {
                open_browser_url("https://t.me/Everty_web");
            }
            HoverTarget::SettingsAboutLinkGithub => {
                open_browser_url("https://github.com/vaalimusic/EvertySSH");
            }
            HoverTarget::SettingsAboutLinkDonate => {
                open_browser_url("https://pay.cloudtips.ru/p/8f8f4a60");
            }
            HoverTarget::SettingsCheckUpdate => {
                self.state.trigger_update_check();
                self.request_redraw();
            }
            HoverTarget::SettingsDownloadUpdate => {
                let url = if let updater::UpdateStatus::Available { release_url, .. } =
                    &*self.state.update_status.read()
                {
                    release_url.clone()
                } else {
                    "https://github.com/vaalimusic/EvertySSH/releases/latest".into()
                };
                open_browser_url(&url);
            }
            HoverTarget::SettingsSecurityField(idx) => {
                if let Some(m) = &mut self.state.settings_modal {
                    m.active_security_field = idx;
                }
                self.state.focused_input = Some(InputFieldId::SettingsSecurity(idx));
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let modal_w = 620.0f64.min(w - 40.0);
                let modal_x = (w - modal_w) / 2.0;
                let input_start_x = modal_x + 200.0;
                self.state.handle_input_click(
                    InputFieldId::SettingsSecurity(idx),
                    logical_x,
                    input_start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::SettingsGeneralField(idx) => {
                if let Some(m) = &mut self.state.settings_modal {
                    m.active_general_field = idx;
                }
                self.state.focused_input = Some(InputFieldId::SettingsGeneral(idx));
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let modal_w = 620.0f64.min(w - 40.0);
                let modal_x = (w - modal_w) / 2.0;
                let input_start_x = modal_x + 250.0;
                self.state.handle_input_click(
                    InputFieldId::SettingsGeneral(idx),
                    logical_x,
                    input_start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::SettingsSavePassword => {
                self.state.save_master_password();
                self.request_redraw();
            }
            HoverTarget::SettingsRemovePassword => {
                self.state.remove_master_password();
                self.request_redraw();
            }
            HoverTarget::SettingsExportJson => {
                self.state.export_backup_dialog();
                self.request_redraw();
            }
            HoverTarget::SettingsImportJson => {
                self.state.import_backup_dialog();
                self.request_redraw();
            }
            HoverTarget::SettingsImportSshConfig => {
                self.state.import_from_ssh_config();
                self.request_redraw();
            }
            HoverTarget::SettingsSaveGeneral => {
                self.state.save_general_settings();
                self.request_redraw();
            }
            HoverTarget::SettingsToggleHistory => {
                if let Some(modal) = &mut self.state.settings_modal {
                    modal.record_command_history = !modal.record_command_history;
                }
                self.request_redraw();
            }
            HoverTarget::SettingsBackupField(index) => {
                self.state.focused_input = Some(InputFieldId::SettingsBackup(index));
                let modal_w = 620.0f64.min(w - 40.0);
                let input_x = (w - modal_w) / 2.0 + 210.0;
                self.state.handle_input_click(
                    InputFieldId::SettingsBackup(index),
                    logical_x,
                    input_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::SettingsToggleConfirmDelete => {
                if let Some(m) = &mut self.state.settings_modal {
                    m.confirm_delete = !m.confirm_delete;
                }
                self.request_redraw();
            }
            HoverTarget::SettingsTogglePassword => {
                if let Some(m) = &mut self.state.settings_modal {
                    m.show_passwords = !m.show_passwords;
                }
                self.request_redraw();
            }
            HoverTarget::LockPasswordField => {
                self.state.focused_input = Some(InputFieldId::LockPassword);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                self.request_redraw();
            }
            HoverTarget::LockUnlockBtn => {
                self.state.try_unlock_app();
                self.request_redraw();
            }
            HoverTarget::HostCard(idx) => {
                self.state.selected_sidebar_item = idx;
                if click_count >= 2 {
                    if let Some(host) = self.state.hosts_doc.hosts.get(idx).cloned() {
                        self.state.connect_to_host(host);
                    }
                }
                self.request_redraw();
            }
            HoverTarget::SessionCard(idx) => {
                self.state.open_session_dashboard(idx);
                self.request_redraw();
            }
            HoverTarget::SessionDashboardClose => {
                self.state.session_dashboard_modal = None;
                self.request_redraw();
            }
            HoverTarget::SessionDashboardReconnect => {
                if let Some(dash) = &self.state.session_dashboard_modal {
                    let host_id = dash.session.host_id.clone();
                    let username = dash.session.username.clone();
                    let host_address = dash.session.host_address.clone();
                    if let Some(host) = dash.host.clone() {
                        self.state.connect_to_host(host);
                    } else if let Some(hid) = host_id {
                        if let Some(host) = self
                            .state
                            .hosts_doc
                            .hosts
                            .iter()
                            .find(|h| h.id == hid)
                            .cloned()
                        {
                            self.state.connect_to_host(host);
                        }
                    } else {
                        let parts: Vec<&str> = host_address.split(':').collect();
                        let hostname = parts.first().copied().unwrap_or("localhost").to_string();
                        let port: u16 = parts.get(1).and_then(|p| p.parse().ok()).unwrap_or(22);
                        let host = crate::config::HostConfig {
                            secret_ref: None,
                            id: uuid::Uuid::new_v4().to_string(),
                            name: format!("{username}@{hostname}"),
                            hostname,
                            port,
                            username,
                            protocol: crate::config::HostProtocol::Ssh,
                            auth: crate::config::AuthConfig::Agent,
                            group: Some("Default".into()),
                            tags: Vec::new(),
                            badge_color: Some("#2dd4bf".into()),
                            default_command: None,
                            env: std::collections::HashMap::new(),
                            jump_host: None,
                            bookmarks: vec![],
                        };
                        self.state.connect_to_host(host);
                    }
                }
                self.state.session_dashboard_modal = None;
                self.request_redraw();
            }
            HoverTarget::SessionDashboardDelete => {
                self.state.delete_session_from_dashboard();
                self.request_redraw();
            }
            HoverTarget::SessionDashboardRunCmd(cmd_idx) => {
                if let Some(dash) = &self.state.session_dashboard_modal {
                    if let Some(cmd) = dash.commands.get(cmd_idx) {
                        let cmd_text = cmd.command.clone();
                        let src = format!("История ({})", dash.session.host_address);
                        self.state.open_confirm_run_modal(cmd_text, src);
                    }
                }
                self.request_redraw();
            }
            HoverTarget::SessionDashboardCopyCmd(cmd_idx) => {
                if let Some(dash) = &self.state.session_dashboard_modal {
                    if let Some(cmd) = dash.commands.get(cmd_idx) {
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let _ = cb.set_text(cmd.command.clone());
                        }
                    }
                }
                self.request_redraw();
            }
            HoverTarget::CommandItem(idx) => {
                if let Some(cmd) = self.state.command_search_results.get(idx) {
                    let cmd_text = cmd.command.clone();
                    self.state
                        .open_confirm_run_modal(cmd_text, "Журнал команд".into());
                }
                self.request_redraw();
            }
            HoverTarget::SidebarAddSnippetBtn => {
                self.state.open_add_snippet_dialog();
                self.request_redraw();
            }
            HoverTarget::SnippetItem(idx) | HoverTarget::SnippetRun(idx) => {
                if let Some(snip) = self.state.snippets.get(idx) {
                    let cmd_text = snip.command.clone();
                    let src = format!("Сниппет «{}»", snip.title);
                    self.state.open_confirm_run_modal(cmd_text, src);
                }
                self.request_redraw();
            }
            HoverTarget::ConfirmRunCancel => {
                self.state.confirm_run_modal = None;
                self.request_redraw();
            }
            HoverTarget::ConfirmRunCopy => {
                if let Some(m) = &mut self.state.confirm_run_modal {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(m.command.clone());
                        m.copied_feedback = true;
                    }
                }
                self.request_redraw();
            }
            HoverTarget::ConfirmRunExecute => {
                self.state.execute_confirm_run_command();
                self.request_redraw();
            }
            HoverTarget::SnippetCopy(idx) => {
                if let Some(snip) = self.state.snippets.get(idx) {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(snip.command.clone());
                    }
                }
                self.request_redraw();
            }
            HoverTarget::SnippetEdit(idx) => {
                self.state.open_edit_snippet_dialog(idx);
                self.request_redraw();
            }
            HoverTarget::SnippetDelete(idx) => {
                self.state.open_confirm_delete_snippet_modal(idx);
                self.request_redraw();
            }
            HoverTarget::ConfirmDeleteSnippetConfirm => {
                self.state.execute_confirm_delete_snippet();
                self.request_redraw();
            }
            HoverTarget::ConfirmDeleteSnippetCancel => {
                self.state.confirm_delete_snippet_modal = None;
                self.request_redraw();
            }
            HoverTarget::ModalSnippetField(idx) => {
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let modal_w = 520.0f64.min(w - 40.0);
                let modal_h = 420.0f64.min(h - 40.0);
                let modal_x = (w - modal_w) / 2.0;
                let modal_y = (h - modal_h) / 2.0;
                let f_y = modal_y + 55.0 + (idx as f64) * 58.0;
                let input_start_x = modal_x + 34.0;
                self.state.handle_snippet_field_click(
                    idx,
                    logical_x,
                    logical_y,
                    f_y,
                    input_start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::ModalSnippetSave => {
                self.state.save_snippet_from_modal();
                self.request_redraw();
            }
            HoverTarget::ModalSnippetClose => {
                self.state.add_snippet_modal.is_open = false;
                self.request_redraw();
            }
            HoverTarget::InputContextMenu(action) => {
                self.state.handle_input_menu_action(action);
                self.request_redraw();
            }
            HoverTarget::WelcomeConnect => {
                if let Some(host) = self.state.hosts_doc.hosts.first().cloned() {
                    self.state.connect_to_host(host);
                    self.request_redraw();
                }
            }
            HoverTarget::TerminalReconnect(tab_idx) => {
                self.state.reconnect_tab(tab_idx);
                self.request_redraw();
            }
            HoverTarget::TerminalCloseTab(tab_idx) => {
                if self.state.split_tab == Some(tab_idx) {
                    self.state.close_split_view();
                } else {
                    self.state.active_tab = tab_idx;
                    self.state.close_active_tab();
                }
                self.request_redraw();
            }
            HoverTarget::QuickAction(cmd) => {
                self.state.execute_quick_action(cmd);
                self.request_redraw();
            }
            HoverTarget::TerminalSearchOpenBtn => {
                self.state.open_terminal_search();
                self.request_redraw();
            }
            HoverTarget::TerminalSearchCloseBtn => {
                self.state.close_terminal_search();
                self.request_redraw();
            }
            HoverTarget::TerminalSearchPrevBtn => {
                self.state.prev_search_match();
                self.request_redraw();
            }
            HoverTarget::TerminalSearchNextBtn => {
                self.state.next_search_match();
                self.request_redraw();
            }
            HoverTarget::TerminalSearchCaseToggle => {
                self.state.toggle_search_case();
                self.request_redraw();
            }
            HoverTarget::TerminalSearchInput => {
                self.state.focused_input = Some(InputFieldId::TerminalSearch);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let input_start_x = w - 380.0 + 16.0;
                self.state.handle_input_click(
                    InputFieldId::TerminalSearch,
                    logical_x,
                    input_start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::TerminalSplitBtn => {
                self.state.toggle_split_view();
                self.request_redraw();
            }
            HoverTarget::TerminalSplitClose => {
                self.state.close_split_view();
                self.request_redraw();
            }
            HoverTarget::SplitTerminalArea => {
                if let Some(s_tab) = self.state.split_tab {
                    let old_active = self.state.active_tab;
                    self.state.active_tab = s_tab;
                    self.state.split_tab = Some(old_active);
                    self.state.cancel_active_drag();
                    self.request_redraw();
                }
            }
            HoverTarget::TerminalStatusBanner(_) => {}
            HoverTarget::ModalProtocol(proto) => {
                self.state.set_add_host_protocol(proto);
                self.request_redraw();
            }
            HoverTarget::TerminalOpenSftp => {
                self.state.open_sftp_for_active_ssh_tab();
                self.request_redraw();
            }
            HoverTarget::FmBack => {
                self.state.fm_go_back();
                self.request_redraw();
            }
            HoverTarget::FmForward => {
                self.state.fm_go_forward();
                self.request_redraw();
            }
            HoverTarget::FmUp => {
                self.state.fm_go_up();
                self.request_redraw();
            }
            HoverTarget::FmHome => {
                self.state.fm_go_home();
                self.request_redraw();
            }
            HoverTarget::FmRefresh => {
                self.state.fm_refresh();
                self.request_redraw();
            }
            HoverTarget::FmUpload => {
                self.state.fm_trigger_upload_dialog();
                self.request_redraw();
            }
            HoverTarget::FmDownload => {
                self.state.fm_trigger_download_selected();
                self.request_redraw();
            }
            HoverTarget::FmMkdir => {
                self.state.fm_open_mkdir_prompt();
                self.request_redraw();
            }
            HoverTarget::FmToggleHidden => {
                self.state.fm_toggle_hidden();
                self.request_redraw();
            }
            HoverTarget::FmPathInput => {
                self.state.focused_input = Some(InputFieldId::FilePath);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let start_x = self.state.sidebar_width + 20.0;
                self.state.handle_input_click(
                    InputFieldId::FilePath,
                    logical_x,
                    start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::FmFilterInput => {
                self.state.focused_input = Some(InputFieldId::FileFilter);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let term_w = (w - self.state.sidebar_width).max(0.0);
                let eff_w = if self.state.split_tab.is_some() {
                    ((term_w / 2.0).floor() - 2.0).max(0.0)
                } else {
                    term_w
                };
                let filter_w = (eff_w * 0.28).clamp(130.0, 230.0);
                let path_w = (eff_w - 28.0 - filter_w).max(120.0);
                let start_x = self.state.sidebar_width + 28.0 + path_w;
                self.state.handle_input_click(
                    InputFieldId::FileFilter,
                    logical_x,
                    start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::FmStatusClose => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    fm.status_banner = None;
                }
                self.request_redraw();
            }
            HoverTarget::FmSort(col) => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    fm.toggle_sort(col);
                }
                self.request_redraw();
            }
            HoverTarget::FmRow(row_idx) => {
                let toggle = self.modifiers.control_key()
                    || (cfg!(target_os = "macos") && self.modifiers.super_key());
                let range = self.modifiers.shift_key();
                if let Some(fm) = self.state.active_file_manager_mut() {
                    fm.select_row(row_idx, toggle, range);
                }
                if click_count >= 2 && !toggle && !range {
                    self.state.fm_activate_row(row_idx);
                }
                self.request_redraw();
            }
            HoverTarget::FmBookmarkToggle => {
                self.state.fm_toggle_bookmark();
                self.request_redraw();
            }
            HoverTarget::FmBookmarkJump(idx) => {
                let target = self.state.active_fm_bookmarks().get(idx).cloned();
                if let Some(p) = target {
                    self.state.fm_navigate(p, true);
                }
                self.request_redraw();
            }
            HoverTarget::FmOpenTerminal => {
                self.state.fm_open_terminal_here();
                self.request_redraw();
            }
            HoverTarget::FmBreadcrumb(idx) => {
                let target = self.state.active_file_manager().and_then(|fm| {
                    app::files::breadcrumb_segments(&fm.current_path)
                        .get(idx)
                        .map(|(_, full)| full.clone())
                });
                if let Some(p) = target {
                    self.state.fm_navigate(p, true);
                }
                self.request_redraw();
            }
            HoverTarget::FmScrollbarThumb => {
                self.state.is_dragging_fm_scrollbar = true;
                self.state.fm_scrollbar_drag_start_y = logical_y;
                if let Some(fm) = self.state.active_file_manager() {
                    self.state.fm_scrollbar_drag_start_offset = fm.scroll_offset;
                }
                self.request_redraw();
            }
            HoverTarget::FmScrollbarTrack => {
                let has_bm = !self.state.active_fm_bookmarks().is_empty();
                let sb_w = self.state.sidebar_width;
                let hdr_h = self.state.header_height;
                let ftr_h = self.state.footer_height;
                let term_w = (w - sb_w).max(0.0);
                let eff_w = if self.state.split_tab.is_some() {
                    ((term_w / 2.0).floor() - 2.0).max(0.0)
                } else {
                    term_w
                };
                if let Some(fm) = self.state.active_file_manager_mut() {
                    let layout = app::FileManagerLayout::compute(
                        sb_w,
                        hdr_h,
                        eff_w,
                        h - hdr_h - ftr_h,
                        fm.status_banner.is_some(),
                        has_bm,
                        fm.protocol != crate::config::HostProtocol::Ftp,
                        fm.transfers.len(),
                        fm.handle.is_none() && !fm.loading,
                    );
                    let total = fm.total_rows();
                    let max_scroll = total.saturating_sub(layout.visible_rows);
                    if max_scroll > 0 && layout.scrollbar_track.h > 0.0 {
                        let ratio = ((logical_y - layout.scrollbar_track.y)
                            / layout.scrollbar_track.h)
                            .clamp(0.0, 1.0);
                        fm.scroll_offset = (ratio * max_scroll as f64).round() as usize;
                    }
                }
                self.request_redraw();
            }
            HoverTarget::FmRowDownload(row_idx) => {
                let entry = self
                    .state
                    .active_file_manager()
                    .and_then(|fm| fm.entry_at_row(row_idx));
                if let Some(e) = entry {
                    self.state.fm_download_entry(e, true);
                }
                self.request_redraw();
            }
            HoverTarget::FmRowRename(row_idx) => {
                let entry = self
                    .state
                    .active_file_manager()
                    .and_then(|fm| fm.entry_at_row(row_idx));
                if let Some(e) = entry {
                    self.state.fm_open_rename_prompt(e);
                }
                self.request_redraw();
            }
            HoverTarget::FmRowDelete(row_idx) => {
                let entry = self
                    .state
                    .active_file_manager()
                    .and_then(|fm| fm.entry_at_row(row_idx));
                if let Some(e) = entry {
                    self.state.fm_open_delete_prompt(e);
                }
                self.request_redraw();
            }
            HoverTarget::FmTransferCancel(tid) => {
                self.state.fm_cancel_transfer(tid);
                self.request_redraw();
            }
            HoverTarget::FmTransferClear => {
                self.state.fm_clear_finished_transfers();
                self.request_redraw();
            }
            HoverTarget::FmContextAction(act) => {
                self.state.fm_handle_context_action(act);
                self.request_redraw();
            }
            HoverTarget::FmPromptInput => {
                self.state.focused_input = Some(InputFieldId::FilePromptInput);
                self.state.caret_visible = true;
                self.state.caret_blink_time = Instant::now();
                let mw = 440.0f64.min(w - 40.0);
                let start_x = (w - mw) / 2.0 + 34.0;
                self.state.handle_input_click(
                    InputFieldId::FilePromptInput,
                    logical_x,
                    start_x,
                    click_count,
                );
                self.request_redraw();
            }
            HoverTarget::FmPromptConfirm => {
                self.state.fm_submit_prompt();
                self.request_redraw();
            }
            HoverTarget::FmPromptCancel => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    fm.prompt = None;
                }
                self.state.focused_input = None;
                self.request_redraw();
            }
            HoverTarget::ModalDialogBody => {
                // Click within modal card background or text labels - do not close modal
            }
            HoverTarget::None => {
                if self.state.input_context_menu.is_some() {
                    self.state.input_context_menu = None;
                    self.request_redraw();
                } else if self.state.session_dashboard_modal.is_some() {
                    self.state.session_dashboard_modal = None;
                    self.request_redraw();
                } else if self.state.palette_open {
                    self.state.palette_open = false;
                    self.request_redraw();
                }
            }
        }
    }
}

fn matches_shortcut(
    physical_key: &PhysicalKey,
    logical_key: &Key,
    target_code: KeyCode,
    en_char: &str,
    ru_chars: &[&str],
) -> bool {
    if let PhysicalKey::Code(code) = physical_key {
        if *code == target_code {
            return true;
        }
    }
    if let Key::Character(c) = logical_key {
        if c.eq_ignore_ascii_case(en_char) {
            return true;
        }
        for ru in ru_chars {
            if c.eq_ignore_ascii_case(ru) {
                return true;
            }
        }
    }
    false
}

fn physical_key_to_ascii(code: KeyCode, shift: bool) -> Option<char> {
    let ch = match code {
        KeyCode::KeyA => {
            if shift {
                'A'
            } else {
                'a'
            }
        }
        KeyCode::KeyB => {
            if shift {
                'B'
            } else {
                'b'
            }
        }
        KeyCode::KeyC => {
            if shift {
                'C'
            } else {
                'c'
            }
        }
        KeyCode::KeyD => {
            if shift {
                'D'
            } else {
                'd'
            }
        }
        KeyCode::KeyE => {
            if shift {
                'E'
            } else {
                'e'
            }
        }
        KeyCode::KeyF => {
            if shift {
                'F'
            } else {
                'f'
            }
        }
        KeyCode::KeyG => {
            if shift {
                'G'
            } else {
                'g'
            }
        }
        KeyCode::KeyH => {
            if shift {
                'H'
            } else {
                'h'
            }
        }
        KeyCode::KeyI => {
            if shift {
                'I'
            } else {
                'i'
            }
        }
        KeyCode::KeyJ => {
            if shift {
                'J'
            } else {
                'j'
            }
        }
        KeyCode::KeyK => {
            if shift {
                'K'
            } else {
                'k'
            }
        }
        KeyCode::KeyL => {
            if shift {
                'L'
            } else {
                'l'
            }
        }
        KeyCode::KeyM => {
            if shift {
                'M'
            } else {
                'm'
            }
        }
        KeyCode::KeyN => {
            if shift {
                'N'
            } else {
                'n'
            }
        }
        KeyCode::KeyO => {
            if shift {
                'O'
            } else {
                'o'
            }
        }
        KeyCode::KeyP => {
            if shift {
                'P'
            } else {
                'p'
            }
        }
        KeyCode::KeyQ => {
            if shift {
                'Q'
            } else {
                'q'
            }
        }
        KeyCode::KeyR => {
            if shift {
                'R'
            } else {
                'r'
            }
        }
        KeyCode::KeyS => {
            if shift {
                'S'
            } else {
                's'
            }
        }
        KeyCode::KeyT => {
            if shift {
                'T'
            } else {
                't'
            }
        }
        KeyCode::KeyU => {
            if shift {
                'U'
            } else {
                'u'
            }
        }
        KeyCode::KeyV => {
            if shift {
                'V'
            } else {
                'v'
            }
        }
        KeyCode::KeyW => {
            if shift {
                'W'
            } else {
                'w'
            }
        }
        KeyCode::KeyX => {
            if shift {
                'X'
            } else {
                'x'
            }
        }
        KeyCode::KeyY => {
            if shift {
                'Y'
            } else {
                'y'
            }
        }
        KeyCode::KeyZ => {
            if shift {
                'Z'
            } else {
                'z'
            }
        }
        KeyCode::Digit0 => {
            if shift {
                ')'
            } else {
                '0'
            }
        }
        KeyCode::Digit1 => {
            if shift {
                '!'
            } else {
                '1'
            }
        }
        KeyCode::Digit2 => {
            if shift {
                '@'
            } else {
                '2'
            }
        }
        KeyCode::Digit3 => {
            if shift {
                '#'
            } else {
                '3'
            }
        }
        KeyCode::Digit4 => {
            if shift {
                '$'
            } else {
                '4'
            }
        }
        KeyCode::Digit5 => {
            if shift {
                '%'
            } else {
                '5'
            }
        }
        KeyCode::Digit6 => {
            if shift {
                '^'
            } else {
                '6'
            }
        }
        KeyCode::Digit7 => {
            if shift {
                '&'
            } else {
                '7'
            }
        }
        KeyCode::Digit8 => {
            if shift {
                '*'
            } else {
                '8'
            }
        }
        KeyCode::Digit9 => {
            if shift {
                '('
            } else {
                '9'
            }
        }
        KeyCode::Minus => {
            if shift {
                '_'
            } else {
                '-'
            }
        }
        KeyCode::Equal => {
            if shift {
                '+'
            } else {
                '='
            }
        }
        KeyCode::BracketLeft => {
            if shift {
                '{'
            } else {
                '['
            }
        }
        KeyCode::BracketRight => {
            if shift {
                '}'
            } else {
                ']'
            }
        }
        KeyCode::Backslash => {
            if shift {
                '|'
            } else {
                '\\'
            }
        }
        KeyCode::Semicolon => {
            if shift {
                ':'
            } else {
                ';'
            }
        }
        KeyCode::Quote => {
            if shift {
                '"'
            } else {
                '\''
            }
        }
        KeyCode::Backquote => {
            if shift {
                '~'
            } else {
                '`'
            }
        }
        KeyCode::Comma => {
            if shift {
                '<'
            } else {
                ','
            }
        }
        KeyCode::Period => {
            if shift {
                '>'
            } else {
                '.'
            }
        }
        KeyCode::Slash => {
            if shift {
                '?'
            } else {
                '/'
            }
        }
        KeyCode::Space => ' ',
        _ => return None,
    };
    Some(ch)
}

fn ctrl_byte_for_key(physical_key: &PhysicalKey, logical_key: &Key) -> Option<u8> {
    if let PhysicalKey::Code(code) = physical_key {
        let byte = match code {
            KeyCode::KeyA => 0x01,
            KeyCode::KeyB => 0x02,
            KeyCode::KeyC => 0x03,
            KeyCode::KeyD => 0x04,
            KeyCode::KeyE => 0x05,
            KeyCode::KeyF => 0x06,
            KeyCode::KeyG => 0x07,
            KeyCode::KeyH => 0x08,
            KeyCode::KeyI => 0x09,
            KeyCode::KeyJ => 0x0a,
            KeyCode::KeyK => 0x0b,
            KeyCode::KeyL => 0x0c,
            KeyCode::KeyM => 0x0d,
            KeyCode::KeyN => 0x0e,
            KeyCode::KeyO => 0x0f,
            KeyCode::KeyP => 0x10,
            KeyCode::KeyQ => 0x11,
            KeyCode::KeyR => 0x12,
            KeyCode::KeyS => 0x13,
            KeyCode::KeyT => 0x14,
            KeyCode::KeyU => 0x15,
            KeyCode::KeyV => 0x16,
            KeyCode::KeyW => 0x17,
            KeyCode::KeyX => 0x18,
            KeyCode::KeyY => 0x19,
            KeyCode::KeyZ => 0x1a,
            KeyCode::BracketLeft => 0x1b,
            KeyCode::Backslash => 0x1c,
            KeyCode::BracketRight => 0x1d,
            KeyCode::Digit6 => 0x1e,
            KeyCode::Slash | KeyCode::Minus => 0x1f,
            KeyCode::Space | KeyCode::Digit2 => 0x00,
            _ => 0xff,
        };
        if byte != 0xff {
            return Some(byte);
        }
    }
    if let Key::Character(c) = logical_key {
        if c.len() == 1 {
            let b = c.as_bytes()[0];
            return match b {
                b'a'..=b'z' => Some(b - b'a' + 1),
                b'A'..=b'Z' => Some(b - b'A' + 1),
                b'[' => Some(0x1b),
                b'\\' => Some(0x1c),
                b']' => Some(0x1d),
                b'^' => Some(0x1e),
                b'/' | b'_' => Some(0x1f),
                b'@' => Some(0x00),
                _ => None,
            };
        }
    }
    None
}

/// Encodes Ctrl and Alt (Meta) keystrokes into VT100/xterm byte sequences for nano, vim, bash, etc.
/// Works identically across Windows, Linux, and macOS on both English and Russian keyboard layouts.
fn encode_terminal_ctrl_or_alt(
    physical_key: &PhysicalKey,
    logical_key: &Key,
    text: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<String> {
    if ctrl && alt {
        // On Windows/Linux, AltGr sets Ctrl+Alt and produces printable characters in `text`.
        if let Some(t) = text {
            if !t.is_empty() && !t.chars().all(|c| c.is_control()) {
                return Some(t.to_string());
            }
        }
        return ctrl_byte_for_key(physical_key, logical_key).map(|b| format!("\x1b{}", b as char));
    }
    if ctrl {
        return ctrl_byte_for_key(physical_key, logical_key).map(|b| String::from(b as char));
    }
    if alt {
        let base_char = match physical_key {
            PhysicalKey::Code(code) => physical_key_to_ascii(*code, shift),
            _ => None,
        }
        .or_else(|| {
            if let Key::Character(c) = logical_key {
                let mut chars = c.chars();
                let ch = chars.next()?;
                if chars.next().is_none() && ch.is_ascii_graphic() {
                    Some(ch)
                } else {
                    None
                }
            } else {
                None
            }
        });
        return base_char.map(|ch| format!("\x1b{ch}"));
    }
    None
}

impl ApplicationHandler for EvertySshApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let attr = WindowAttributes::default()
            .with_title("EvertySSH")
            .with_inner_size(winit::dpi::LogicalSize::new(1120.0, 720.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(760.0, 480.0));

        let window = Arc::new(
            event_loop
                .create_window(attr)
                .expect("Failed to create window"),
        );

        // Set sharp window icon from embedded Logo.png
        const LOGO_BYTES: &[u8] = include_bytes!("../Logo.png");
        if let Ok(img) = image::load_from_memory(LOGO_BYTES) {
            let resized =
                image::imageops::resize(&img, 64, 64, image::imageops::FilterType::Lanczos3);
            let (w, h) = resized.dimensions();
            if let Ok(icon) = winit::window::Icon::from_rgba(resized.into_raw(), w, h) {
                window.set_window_icon(Some(icon));
            }
        }

        let context = Context::new(window.clone()).expect("Failed to create softbuffer context");
        let surface = Surface::new(&context, window.clone()).expect("Failed to create surface");

        self.window = Some(window);
        self.context = Some(context);
        self.surface = Some(surface);

        let size = self.window.as_ref().unwrap().inner_size();
        let scale_factor = self.window.as_ref().unwrap().scale_factor();
        let logical_w = size.width as f64 / scale_factor;
        let logical_h = size.height as f64 / scale_factor;
        self.state.resize_terminals(logical_w, logical_h);
        self.resize_surface(size.width, size.height);

        self.request_redraw();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.state.shutdown_sessions();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                let scale_factor = self
                    .window
                    .as_ref()
                    .map(|w| w.scale_factor())
                    .unwrap_or(1.0);
                let logical_w = new_size.width as f64 / scale_factor;
                let logical_h = new_size.height as f64 / scale_factor;
                self.state.resize_terminals(logical_w, logical_h);
                self.resize_surface(new_size.width, new_size.height);
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(w) = &self.window {
                    let size = w.inner_size();
                    let logical_w = size.width as f64 / scale_factor;
                    let logical_h = size.height as f64 / scale_factor;
                    self.state.resize_terminals(logical_w, logical_h);
                    self.resize_surface(size.width, size.height);
                }
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.render();
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::HoveredFile(_) => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    if fm.handle.is_some() {
                        fm.drag_hovering = true;
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::HoveredFileCancelled => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    if fm.drag_hovering {
                        fm.drag_hovering = false;
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::DroppedFile(path) => {
                if let Some(fm) = self.state.active_file_manager_mut() {
                    fm.drag_hovering = false;
                    if fm.handle.is_some() {
                        self.state.fm_upload_paths(vec![path]);
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = (position.x, position.y);
                let scale_factor = self
                    .window
                    .as_ref()
                    .map(|w| w.scale_factor())
                    .unwrap_or(1.0);
                let logical_x = position.x / scale_factor;
                let logical_y = position.y / scale_factor;
                let win_size = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size())
                    .unwrap_or(WinitPhysicalSize::new(1120, 720));
                let w = (win_size.width as f64) / scale_factor;
                let h = (win_size.height as f64) / scale_factor;

                if self.state.is_input_selecting {
                    if self.state.update_input_selection(logical_x) {
                        self.request_redraw();
                    }
                } else if self.state.is_dragging_sidebar {
                    let delta_x = logical_x - self.state.sidebar_drag_start_x;
                    let min_w = 200.0;
                    let max_w = (w * 0.55).max(250.0).min(550.0);
                    let new_w = (self.state.sidebar_drag_start_width + delta_x).clamp(min_w, max_w);
                    if (new_w - self.state.sidebar_width).abs() >= 1.0 {
                        self.state.sidebar_width = new_w;
                        self.state.resize_terminals(w, h);
                        self.request_redraw();
                    }
                } else if self.state.is_dragging_fm_scrollbar {
                    let delta_y = logical_y - self.state.fm_scrollbar_drag_start_y;
                    let start_offset = self.state.fm_scrollbar_drag_start_offset;
                    let sb_w = self.state.sidebar_width;
                    let hdr_h = self.state.header_height;
                    let ftr_h = self.state.footer_height;
                    let has_bm = !self.state.active_fm_bookmarks().is_empty();
                    let term_w = (w - sb_w).max(0.0);
                    let eff_w = if self.state.split_tab.is_some() {
                        ((term_w / 2.0).floor() - 2.0).max(0.0)
                    } else {
                        term_w
                    };
                    if let Some(fm) = self.state.active_file_manager_mut() {
                        let layout = app::FileManagerLayout::compute(
                            sb_w,
                            hdr_h,
                            eff_w,
                            h - hdr_h - ftr_h,
                            fm.status_banner.is_some(),
                            has_bm,
                            fm.protocol != crate::config::HostProtocol::Ftp,
                            fm.transfers.len(),
                            fm.handle.is_none() && !fm.loading,
                        );
                        let total = fm.total_rows();
                        let max_scroll = total.saturating_sub(layout.visible_rows);
                        if max_scroll > 0 {
                            let thumb = layout.scrollbar_thumb_rect(total, fm.scroll_offset);
                            let travel = (layout.scrollbar_track.h - thumb.h).max(1.0);
                            let delta_rows = (delta_y / travel) * (max_scroll as f64);
                            fm.scroll_offset = (start_offset as f64 + delta_rows)
                                .clamp(0.0, max_scroll as f64)
                                .round() as usize;
                            self.request_redraw();
                        }
                    }
                } else if self.state.is_dragging_scrollbar {
                    let delta_y = logical_y - self.state.scrollbar_drag_start_y;
                    let header_h = self.state.header_height;
                    let sb_h = (h - header_h - self.state.footer_height - 12.0).max(10.0);
                    if let Some(tab) = self.state.tabs.get_mut(self.state.active_tab) {
                        let scrollback_len = tab.terminal.scrollback_len();
                        if scrollback_len > 0 && sb_h > 0.0 {
                            let rows = self.state.terminal_rows;
                            let total_lines = scrollback_len + rows;
                            let visible_ratio = if total_lines > 0 {
                                (rows as f64) / (total_lines as f64)
                            } else {
                                1.0
                            };
                            let min_th = 14.0f64.min(sb_h);
                            let th = (sb_h * visible_ratio).max(min_th).min(sb_h);
                            let track_travel = sb_h - th;
                            if track_travel > 0.0 {
                                let offset_delta =
                                    -(delta_y / track_travel) * (scrollback_len as f64);
                                let new_offset =
                                    (self.state.scrollbar_drag_start_offset as f64 + offset_delta)
                                        .clamp(0.0, scrollback_len as f64)
                                        .round() as usize;
                                tab.terminal.set_scroll_offset(new_offset);
                                self.request_redraw();
                            }
                        }
                    }
                } else if self.state.is_mouse_selecting {
                    if self.state.auto_scroll_selection(logical_x, logical_y, h) {
                        self.state.last_auto_scroll = Instant::now();
                        self.request_redraw();
                    }
                    if let Some(pos) = self.state.pos_from_coords(logical_x, logical_y) {
                        if let Some(sel) = self.state.active_selection_mut() {
                            if sel.end != pos {
                                sel.end = pos;
                                self.request_redraw();
                            }
                        }
                    }
                }

                let (changed, cursor_icon) = self.state.update_hover(logical_x, logical_y, w, h);
                if self.current_cursor != cursor_icon {
                    self.current_cursor = cursor_icon;
                    if let Some(win) = &self.window {
                        win.set_cursor(cursor_icon);
                    }
                }
                if changed {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let scale_factor = self
                    .window
                    .as_ref()
                    .map(|w| w.scale_factor())
                    .unwrap_or(1.0);
                let logical_x = self.cursor_pos.0 / scale_factor;
                let logical_y = self.cursor_pos.1 / scale_factor;
                let win_size = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size())
                    .unwrap_or(WinitPhysicalSize::new(1120, 720));
                let w = (win_size.width as f64) / scale_factor;
                let h = (win_size.height as f64) / scale_factor;

                if state == ElementState::Pressed {
                    match button {
                        MouseButton::Left => {
                            self.handle_mouse_click(self.cursor_pos.0, self.cursor_pos.1);
                        }
                        MouseButton::Right => {
                            // Right click on text input opens InputContextMenu (Cut, Copy, Paste, Select All)
                            let target_field = match self.state.hover {
                                HoverTarget::ModalField(idx) => Some(InputFieldId::AddHost(idx)),
                                HoverTarget::KeyToolField(idx) => Some(InputFieldId::KeyTool(idx)),
                                HoverTarget::ModalSnippetField(idx) => {
                                    Some(InputFieldId::AddSnippet(idx))
                                }
                                HoverTarget::SidebarSearchHost => Some(InputFieldId::HostSearch),
                                HoverTarget::SidebarSearchSnippet => {
                                    Some(InputFieldId::SnippetSearch)
                                }
                                HoverTarget::SidebarSearchCommand => {
                                    Some(InputFieldId::CommandSearch)
                                }
                                HoverTarget::FmPathInput => Some(InputFieldId::FilePath),
                                HoverTarget::FmFilterInput => Some(InputFieldId::FileFilter),
                                HoverTarget::FmPromptInput => Some(InputFieldId::FilePromptInput),
                                _ => None,
                            };

                            if let Some(f_id) = target_field {
                                self.state
                                    .open_input_context_menu(logical_x, logical_y, f_id, w, h);
                                self.request_redraw();
                            } else if let HoverTarget::FmRow(row_idx)
                            | HoverTarget::FmRowDownload(row_idx)
                            | HoverTarget::FmRowRename(row_idx)
                            | HoverTarget::FmRowDelete(row_idx) = self.state.hover
                            {
                                let entry = self.state.active_file_manager_mut().and_then(|fm| {
                                    fm.selected_row = Some(row_idx);
                                    fm.entry_at_row(row_idx)
                                });
                                if let Some(e) = entry {
                                    self.state
                                        .fm_open_context_menu(logical_x, logical_y, e, w, h);
                                    self.request_redraw();
                                }
                            } else if self.state.active_file_manager().is_some() {
                                // Ignore terminal right-click paste inside file manager
                            } else if let Some(pos) =
                                self.state.pos_from_coords(logical_x, logical_y)
                            {
                                // PuTTY style right-click:
                                // If user clicked on existing selection, show Context Menu (Copy, Search in Google, Paste)
                                // Otherwise, directly paste clipboard text into the terminal!
                                let has_sel =
                                    self.state.active_selection().is_some_and(|s| !s.is_empty());
                                let clicked_on_sel = self
                                    .state
                                    .active_selection()
                                    .is_some_and(|s| s.contains(pos.col, pos.row));

                                if has_sel && clicked_on_sel {
                                    self.state.open_context_menu_at(logical_x, logical_y, w, h);
                                    self.request_redraw();
                                } else {
                                    self.state.clear_terminal_selection();
                                    self.state.context_menu = None;
                                    self.state.paste_clipboard_text();
                                    self.request_redraw();
                                }
                            }
                        }
                        _ => {}
                    }
                } else if state == ElementState::Released && button == MouseButton::Left {
                    if self.state.end_input_selection() {
                        self.request_redraw();
                    }
                    if self.state.is_dragging_sidebar {
                        self.state.is_dragging_sidebar = false;
                        self.request_redraw();
                    }
                    if self.state.is_dragging_scrollbar {
                        self.state.is_dragging_scrollbar = false;
                        self.request_redraw();
                    }
                    if self.state.is_dragging_fm_scrollbar {
                        self.state.is_dragging_fm_scrollbar = false;
                        self.request_redraw();
                    }
                    if self.state.is_mouse_selecting {
                        self.state.is_mouse_selecting = false;
                        if let Some(sel) = self.state.active_selection() {
                            if sel.is_empty() {
                                self.state.clear_terminal_selection();
                            } else {
                                // Auto-copy selected text (PuTTY behavior)
                                self.state.copy_selection_to_clipboard();
                            }
                        }
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        if y.abs() > 0.1 {
                            y as i32
                        } else {
                            -x as i32
                        }
                    }
                    MouseScrollDelta::PixelDelta(p) => {
                        if p.y.abs() > 1.0 {
                            (p.y / 20.0) as i32
                        } else {
                            (-p.x / 20.0) as i32
                        }
                    }
                };

                // Check if hovering over or focused on an input field
                let target_input = match self.state.hover {
                    HoverTarget::ModalSnippetField(idx) => Some(InputFieldId::AddSnippet(idx)),
                    HoverTarget::ModalField(idx) => Some(InputFieldId::AddHost(idx)),
                    HoverTarget::KeyToolField(idx) => Some(InputFieldId::KeyTool(idx)),
                    HoverTarget::SidebarSearchHost => Some(InputFieldId::HostSearch),
                    HoverTarget::SidebarSearchSnippet => Some(InputFieldId::SnippetSearch),
                    HoverTarget::SidebarSearchCommand => Some(InputFieldId::CommandSearch),
                    HoverTarget::SettingsSecurityField(idx) => {
                        Some(InputFieldId::SettingsSecurity(idx))
                    }
                    HoverTarget::SettingsGeneralField(idx) => {
                        Some(InputFieldId::SettingsGeneral(idx))
                    }
                    _ => {
                        if self.state.add_snippet_modal.is_open {
                            Some(InputFieldId::AddSnippet(
                                self.state.add_snippet_modal.active_field,
                            ))
                        } else if self.state.add_host_modal.is_open {
                            Some(InputFieldId::AddHost(
                                self.state.add_host_modal.active_field,
                            ))
                        } else {
                            None
                        }
                    }
                };

                if let Some(fid) = target_input {
                    if let Some(inp) = self.state.get_text_input_mut(fid) {
                        if inp.text.chars().count() > 1 {
                            inp.scroll_delta(lines * 4, 50);
                            self.state.caret_visible = true;
                            self.state.caret_blink_time = Instant::now();
                            self.request_redraw();
                            return;
                        }
                    }
                }

                // Sidebar vertical scroll when cursor is over sidebar
                let scale_factor = self
                    .window
                    .as_ref()
                    .map(|w| w.scale_factor())
                    .unwrap_or(1.0);
                let cur_logical_x = self.cursor_pos.0 / scale_factor;
                if cur_logical_x < self.state.sidebar_width && !self.state.is_modal_open() {
                    let item_count = match self.state.sidebar_tab {
                        app::SidebarTab::Hosts => self.state.filtered_hosts().len(),
                        app::SidebarTab::Sessions => self.state.recent_sessions.len(),
                        app::SidebarTab::Commands => self.state.command_search_results.len(),
                        app::SidebarTab::Snippets => self.state.snippets.len(),
                    };
                    let item_h = match self.state.sidebar_tab {
                        app::SidebarTab::Hosts => 64.0,
                        app::SidebarTab::Sessions => 54.0,
                        app::SidebarTab::Commands => 44.0,
                        app::SidebarTab::Snippets => 62.0,
                    };
                    let total_h = item_count as f64 * item_h;
                    let view_h = (self.state.last_window_h
                        - self.state.header_height
                        - self.state.footer_height
                        - 90.0)
                        .max(60.0);
                    let max_scroll = (total_h - view_h).max(0.0);
                    let step = (lines as f64) * 36.0;
                    self.state.sidebar_scroll_offset =
                        (self.state.sidebar_scroll_offset - step).clamp(0.0, max_scroll);
                    self.request_redraw();
                    return;
                }

                if let Some(tab) = self.state.tabs.get_mut(self.state.active_tab) {
                    if let Some(fm) = &mut tab.file_manager {
                        let total = fm.total_rows();
                        let max_scroll = total.saturating_sub(4);
                        if lines > 0 {
                            fm.scroll_offset = fm
                                .scroll_offset
                                .saturating_sub(lines.unsigned_abs() as usize * 3);
                        } else if lines < 0 {
                            fm.scroll_offset = (fm.scroll_offset
                                + lines.unsigned_abs() as usize * 3)
                                .min(max_scroll);
                        }
                        self.request_redraw();
                        return;
                    }
                    if tab.terminal.is_alt_screen() {
                        let app_cursor = tab.terminal.application_cursor_keys();
                        let seq = if lines > 0 {
                            if app_cursor {
                                "\x1bOA"
                            } else {
                                "\x1b[A"
                            }
                        } else {
                            if app_cursor {
                                "\x1bOB"
                            } else {
                                "\x1b[B"
                            }
                        };
                        let count = lines.unsigned_abs() as usize;
                        for _ in 0..count {
                            if let Some(handle) = &tab.handle {
                                if *handle.is_connected.read() {
                                    let _ = handle.input_tx.try_send(seq.as_bytes().to_vec());
                                }
                            }
                        }
                    } else {
                        if lines > 0 {
                            tab.terminal.scroll_up(lines.unsigned_abs() as usize * 3);
                        } else if lines < 0 {
                            tab.terminal.scroll_down(lines.unsigned_abs() as usize * 3);
                        }
                        if self.state.is_mouse_selecting {
                            let cur_logical_y = self.cursor_pos.1 / scale_factor;
                            if let Some(pos) =
                                self.state.pos_from_coords(cur_logical_x, cur_logical_y)
                            {
                                if let Some(sel) = self.state.active_selection_mut() {
                                    sel.end = pos;
                                }
                            }
                        }
                    }
                    self.request_redraw();
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        state: ElementState::Pressed,
                        physical_key,
                        logical_key,
                        text,
                        ..
                    },
                ..
            } => {
                let shortcut = self.modifiers.control_key()
                    || (cfg!(target_os = "macos") && self.modifiers.super_key());
                let in_terminal_only = !self.state.is_modal_open()
                    && self.state.focused_input.is_none()
                    && self.state.active_tab_is_terminal();
                let in_alt_screen = in_terminal_only && self.state.active_tab_is_alt_screen();
                // On macOS, Cmd (Super) controls app shortcuts so Ctrl stays 100% free for terminal/nano.
                // On Windows/Linux, Ctrl controls app shortcuts except inside full-screen TUIs (alt_screen like nano/vim),
                // where plain Ctrl+<key> goes directly to the TUI and Ctrl+Shift+<key> triggers app shortcuts.
                let app_shortcut = if cfg!(target_os = "macos") {
                    self.modifiers.super_key()
                } else {
                    self.modifiers.control_key()
                };
                // If App is Locked
                if self.state.is_app_locked {
                    if shortcut
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyV,
                            "v",
                            &["м", "М"],
                        )
                    {
                        self.state.paste_clipboard_text();
                        self.request_redraw();
                        return;
                    }
                    if self.state.handle_text_navigation_key(
                        &logical_key,
                        shortcut,
                        self.modifiers.shift_key(),
                    ) {
                        self.request_redraw();
                        return;
                    }
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();
                    match &logical_key {
                        Key::Named(NamedKey::Enter) => {
                            self.state.try_unlock_app();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.state.lock_password_input.delete_back();
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if let Some(t) = text {
                                self.state.lock_password_input.insert_str(&t);
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    return;
                }

                #[cfg(target_os = "macos")]
                if self.modifiers.super_key()
                    && matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyQ,
                        "q",
                        &["й", "Й"],
                    )
                {
                    self.state.shutdown_sessions();
                    event_loop.exit();
                    return;
                }

                // Hotkeys
                let shift_mod = self.modifiers.shift_key();
                let alt_mod = self.modifiers.alt_key();
                if app_shortcut && alt_mod {
                    // Ctrl+Alt+S / Cmd+Option+S (Split Screen Toggle)
                    if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyS,
                        "s",
                        &["ы", "Ы"],
                    ) {
                        self.state.toggle_split_view();
                        self.request_redraw();
                        return;
                    }
                } else if app_shortcut && !alt_mod {
                    // When inside a full-screen TUI (nano, vim, htop, mc) on Windows/Linux,
                    // plain Ctrl+<key> (without Shift) must go straight to the PTY instead of app shortcuts.
                    let tui_passthrough = in_alt_screen && !cfg!(target_os = "macos") && !shift_mod;

                    if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyV,
                        "v",
                        &["м", "М"],
                    ) {
                        if !tui_passthrough {
                            self.state.paste_clipboard_text();
                            self.request_redraw();
                            return;
                        }
                    } else if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyC,
                        "c",
                        &["с", "С"],
                    ) {
                        let copied = self.state.copy_active_selection_or_terminal();
                        if copied {
                            self.request_redraw();
                            return;
                        }
                        if self.modifiers.control_key() && !self.state.is_modal_open() {
                            self.state.send_to_active_terminal("\x03");
                            self.request_redraw();
                            return;
                        }
                        if cfg!(target_os = "macos") && self.modifiers.super_key() {
                            return;
                        }
                    } else if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyX,
                        "x",
                        &["ч", "Ч"],
                    ) {
                        if self.state.cut_active_selection() {
                            self.request_redraw();
                            return;
                        }
                    } else if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyA,
                        "a",
                        &["ф", "Ф"],
                    ) {
                        if self.state.select_all_active_input() {
                            self.request_redraw();
                            return;
                        } else if !self.state.is_modal_open() && self.state.focused_input.is_none()
                        {
                            if let Some(fm) = self.state.active_file_manager_mut() {
                                fm.select_all();
                                self.request_redraw();
                                return;
                            }
                        }
                    } else if matches_shortcut(
                        &physical_key,
                        &logical_key,
                        KeyCode::KeyE,
                        "e",
                        &["у", "У"],
                    ) {
                        if !self.state.is_modal_open()
                            && self.state.focused_input.is_none()
                            && self.state.active_file_manager().is_some()
                        {
                            self.state.fm_edit_selected_file();
                            self.request_redraw();
                            return;
                        }
                    } else if !tui_passthrough
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyN,
                            "n",
                            &["т", "Т"],
                        )
                    {
                        self.state.open_add_host_dialog();
                        self.request_redraw();
                        return;
                    } else if !tui_passthrough
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyR,
                            "r",
                            &["к", "К"],
                        )
                    {
                        self.state.palette_open = !self.state.palette_open;
                        if self.state.palette_open {
                            self.state.refresh_command_search();
                            self.state.caret_visible = true;
                            self.state.caret_blink_time = Instant::now();
                        }
                        self.request_redraw();
                        return;
                    } else if !tui_passthrough
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyT,
                            "t",
                            &["е", "Е"],
                        )
                    {
                        if let Some(host) = self.state.hosts_doc.hosts.first().cloned() {
                            self.state.connect_to_host(host);
                            self.request_redraw();
                        }
                        return;
                    } else if !tui_passthrough
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyW,
                            "w",
                            &["ц", "Ц"],
                        )
                    {
                        self.state.close_active_tab();
                        self.request_redraw();
                        return;
                    } else if shift_mod
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyF,
                            "f",
                            &["а", "А"],
                        )
                    {
                        self.state.open_sftp_for_active_ssh_tab();
                        self.request_redraw();
                        return;
                    } else if !tui_passthrough
                        && matches_shortcut(
                            &physical_key,
                            &logical_key,
                            KeyCode::KeyF,
                            "f",
                            &["а", "А"],
                        )
                    {
                        if self.state.active_file_manager().is_some() {
                            self.state.focused_input = Some(InputFieldId::FileFilter);
                            self.state.caret_visible = true;
                            self.state.caret_blink_time = Instant::now();
                        } else {
                            self.state.open_terminal_search();
                        }
                        self.request_redraw();
                        return;
                    }
                }

                // Shift+Insert paste
                if self.modifiers.shift_key()
                    && matches!(&logical_key, Key::Named(NamedKey::Insert))
                {
                    self.state.paste_clipboard_text();
                    self.request_redraw();
                    return;
                }

                // If Terminal Search is Open
                if self.state.search_state.is_open {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.close_terminal_search();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            if self.modifiers.shift_key() {
                                self.state.prev_search_match();
                            } else {
                                self.state.next_search_match();
                            }
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(t) = text {
                                self.state.search_state.query.insert_str(&t);
                                self.state.update_terminal_search();
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    return;
                }

                // If Host Key Prompt Modal is Open
                if let Some(host_key) = &self.state.host_key_modal {
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.reject_host_key();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            if !host_key.is_changed {
                                self.state.accept_host_key();
                                self.request_redraw();
                                return;
                            }
                        }
                        _ => return,
                    }
                }

                // If Confirm Delete Modal is Open
                if self.state.confirm_delete_modal.is_some() {
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.confirm_delete_modal = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.execute_confirm_delete_host();
                            self.request_redraw();
                            return;
                        }
                        _ => return,
                    }
                }

                // If Confirm Delete Snippet Modal is Open
                if self.state.confirm_delete_snippet_modal.is_some() {
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.confirm_delete_snippet_modal = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.execute_confirm_delete_snippet();
                            self.request_redraw();
                            return;
                        }
                        _ => return,
                    }
                }

                // If Confirm Run Command Modal is Open
                if let Some(confirm_run) = &mut self.state.confirm_run_modal {
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.confirm_run_modal = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.execute_confirm_run_command();
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.modifiers.control_key() {
                                if let Key::Character(c) = &logical_key {
                                    if c.eq_ignore_ascii_case("c") {
                                        if let Ok(mut cb) = arboard::Clipboard::new() {
                                            let _ = cb.set_text(confirm_run.command.clone());
                                            confirm_run.copied_feedback = true;
                                            self.request_redraw();
                                        }
                                        return;
                                    }
                                }
                            }
                            return;
                        }
                    }
                }

                // If Settings Modal is Open
                if let Some(settings) = &mut self.state.settings_modal {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();
                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.settings_modal = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Tab) => {
                            match settings.active_tab {
                                SettingsTab::Security => {
                                    let has_existing = self
                                        .state
                                        .hosts_doc
                                        .settings
                                        .master_password_hash
                                        .is_some();
                                    if has_existing {
                                        settings.active_security_field =
                                            (settings.active_security_field + 1) % 3;
                                    } else {
                                        settings.active_security_field =
                                            if settings.active_security_field == 1 {
                                                2
                                            } else {
                                                1
                                            };
                                    }
                                    self.state.focused_input =
                                        Some(InputFieldId::SettingsSecurity(
                                            settings.active_security_field,
                                        ));
                                }
                                SettingsTab::Backup => {
                                    self.state.focused_input =
                                        Some(match self.state.focused_input {
                                            Some(InputFieldId::SettingsBackup(0)) => {
                                                InputFieldId::SettingsBackup(1)
                                            }
                                            _ => InputFieldId::SettingsBackup(0),
                                        });
                                }
                                SettingsTab::General => {
                                    settings.active_general_field =
                                        (settings.active_general_field + 1) % 2;
                                    self.state.focused_input = Some(InputFieldId::SettingsGeneral(
                                        settings.active_general_field,
                                    ));
                                }
                                _ => {}
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            match settings.active_tab {
                                SettingsTab::Security => self.state.save_master_password(),
                                SettingsTab::General => self.state.save_general_settings(),
                                _ => {}
                            }
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(t) = text {
                                self.state.handle_key_input(&t);
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                    return;
                }

                // If Input Context Menu is Open
                if self.state.input_context_menu.is_some() {
                    if matches!(&logical_key, Key::Named(NamedKey::Escape)) {
                        self.state.input_context_menu = None;
                        self.request_redraw();
                        return;
                    }
                }

                // If Session Dashboard Modal is Open
                if self.state.session_dashboard_modal.is_some() {
                    if matches!(&logical_key, Key::Named(NamedKey::Escape)) {
                        self.state.session_dashboard_modal = None;
                        self.request_redraw();
                        return;
                    }
                }

                // If a sidebar search box is focused
                if let Some(f_id) = self.state.focused_input {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();

                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            if let Some(inp) = self.state.get_text_input_mut(f_id) {
                                if !inp.text.is_empty() {
                                    inp.text.clear();
                                    inp.cursor = 0;
                                    inp.selection = None;
                                    if f_id == InputFieldId::SnippetSearch {
                                        self.state.refresh_snippets();
                                    } else if f_id == InputFieldId::CommandSearch {
                                        self.state.refresh_command_search();
                                    }
                                }
                            }
                            self.state.focused_input = None;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.handle_key_input("\r");
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(t) = text {
                                self.state.handle_key_input(&t);
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                }

                // If Add Snippet Modal is Open
                if self.state.add_snippet_modal.is_open {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();

                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.add_snippet_modal.is_open = false;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Tab) => {
                            if self.modifiers.shift_key() {
                                if self.state.add_snippet_modal.active_field == 0 {
                                    self.state.add_snippet_modal.active_field = 3;
                                } else {
                                    self.state.add_snippet_modal.active_field -= 1;
                                }
                            } else {
                                self.state.add_snippet_modal.active_field =
                                    (self.state.add_snippet_modal.active_field + 1) % 4;
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.save_snippet_from_modal();
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(ref t) = text {
                                let active_fid = InputFieldId::AddSnippet(
                                    self.state.add_snippet_modal.active_field,
                                );
                                if let Some(inp) = self.state.get_text_input_mut(active_fid) {
                                    inp.insert_str(t);
                                    inp.ensure_cursor_visible(55);
                                    self.request_redraw();
                                    return;
                                }
                            }
                        }
                    }
                }

                // If Key Tool Modal is Open
                if self.state.key_tool_modal.is_open {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();

                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.key_tool_modal.is_open = false;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Tab) => {
                            if self.modifiers.shift_key() {
                                if self.state.key_tool_modal.active_field == 0 {
                                    self.state.key_tool_modal.active_field = 2;
                                } else {
                                    self.state.key_tool_modal.active_field -= 1;
                                }
                            } else {
                                self.state.key_tool_modal.active_field =
                                    (self.state.key_tool_modal.active_field + 1) % 3;
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.execute_key_generation();
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(ref t) = text {
                                let active_fid =
                                    InputFieldId::KeyTool(self.state.key_tool_modal.active_field);
                                if let Some(inp) = self.state.get_text_input_mut(active_fid) {
                                    inp.insert_str(t);
                                    inp.ensure_cursor_visible(40);
                                    self.request_redraw();
                                    return;
                                }
                            }
                        }
                    }
                }

                // If Modal Add Host is Open
                if self.state.add_host_modal.is_open {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();

                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.add_host_modal.is_open = false;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Tab) => {
                            let max_fields = if self.state.add_host_modal.protocol
                                == crate::config::HostProtocol::Ftp
                            {
                                6
                            } else if self.state.add_host_modal.auth_mode == AuthModeChoice::Agent {
                                5
                            } else {
                                6
                            };
                            if self.modifiers.shift_key() {
                                if self.state.add_host_modal.active_field == 0 {
                                    self.state.add_host_modal.active_field = max_fields - 1;
                                } else {
                                    self.state.add_host_modal.active_field -= 1;
                                }
                            } else {
                                self.state.add_host_modal.active_field =
                                    (self.state.add_host_modal.active_field + 1) % max_fields;
                            }
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            self.state.save_host_from_modal(false);
                            self.request_redraw();
                            return;
                        }
                        _ => {
                            if self.state.handle_text_navigation_key(
                                &logical_key,
                                shortcut,
                                self.modifiers.shift_key(),
                            ) {
                                self.request_redraw();
                                return;
                            }
                            if let Some(ref t) = text {
                                self.state.handle_key_input(t);
                                self.request_redraw();
                                return;
                            }
                        }
                    }
                }

                // Modal Palette Navigation
                if self.state.palette_open {
                    self.state.caret_visible = true;
                    self.state.caret_blink_time = Instant::now();

                    match &logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.state.palette_open = false;
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            if !self.state.command_search_results.is_empty() {
                                self.state.selected_search_idx = (self.state.selected_search_idx
                                    + 1)
                                .min(self.state.command_search_results.len().saturating_sub(1));
                                self.request_redraw();
                            }
                            return;
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            if self.state.selected_search_idx > 0 {
                                self.state.selected_search_idx -= 1;
                                self.request_redraw();
                            }
                            return;
                        }
                        Key::Named(NamedKey::ArrowLeft) => {
                            self.state.command_search_input.move_left();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::ArrowRight) => {
                            self.state.command_search_input.move_right();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Delete) => {
                            self.state.command_search_input.delete_forward();
                            self.state.refresh_command_search();
                            self.request_redraw();
                            return;
                        }
                        Key::Named(NamedKey::Enter) => {
                            if let Some(cmd) = self
                                .state
                                .command_search_results
                                .get(self.state.selected_search_idx)
                            {
                                let cmd_text = cmd.command.clone();
                                self.state.palette_open = false;
                                self.state.open_confirm_run_modal(
                                    cmd_text,
                                    "Палитра команд (Ctrl+R)".into(),
                                );
                            } else {
                                self.state.palette_open = false;
                            }
                            self.request_redraw();
                            return;
                        }
                        _ => {}
                    }
                }

                // File Manager Prompt Modal & Keyboard Navigation
                if let Some(fm) = self.state.active_file_manager() {
                    if fm.prompt.is_some() {
                        self.state.caret_visible = true;
                        self.state.caret_blink_time = Instant::now();
                        match &logical_key {
                            Key::Named(NamedKey::Escape) => {
                                if let Some(fm) = self.state.active_file_manager_mut() {
                                    fm.prompt = None;
                                }
                                self.state.focused_input = None;
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::Enter) => {
                                self.state.fm_submit_prompt();
                                self.request_redraw();
                                return;
                            }
                            _ => {
                                if self.state.handle_text_navigation_key(
                                    &logical_key,
                                    shortcut,
                                    self.modifiers.shift_key(),
                                ) {
                                    self.request_redraw();
                                    return;
                                }
                                if let Some(ref t) = text {
                                    self.state.handle_key_input(t);
                                    self.request_redraw();
                                    return;
                                }
                                return;
                            }
                        }
                    }

                    // If Path or Filter input is focused inside File Manager
                    if matches!(
                        self.state.focused_input,
                        Some(InputFieldId::FilePath) | Some(InputFieldId::FileFilter)
                    ) {
                        match &logical_key {
                            Key::Named(NamedKey::Escape) => {
                                if self.state.focused_input == Some(InputFieldId::FileFilter) {
                                    if let Some(fm) = self.state.active_file_manager_mut() {
                                        fm.filter_input.set("");
                                        fm.scroll_offset = 0;
                                    }
                                }
                                self.state.focused_input = None;
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::Enter) => {
                                self.state.handle_key_input("\r");
                                self.request_redraw();
                                return;
                            }
                            _ => {
                                if self.state.handle_text_navigation_key(
                                    &logical_key,
                                    shortcut,
                                    self.modifiers.shift_key(),
                                ) {
                                    self.request_redraw();
                                    return;
                                }
                                if let Some(ref t) = text {
                                    self.state.handle_key_input(t);
                                    self.request_redraw();
                                    return;
                                }
                                return;
                            }
                        }
                    }

                    // Direct keyboard navigation in File Manager list
                    if !self.state.is_modal_open() && self.state.focused_input.is_none() {
                        match &logical_key {
                            Key::Named(NamedKey::ArrowDown) => {
                                if let Some(fm) = self.state.active_file_manager_mut() {
                                    let total = fm.total_rows();
                                    if total > 0 {
                                        let next = fm
                                            .selected_row
                                            .map(|r| (r + 1).min(total - 1))
                                            .unwrap_or(0);
                                        fm.selected_row = Some(next);
                                        if next >= fm.scroll_offset + 12 {
                                            fm.scroll_offset = next.saturating_sub(11);
                                        }
                                    }
                                }
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::ArrowUp) => {
                                if let Some(fm) = self.state.active_file_manager_mut() {
                                    let total = fm.total_rows();
                                    if total > 0 {
                                        let next = fm
                                            .selected_row
                                            .map(|r| r.saturating_sub(1))
                                            .unwrap_or(0);
                                        fm.selected_row = Some(next);
                                        if next < fm.scroll_offset {
                                            fm.scroll_offset = next;
                                        }
                                    }
                                }
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::Enter) => {
                                if let Some(r) = self
                                    .state
                                    .active_file_manager()
                                    .and_then(|fm| fm.selected_row)
                                {
                                    self.state.fm_activate_row(r);
                                    self.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::Backspace) => {
                                self.state.fm_go_up();
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::F5) => {
                                self.state.fm_refresh();
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::F2) => {
                                let entry = self.state.active_file_manager().and_then(|fm| {
                                    fm.selected_row.and_then(|r| fm.entry_at_row(r))
                                });
                                if let Some(e) = entry {
                                    self.state.fm_open_rename_prompt(e);
                                    self.request_redraw();
                                }
                                return;
                            }
                            Key::Named(NamedKey::Delete) => {
                                self.state.fm_open_delete_selected_prompt();
                                self.request_redraw();
                                return;
                            }
                            Key::Named(NamedKey::Escape) => {
                                if let Some(fm) = self.state.active_file_manager_mut() {
                                    fm.context_menu = None;
                                    fm.clear_selection();
                                }
                                self.request_redraw();
                                return;
                            }
                            _ => return,
                        }
                    }
                }

                let app_cursor = self.state.active_terminal_app_cursor_keys();
                let shift = self.modifiers.shift_key();
                let ctrl = self.modifiers.control_key();
                let alt = self.modifiers.alt_key();
                let mod_code = 1
                    + (if shift { 1 } else { 0 })
                    + (if alt { 2 } else { 0 })
                    + (if ctrl { 4 } else { 0 });

                let f_key_seq = |f_num: u8| -> String {
                    if mod_code == 1 {
                        match f_num {
                            1 => "\x1bOP".into(),
                            2 => "\x1bOQ".into(),
                            3 => "\x1bOR".into(),
                            4 => "\x1bOS".into(),
                            5 => "\x1b[15~".into(),
                            6 => "\x1b[17~".into(),
                            7 => "\x1b[18~".into(),
                            8 => "\x1b[19~".into(),
                            9 => "\x1b[20~".into(),
                            10 => "\x1b[21~".into(),
                            11 => "\x1b[23~".into(),
                            12 => "\x1b[24~".into(),
                            _ => String::new(),
                        }
                    } else {
                        match f_num {
                            1 => format!("\x1b[1;{mod_code}P"),
                            2 => format!("\x1b[1;{mod_code}Q"),
                            3 => format!("\x1b[1;{mod_code}R"),
                            4 => format!("\x1b[1;{mod_code}S"),
                            5 => format!("\x1b[15;{mod_code}~"),
                            6 => format!("\x1b[17;{mod_code}~"),
                            7 => format!("\x1b[18;{mod_code}~"),
                            8 => format!("\x1b[19;{mod_code}~"),
                            9 => format!("\x1b[20;{mod_code}~"),
                            10 => format!("\x1b[21;{mod_code}~"),
                            11 => format!("\x1b[23;{mod_code}~"),
                            12 => format!("\x1b[24;{mod_code}~"),
                            _ => String::new(),
                        }
                    }
                };

                match &logical_key {
                    Key::Named(NamedKey::Enter) => {
                        if in_terminal_only && alt {
                            self.state.send_to_active_terminal("\x1b\r");
                        } else {
                            self.state.handle_key_input("\r");
                        }
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Backspace) => {
                        if in_terminal_only && alt {
                            self.state.send_to_active_terminal("\x1b\x7f");
                        } else {
                            self.state
                                .handle_key_input(if ctrl { "\x17" } else { "\x08" });
                        }
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Tab) => {
                        if shift {
                            self.state.send_to_active_terminal("\x1b[Z");
                        } else {
                            self.state.handle_key_input("\t");
                        }
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Escape) => {
                        self.state.send_to_active_terminal("\x1b");
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowUp) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}A")
                        } else if app_cursor {
                            "\x1bOA".into()
                        } else {
                            "\x1b[A".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}B")
                        } else if app_cursor {
                            "\x1bOB".into()
                        } else {
                            "\x1b[B".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}C")
                        } else if app_cursor {
                            "\x1bOC".into()
                        } else {
                            "\x1b[C".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}D")
                        } else if app_cursor {
                            "\x1bOD".into()
                        } else {
                            "\x1b[D".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Home) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}H")
                        } else if app_cursor {
                            "\x1bOH".into()
                        } else {
                            "\x1b[H".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::End) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[1;{mod_code}F")
                        } else if app_cursor {
                            "\x1bOF".into()
                        } else {
                            "\x1b[F".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::PageUp) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[5;{mod_code}~")
                        } else {
                            "\x1b[5~".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::PageDown) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[6;{mod_code}~")
                        } else {
                            "\x1b[6~".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Insert) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[2;{mod_code}~")
                        } else {
                            "\x1b[2~".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Delete) => {
                        let seq = if mod_code > 1 {
                            format!("\x1b[3;{mod_code}~")
                        } else {
                            "\x1b[3~".into()
                        };
                        self.state.send_to_active_terminal(&seq);
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F1) => {
                        self.state.send_to_active_terminal(&f_key_seq(1));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F2) => {
                        self.state.send_to_active_terminal(&f_key_seq(2));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F3) => {
                        self.state.send_to_active_terminal(&f_key_seq(3));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F4) => {
                        self.state.send_to_active_terminal(&f_key_seq(4));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F5) => {
                        self.state.send_to_active_terminal(&f_key_seq(5));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F6) => {
                        self.state.send_to_active_terminal(&f_key_seq(6));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F7) => {
                        self.state.send_to_active_terminal(&f_key_seq(7));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F8) => {
                        self.state.send_to_active_terminal(&f_key_seq(8));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F9) => {
                        self.state.send_to_active_terminal(&f_key_seq(9));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F10) => {
                        self.state.send_to_active_terminal(&f_key_seq(10));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F11) => {
                        self.state.send_to_active_terminal(&f_key_seq(11));
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::F12) => {
                        self.state.send_to_active_terminal(&f_key_seq(12));
                        self.request_redraw();
                    }
                    _ => {
                        if in_terminal_only && (ctrl || alt) {
                            if let Some(seq) = encode_terminal_ctrl_or_alt(
                                &physical_key,
                                &logical_key,
                                text.as_deref(),
                                ctrl,
                                alt,
                                shift,
                            ) {
                                self.state.send_to_active_terminal(&seq);
                                self.request_redraw();
                                return;
                            }
                        }
                        if let Some(txt) = text {
                            self.state.handle_key_input(txt.as_str());
                            self.request_redraw();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let mut need_redraw = false;

        let events_polled = self.state.poll_events();
        if events_polled {
            need_redraw = true;
        }

        // Continuous edge auto-scroll when dragging mouse selection above/below terminal viewport
        if self.state.is_mouse_selecting
            && self.state.last_auto_scroll.elapsed() >= Duration::from_millis(45)
        {
            let scale_factor = self
                .window
                .as_ref()
                .map(|w| w.scale_factor())
                .unwrap_or(1.0);
            let win_size = self
                .window
                .as_ref()
                .map(|w| w.inner_size())
                .unwrap_or(WinitPhysicalSize::new(1120, 720));
            let logical_x = self.cursor_pos.0 / scale_factor;
            let logical_y = self.cursor_pos.1 / scale_factor;
            let h = (win_size.height as f64) / scale_factor;
            if self.state.auto_scroll_selection(logical_x, logical_y, h) {
                self.state.last_auto_scroll = Instant::now();
                need_redraw = true;
            }
        }

        if self.state.update_caret() {
            // Only redraw if a caret is actually visible on screen (search focused, modal open, palette open, or terminal open)
            if self.state.focused_input.is_some()
                || self.state.add_host_modal.is_open
                || self.state.key_tool_modal.is_open
                || self.state.add_snippet_modal.is_open
                || self.state.palette_open
                || !self.state.tabs.is_empty()
            {
                need_redraw = true;
            }
        }

        // Automatic tooltip display after 350ms hover delay
        if let Some(tt) = &self.state.tooltip {
            let el = tt.hover_start.elapsed();
            if el >= Duration::from_millis(350) && el < Duration::from_millis(420) {
                need_redraw = true;
            }
        }

        if self.state.settings_modal.is_some() {
            let cur_status = self.state.update_status.read().clone();
            if cur_status != self.last_update_status {
                self.last_update_status = cur_status;
                need_redraw = true;
            }
        }

        if need_redraw {
            self.request_redraw();
        }

        if events_polled || self.state.has_pending_events() {
            // If we processed events or there are still more in the queue, poll immediately
            event_loop.set_control_flow(ControlFlow::Poll);
        } else {
            // Set responsive wait duration for caret blink / tooltip
            event_loop.set_control_flow(ControlFlow::wait_duration(Duration::from_millis(16)));
        }
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic".to_string()
        };
        let backtrace = std::backtrace::Backtrace::capture();
        let log_msg = format!(
            "=== EvertySSH CRASH REPORT ===\nTime: {:?}\nLocation: {}\nError: {}\nBacktrace:\n{}\n",
            std::time::SystemTime::now(),
            location,
            payload,
            backtrace
        );
        eprintln!("{}", log_msg);
        let _ = std::fs::write("crash.log", &log_msg);
        if let Some(h) = dirs::home_dir() {
            let _ = std::fs::create_dir_all(h.join(".evertyssh"));
            let _ = std::fs::write(h.join(".evertyssh").join("crash.log"), &log_msg);
        }
        let _ = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("EvertySSH - Ошибка")
            .set_description(&format!(
                "Приложение аварийно завершило работу:\n{}\n\nПодробности записаны в crash.log",
                payload
            ))
            .show();
    }));

    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio runtime");

    let tokio_handle = tokio_runtime.handle().clone();

    let event_loop = EventLoop::new().expect("Failed to create winit event loop");
    let mut app = match EvertySshApp::new(tokio_handle) {
        Ok(app) => app,
        Err(error) => {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("EvertySSH — Configuration error")
                .set_description(format!(
                    "{error}\n\nStartup stopped. Your configuration has not been replaced."
                ))
                .show();
            return;
        }
    };
    event_loop.run_app(&mut app).expect("Application run error");
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

    #[test]
    fn test_encode_nano_ctrl_shortcuts_en_and_ru() {
        let cases: &[(KeyCode, &str, &str, u8)] = &[
            (KeyCode::KeyG, "g", "п", 0x07),        // ^G Help
            (KeyCode::KeyO, "o", "щ", 0x0f),        // ^O Write Out
            (KeyCode::KeyX, "x", "ч", 0x18),        // ^X Exit
            (KeyCode::KeyR, "r", "к", 0x12),        // ^R Read File
            (KeyCode::KeyF, "f", "а", 0x06),        // ^F Where Is
            (KeyCode::KeyK, "k", "л", 0x0b),        // ^K Cut
            (KeyCode::KeyT, "t", "е", 0x14),        // ^T Execute
            (KeyCode::KeyC, "c", "с", 0x03),        // ^C Location
            (KeyCode::KeyU, "u", "г", 0x15),        // ^U Paste
            (KeyCode::KeyJ, "j", "о", 0x0a),        // ^J Justify
            (KeyCode::KeyB, "b", "и", 0x02),        // ^B Where Was
            (KeyCode::KeyW, "w", "ц", 0x17),        // ^W Where Is
            (KeyCode::Backslash, "\\", "\\", 0x1c), // ^\ Replace
            (KeyCode::Slash, "/", ".", 0x1f),       // ^/ Go To Line
        ];

        for &(code, en, ru, expected) in cases {
            let expected_str = String::from(expected as char);
            // English layout (even when Windows delivers literal char in `text`)
            let res_en = encode_terminal_ctrl_or_alt(
                &PhysicalKey::Code(code),
                &Key::Character(en.into()),
                Some(en),
                true,
                false,
                false,
            );
            assert_eq!(res_en, Some(expected_str.clone()), "EN Ctrl+{en}");

            // Russian layout
            let res_ru = encode_terminal_ctrl_or_alt(
                &PhysicalKey::Code(code),
                &Key::Character(ru.into()),
                Some(ru),
                true,
                false,
                false,
            );
            assert_eq!(res_ru, Some(expected_str), "RU Ctrl+{en}");
        }

        // ^Space -> NUL (0x00)
        let res_space = encode_terminal_ctrl_or_alt(
            &PhysicalKey::Code(KeyCode::Space),
            &Key::Named(NamedKey::Space),
            Some(" "),
            true,
            false,
            false,
        );
        assert_eq!(res_space, Some(String::from('\0')));
    }

    #[test]
    fn test_encode_nano_meta_alt_shortcuts() {
        let cases: &[(KeyCode, &str, bool, &str)] = &[
            (KeyCode::KeyU, "u", false, "\x1bu"),         // M-U Undo
            (KeyCode::KeyE, "e", false, "\x1be"),         // M-E Redo
            (KeyCode::KeyA, "a", false, "\x1ba"),         // M-A Set Mark
            (KeyCode::Digit6, "6", false, "\x1b6"),       // M-6 Copy
            (KeyCode::BracketRight, "]", false, "\x1b]"), // M-] To Bracket
            (KeyCode::KeyB, "b", false, "\x1bb"),         // M-B Previous
            (KeyCode::KeyF, "f", false, "\x1bf"),         // M-F Next
            (KeyCode::KeyU, "г", false, "\x1bu"),         // M-U on RU layout
            (KeyCode::Digit6, "^", true, "\x1b^"),        // M-^ (Alt+Shift+6)
        ];

        for &(code, logical, shift, expected) in cases {
            let res = encode_terminal_ctrl_or_alt(
                &PhysicalKey::Code(code),
                &Key::Character(logical.into()),
                None,
                false,
                true,
                shift,
            );
            assert_eq!(res.as_deref(), Some(expected), "Alt+{code:?}");
        }
    }

    #[test]
    fn test_encode_windows_altgr_printable_passthrough() {
        // AltGr on Windows/European keyboards sets ctrl=true, alt=true and delivers printable text
        let res = encode_terminal_ctrl_or_alt(
            &PhysicalKey::Code(KeyCode::KeyQ),
            &Key::Character("@".into()),
            Some("@"),
            true,
            true,
            false,
        );
        assert_eq!(res.as_deref(), Some("@"));
    }
}
