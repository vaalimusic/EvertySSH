use super::*;

impl AppState {
    pub fn get_available_jump_hosts(&self) -> Vec<&HostConfig> {
        let editing_id = self.add_host_modal.editing_id.as_deref();
        self.hosts_doc
            .hosts
            .iter()
            .filter(|h| Some(h.id.as_str()) != editing_id)
            .collect()
    }

    pub fn cycle_jump_host(&mut self, next: bool) {
        let hosts = self.get_available_jump_hosts();
        let total = hosts.len() + 1;
        let cur_idx = if let Some(ref cur_id) = self.add_host_modal.jump_host_id {
            hosts
                .iter()
                .position(|h| &h.id == cur_id)
                .unwrap_or(hosts.len())
        } else {
            hosts.len()
        };

        let new_idx = if next {
            (cur_idx + 1) % total
        } else if cur_idx == 0 {
            total.saturating_sub(1)
        } else {
            cur_idx - 1
        };

        if new_idx < hosts.len() {
            self.add_host_modal.jump_host_id = Some(hosts[new_idx].id.clone());
        } else {
            self.add_host_modal.jump_host_id = None;
        }
    }

    pub fn set_add_host_protocol(&mut self, proto: crate::config::HostProtocol) {
        let old = self.add_host_modal.protocol;
        if old == proto {
            return;
        }
        self.add_host_modal.protocol = proto;
        // Auto-adjust default port only if the user hasn't entered a custom port
        let cur_port = self.add_host_modal.port.text.trim();
        if cur_port.is_empty() || cur_port == "22" || cur_port == "21" {
            self.add_host_modal
                .port
                .set(proto.default_port().to_string());
        }
        if proto == crate::config::HostProtocol::Ftp {
            self.add_host_modal.auth_mode = AuthModeChoice::Password;
            self.add_host_modal.use_jump_host = false;
            if self.add_host_modal.username.text.trim() == "root" {
                self.add_host_modal.username.set("ftpuser");
            }
        } else if old == crate::config::HostProtocol::Ftp
            && self.add_host_modal.username.text.trim() == "ftpuser"
        {
            self.add_host_modal.username.set("root");
        }
    }

    pub fn open_add_host_dialog(&mut self) {
        self.add_host_modal = AddHostModal {
            is_open: true,
            is_editing: false,
            editing_id: None,
            protocol: crate::config::HostProtocol::Ssh,
            name: TextInput::default(),
            hostname: TextInput::default(),
            port: TextInput::new("22"),
            username: TextInput::new("root"),
            group: TextInput::new("Production"),
            auth_mode: AuthModeChoice::Agent,
            key_path: TextInput::new("~/.ssh/id_ed25519"),
            password: TextInput::default(),
            show_password: false,
            badge_color: "#2dd4bf".into(),
            active_field: 0,
            use_jump_host: false,
            jump_host_id: None,
            jump_custom_addr: TextInput::default(),
            error_msg: None,
        };
        self.caret_visible = true;
        self.caret_blink_time = std::time::Instant::now();
    }

    pub fn open_edit_host_dialog(&mut self, host_idx: usize) {
        if let Some(host) = self.hosts_doc.hosts.get(host_idx) {
            let (auth_mode, key_path, password) = match &host.auth {
                AuthConfig::Agent => (
                    AuthModeChoice::Agent,
                    "~/.ssh/id_ed25519".into(),
                    String::new(),
                ),
                AuthConfig::Key { path, .. } => (
                    AuthModeChoice::Key,
                    path.to_string_lossy().to_string(),
                    String::new(),
                ),
                AuthConfig::Password { password } => (
                    AuthModeChoice::Password,
                    String::new(),
                    password.clone().unwrap_or_default(),
                ),
            };

            let (use_jump_host, jump_host_id, jump_custom_addr) = match &host.jump_host {
                Some(jh) => {
                    let (jid, caddr) = if let Some(ref hid) = jh.host_id {
                        (Some(hid.clone()), String::new())
                    } else {
                        let addr = if jh.username.is_empty() {
                            format!("{}:{}", jh.hostname, jh.port)
                        } else {
                            format!("{}@{}:{}", jh.username, jh.hostname, jh.port)
                        };
                        (None, addr)
                    };
                    (true, jid, TextInput::new(caddr))
                }
                None => (false, None, TextInput::default()),
            };

            self.add_host_modal = AddHostModal {
                is_open: true,
                is_editing: true,
                editing_id: Some(host.id.clone()),
                protocol: host.protocol,
                name: TextInput::new(&host.name),
                hostname: TextInput::new(&host.hostname),
                port: TextInput::new(host.port.to_string()),
                username: TextInput::new(&host.username),
                group: TextInput::new(host.group.clone().unwrap_or_else(|| "General".into())),
                auth_mode,
                key_path: TextInput::new(key_path),
                password: TextInput::new(password),
                show_password: false,
                badge_color: host.badge_color.clone().unwrap_or_else(|| "#2dd4bf".into()),
                active_field: 0,
                use_jump_host,
                jump_host_id,
                jump_custom_addr,
                error_msg: None,
            };
            self.caret_visible = true;
            self.caret_blink_time = std::time::Instant::now();
        }
    }

    pub fn save_host_from_modal(&mut self, connect_immediately: bool) -> bool {
        let name = self.add_host_modal.name.text.trim().to_string();
        let hostname = self.add_host_modal.hostname.text.trim().to_string();

        if name.is_empty() {
            self.add_host_modal.error_msg = Some("Укажите имя сервера".into());
            return false;
        }
        if hostname.is_empty() {
            self.add_host_modal.error_msg = Some("Укажите адрес хоста/IP".into());
            return false;
        }

        let protocol = self.add_host_modal.protocol;
        let port: u16 = self
            .add_host_modal
            .port
            .text
            .trim()
            .parse()
            .unwrap_or_else(|_| protocol.default_port());
        let username = if self.add_host_modal.username.text.trim().is_empty() {
            if protocol == crate::config::HostProtocol::Ftp {
                "anonymous".to_string()
            } else {
                "root".to_string()
            }
        } else {
            self.add_host_modal.username.text.trim().to_string()
        };

        let auth = if protocol == crate::config::HostProtocol::Ftp {
            AuthConfig::Password {
                password: if self.add_host_modal.password.text.is_empty() {
                    None
                } else {
                    Some(self.add_host_modal.password.text.clone())
                },
            }
        } else {
            match self.add_host_modal.auth_mode {
                AuthModeChoice::Agent => AuthConfig::Agent,
                AuthModeChoice::Key => {
                    let kp = self.add_host_modal.key_path.text.trim();
                    let p = if kp.starts_with("~/") {
                        if let Some(h) = dirs::home_dir() {
                            h.join(&kp[2..])
                        } else {
                            PathBuf::from(kp)
                        }
                    } else {
                        PathBuf::from(kp)
                    };
                    AuthConfig::Key {
                        path: p,
                        passphrase: None,
                    }
                }
                AuthModeChoice::Password => AuthConfig::Password {
                    password: Some(self.add_host_modal.password.text.clone()),
                },
            }
        };

        let jump_host =
            if protocol != crate::config::HostProtocol::Ftp && self.add_host_modal.use_jump_host {
                if let Some(ref hid) = self.add_host_modal.jump_host_id {
                    Some(JumpHostConfig {
                        host_id: Some(hid.clone()),
                        ..Default::default()
                    })
                } else {
                    let custom = self.add_host_modal.jump_custom_addr.text.trim();
                    if !custom.is_empty() {
                        let (user_part, rest) = if let Some((u, r)) = custom.split_once('@') {
                            (u.to_string(), r)
                        } else {
                            ("root".to_string(), custom)
                        };
                        let (host_part, port_part) = if let Some((h, p)) = rest.split_once(':') {
                            (h.to_string(), p.parse::<u16>().unwrap_or(22))
                        } else {
                            (rest.to_string(), 22)
                        };
                        Some(JumpHostConfig {
                            host_id: None,
                            hostname: host_part,
                            port: port_part,
                            username: user_part,
                            auth: AuthConfig::Agent,
                        })
                    } else {
                        None
                    }
                }
            } else {
                None
            };

        let id = self
            .add_host_modal
            .editing_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let new_host = HostConfig {
            secret_ref: None,
            id: id.clone(),
            name,
            hostname,
            port,
            username,
            protocol,
            group: Some(self.add_host_modal.group.text.trim().to_string()),
            tags: vec![],
            badge_color: Some(self.add_host_modal.badge_color.clone()),
            auth,
            default_command: None,
            env: HashMap::new(),
            jump_host,
            bookmarks: vec![],
        };

        let mut proposed = self.hosts_doc.clone();
        if self.add_host_modal.is_editing {
            if let Some(idx) = proposed.hosts.iter().position(|h| h.id == id) {
                let mut edited = new_host.clone();
                edited
                    .secret_ref
                    .clone_from(&proposed.hosts[idx].secret_ref);
                edited.env.clone_from(&proposed.hosts[idx].env);
                edited
                    .default_command
                    .clone_from(&proposed.hosts[idx].default_command);
                edited.tags.clone_from(&proposed.hosts[idx].tags);
                edited.bookmarks.clone_from(&proposed.hosts[idx].bookmarks);
                if let (
                    AuthConfig::Key {
                        path: old_path,
                        passphrase,
                    },
                    AuthConfig::Key {
                        path,
                        passphrase: edited_pass,
                    },
                ) = (&proposed.hosts[idx].auth, &mut edited.auth)
                {
                    if path == old_path {
                        edited_pass.clone_from(passphrase);
                    }
                }
                proposed.hosts[idx] = edited;
            }
        } else {
            proposed.hosts.push(new_host.clone());
        }
        if let Err(e) = self.commit_document(proposed) {
            self.add_host_modal.error_msg = Some(e);
            return false;
        }
        self.add_host_modal.password = TextInput::default();
        self.add_host_modal.is_open = false;

        if connect_immediately {
            if let Some(saved) = self
                .hosts_doc
                .hosts
                .iter()
                .find(|host| host.id == id)
                .cloned()
            {
                self.connect_to_host(saved);
            }
        }

        true
    }

    pub fn accept_host_key(&mut self) {
        if let Some(mut modal) = self.host_key_modal.take() {
            if let Some(tx) = modal.response_tx.take() {
                let _ = tx.send(true);
            }
        }
        self.advance_host_key_prompt();
    }

    pub fn reject_host_key(&mut self) {
        if let Some(mut modal) = self.host_key_modal.take() {
            if let Some(tx) = modal.response_tx.take() {
                let _ = tx.send(false);
            }
        }
        self.advance_host_key_prompt();
    }

    pub fn open_confirm_delete_host(&mut self, host_idx: usize) {
        if !self.hosts_doc.settings.confirm_delete {
            self.delete_host(host_idx);
            return;
        }
        if let Some(h) = self.hosts_doc.hosts.get(host_idx) {
            self.confirm_delete_modal = Some(ConfirmDeleteHostModal {
                is_open: true,
                host_idx,
                host_name: h.name.clone(),
                host_address: format!("{}@{}:{}", h.username, h.hostname, h.port),
            });
        }
    }

    pub fn execute_confirm_delete_host(&mut self) {
        if let Some(m) = self.confirm_delete_modal.take() {
            self.delete_host(m.host_idx);
        }
    }

    pub fn open_confirm_run_modal(&mut self, command: String, source_title: String) {
        let (is_dangerous, danger_reason) = check_dangerous_command(&command);
        let (target_tab_title, can_execute) = if let Some(tab) = self.tabs.get(self.active_tab) {
            let is_connected = tab
                .handle
                .as_ref()
                .map_or(false, |h| *h.is_connected.read());
            if is_connected {
                (format!("{} ({})", tab.title, tab.host_address), true)
            } else {
                (format!("{} (отключен)", tab.title), false)
            }
        } else {
            ("Нет активных сессий терминала".into(), false)
        };

        self.confirm_run_modal = Some(ConfirmRunCommandModal {
            paste: false,
            target_session_id: self.tabs.get(self.active_tab).map(|t| t.id.clone()),
            is_open: true,
            command,
            source_title,
            is_dangerous,
            danger_reason,
            target_tab_title,
            can_execute,
            copied_feedback: false,
        });
    }

    pub fn execute_confirm_run_command(&mut self) {
        if let Some(modal) = self.confirm_run_modal.take() {
            let Some(index) = self
                .tabs
                .iter()
                .position(|tab| Some(&tab.id) == modal.target_session_id.as_ref())
            else {
                return;
            };
            if !modal.can_execute
                || !self.tabs[index]
                    .handle
                    .as_ref()
                    .is_some_and(|h| *h.is_connected.read())
            {
                return;
            }
            let text = if modal.paste {
                crate::paste::encode(
                    &modal.command,
                    self.tabs[index].terminal.screen.bracketed_paste,
                )
            } else {
                format!("{}\r", modal.command)
            };
            self.send_to_terminal(index, &text);
        }
    }

    pub fn delete_host(&mut self, host_idx: usize) {
        if host_idx < self.hosts_doc.hosts.len() {
            let mut proposed = self.hosts_doc.clone();
            proposed.hosts.remove(host_idx);
            if let Err(e) = self.commit_document(proposed) {
                self.show_error(&e);
            }
        }
    }

    pub fn open_add_snippet_dialog(&mut self) {
        self.add_snippet_modal = AddSnippetModal {
            is_open: true,
            is_editing: false,
            editing_id: None,
            title: TextInput::default(),
            command: TextInput::default(),
            category: TextInput::new("General"),
            description: TextInput::default(),
            active_field: 0,
            error_msg: None,
        };
        self.caret_visible = true;
        self.caret_blink_time = std::time::Instant::now();
    }

    pub fn open_edit_snippet_dialog(&mut self, snip_idx: usize) {
        if let Some(snip) = self.snippets.get(snip_idx) {
            self.add_snippet_modal = AddSnippetModal {
                is_open: true,
                is_editing: true,
                editing_id: Some(snip.id),
                title: TextInput::new(&snip.title),
                command: TextInput::new(&snip.command),
                category: TextInput::new(snip.category.clone().unwrap_or_else(|| "General".into())),
                description: TextInput::new(snip.description.clone().unwrap_or_default()),
                active_field: 0,
                error_msg: None,
            };
            self.caret_visible = true;
            self.caret_blink_time = std::time::Instant::now();
        }
    }

    pub fn open_confirm_delete_snippet_modal(&mut self, snip_idx: usize) {
        if let Some(snip) = self.snippets.get(snip_idx) {
            self.confirm_delete_snippet_modal = Some(ConfirmDeleteSnippetModal {
                is_open: true,
                snippet_id: snip.id,
                snippet_title: snip.title.clone(),
                snippet_command: snip.command.clone(),
            });
        }
    }

    pub fn execute_confirm_delete_snippet(&mut self) {
        if let Some(m) = self.confirm_delete_snippet_modal.take() {
            self.delete_snippet_by_id(m.snippet_id);
        }
    }

    pub fn save_snippet_from_modal(&mut self) -> bool {
        let title = self.add_snippet_modal.title.text.trim().to_string();
        let command = self.add_snippet_modal.command.text.trim().to_string();
        let category = self.add_snippet_modal.category.text.trim().to_string();
        let description = self.add_snippet_modal.description.text.trim().to_string();

        if title.is_empty() {
            self.add_snippet_modal.error_msg = Some("Укажите название сниппета".into());
            return false;
        }
        if command.is_empty() {
            self.add_snippet_modal.error_msg = Some("Укажите команду".into());
            return false;
        }

        let cat_opt = if category.is_empty() {
            None
        } else {
            Some(category.as_str())
        };
        let desc_opt = if description.is_empty() {
            None
        } else {
            Some(description.as_str())
        };

        let result = if self.add_snippet_modal.is_editing {
            if let Some(id) = self.add_snippet_modal.editing_id {
                self.db
                    .update_snippet(id, &title, &command, cat_opt, desc_opt)
            } else {
                self.db
                    .add_snippet(&title, &command, cat_opt, desc_opt)
                    .map(|_| ())
            }
        } else {
            self.db
                .add_snippet(&title, &command, cat_opt, desc_opt)
                .map(|_| ())
        };

        if result.is_ok() {
            self.add_snippet_modal.is_open = false;
            self.refresh_snippets();
            true
        } else {
            self.add_snippet_modal.error_msg = Some("Ошибка при сохранении сниппета".into());
            false
        }
    }

    pub fn delete_snippet_by_id(&mut self, id: i64) {
        let _ = self.db.delete_snippet(id);
        self.refresh_snippets();
    }
}
