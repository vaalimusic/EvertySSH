use chrono::NaiveDateTime;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::config::{AuthConfig, HostConfig};
use crate::transfer::{join_remote_path, EntryKind, ProgressReporter, RemoteEntry};

const FTP_IO_TIMEOUT: Duration = Duration::from_secs(25);
const FTP_BUFFER_SIZE: usize = 64 * 1024;

pub struct FtpClient {
    reader: BufReader<tokio::io::ReadHalf<TcpStream>>,
    writer: tokio::io::WriteHalf<TcpStream>,
    peer_host: String,
    supports_mlsd: bool,
}

impl FtpClient {
    pub async fn connect(host: &HostConfig) -> Result<Self, String> {
        let addr = format!("{}:{}", host.hostname, host.port);
        let stream = tokio::time::timeout(
            FTP_IO_TIMEOUT,
            TcpStream::connect((host.hostname.as_str(), host.port)),
        )
        .await
        .map_err(|_| format!("Таймаут подключения к FTP серверу {addr} (25 сек)"))?
        .map_err(|e| format!("Не удалось подключиться к FTP {addr}: {e}"))?;

        let _ = stream.set_nodelay(true);
        let (r, w) = tokio::io::split(stream);
        let mut client = Self {
            reader: BufReader::with_capacity(16 * 1024, r),
            writer: w,
            peer_host: host.hostname.clone(),
            supports_mlsd: false,
        };

        // Read welcome banner (220)
        let (code, msg) = client.read_response().await?;
        if code != 220 {
            return Err(format!("FTP сервер отклонил соединение ({code}): {msg}"));
        }

        // Authenticate
        let username = if host.username.trim().is_empty() {
            "anonymous"
        } else {
            host.username.trim()
        };
        let password = match &host.auth {
            AuthConfig::Password { password } => {
                let p = password.as_deref().unwrap_or("");
                if p.is_empty() && username.eq_ignore_ascii_case("anonymous") {
                    "anonymous@evertyssh"
                } else {
                    p
                }
            }
            _ => "anonymous@evertyssh",
        };
        let (u_code, u_msg) = client.command(&format!("USER {username}")).await?;
        match u_code {
            230 => {} // Logged in without password
            331 => {
                let (p_code, p_msg) = client.command(&format!("PASS {password}")).await?;
                if p_code != 230 {
                    return Err(format!(
                        "Ошибка входа FTP для '{username}' ({p_code}): {p_msg}"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "FTP сервер отклонил пользователя '{username}' ({u_code}): {u_msg}"
                ));
            }
        }

        // Probe server features (MLSD / UTF8)
        if let Ok((211, feat_msg)) = client.command("FEAT").await {
            let upper = feat_msg.to_uppercase();
            client.supports_mlsd = upper.contains("MLSD");
            if upper.contains("UTF8") {
                let _ = client.command("OPTS UTF8 ON").await;
            }
        }

        // Binary mode for fast, exact transfers
        let _ = client.command("TYPE I").await;

        Ok(client)
    }

    async fn write_line(&mut self, line: &str) -> Result<(), String> {
        let mut buf = Vec::with_capacity(line.len() + 2);
        buf.extend_from_slice(line.as_bytes());
        buf.extend_from_slice(b"\r\n");
        tokio::time::timeout(FTP_IO_TIMEOUT, self.writer.write_all(&buf))
            .await
            .map_err(|_| "Таймаут отправки FTP команды".to_string())?
            .map_err(|e| format!("Ошибка отправки FTP команды: {e}"))?;
        let _ = self.writer.flush().await;
        Ok(())
    }

    async fn read_response(&mut self) -> Result<(u16, String), String> {
        let mut first_line = String::new();
        let n = tokio::time::timeout(FTP_IO_TIMEOUT, self.reader.read_line(&mut first_line))
            .await
            .map_err(|_| "Таймаут ожидания ответа от FTP сервера".to_string())?
            .map_err(|e| format!("FTP соединение прервано: {e}"))?;
        if n == 0 {
            return Err("FTP сервер закрыл соединение".into());
        }
        let trimmed = first_line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.len() < 3 {
            return Err(format!("Некорректный ответ FTP: '{trimmed}'"));
        }
        let code: u16 = trimmed[..3]
            .parse()
            .map_err(|_| format!("Некорректный код ответа FTP: '{trimmed}'"))?;
        let mut full = trimmed.to_string();

        // Multi-line FTP reply: "220-..." continues until "220 ..."
        if trimmed.as_bytes().get(3) == Some(&b'-') {
            let end_prefix = format!("{code:03} ");
            loop {
                let mut next = String::new();
                let m = tokio::time::timeout(FTP_IO_TIMEOUT, self.reader.read_line(&mut next))
                    .await
                    .map_err(|_| "Таймаут чтения многострочного ответа FTP".to_string())?
                    .map_err(|e| format!("Ошибка чтения ответа FTP: {e}"))?;
                if m == 0 {
                    break;
                }
                let t = next.trim_end_matches(&['\r', '\n'][..]);
                full.push('\n');
                full.push_str(t);
                if t.starts_with(&end_prefix) {
                    break;
                }
            }
        }
        Ok((code, full))
    }

    async fn command(&mut self, cmd: &str) -> Result<(u16, String), String> {
        self.write_line(cmd).await?;
        self.read_response().await
    }

    pub async fn noop(&mut self) -> Result<(), String> {
        let (code, msg) = self.command("NOOP").await?;
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(format!("FTP NOOP ({code}): {msg}"))
        }
    }

    pub async fn quit(&mut self) -> Result<(), String> {
        let _ = self.command("QUIT").await;
        Ok(())
    }

    pub async fn pwd(&mut self) -> Result<String, String> {
        let (code, msg) = self.command("PWD").await?;
        if code != 257 {
            return Err(format!("FTP PWD ({code}): {msg}"));
        }
        // RFC 959: 257 "/path/here" is current directory.
        if let Some(start) = msg.find('"') {
            if let Some(end) = msg[start + 1..].find('"') {
                let path = msg[start + 1..start + 1 + end].replace("\"\"", "\"");
                return Ok(if path.is_empty() { "/".into() } else { path });
            }
        }
        Ok("/".into())
    }

    pub async fn cwd(&mut self, path: &str) -> Result<(), String> {
        let (code, msg) = self.command(&format!("CWD {path}")).await?;
        if code == 250 {
            Ok(())
        } else {
            Err(format!("Не удалось перейти в '{path}' ({code}): {msg}"))
        }
    }

    pub async fn size(&mut self, path: &str) -> Result<u64, String> {
        let (code, msg) = self.command(&format!("SIZE {path}")).await?;
        if code == 213 {
            let num_str = msg.split_whitespace().nth(1).unwrap_or("0");
            Ok(num_str.parse::<u64>().unwrap_or(0))
        } else {
            Err(format!("FTP SIZE ({code}): {msg}"))
        }
    }

    async fn open_passive_data_stream(&mut self) -> Result<TcpStream, String> {
        // Prefer EPSV (RFC 2428) — NAT & IPv6 friendly
        if let Ok((229, msg)) = self.command("EPSV").await {
            if let Some(port) = parse_epsv_port(&msg) {
                let s = tokio::time::timeout(
                    FTP_IO_TIMEOUT,
                    TcpStream::connect((self.peer_host.as_str(), port)),
                )
                .await
                .map_err(|_| "Таймаут открытия канала данных FTP (EPSV)".to_string())?
                .map_err(|e| format!("Ошибка подключения канала данных FTP (EPSV): {e}"))?;
                return Ok(s);
            }
        }

        // Fallback to classic PASV (RFC 959)
        let (code, msg) = self.command("PASV").await?;
        if code != 227 {
            return Err(format!("Сервер отклонил PASV режим ({code}): {msg}"));
        }
        let (ip, port) = parse_pasv_addr(&msg)
            .ok_or_else(|| format!("Не удалось разобрать адрес PASV: {msg}"))?;
        // Use peer_host if server advertises unroutable private/zero IP behind NAT
        let target_host = if ip == "0.0.0.0" {
            self.peer_host.as_str()
        } else {
            ip.as_str()
        };
        let s = tokio::time::timeout(FTP_IO_TIMEOUT, TcpStream::connect((target_host, port)))
            .await
            .map_err(|_| "Таймаут открытия канала данных FTP (PASV)".to_string())?
            .map_err(|e| format!("Ошибка подключения канала данных FTP (PASV): {e}"))?;
        Ok(s)
    }

    pub async fn list_dir(&mut self, path: &str) -> Result<Vec<RemoteEntry>, String> {
        self.cwd(path).await?;
        let base_path = self.pwd().await.unwrap_or_else(|_| path.to_string());

        // Try MLSD first if supported
        if self.supports_mlsd {
            if let Ok(entries) = self.list_mlsd(&base_path).await {
                return Ok(entries);
            }
        }

        // Fallback to standard LIST
        let mut data = self.open_passive_data_stream().await?;
        let (code, msg) = self.command("LIST").await?;
        if code != 150 && code != 125 {
            return Err(format!("FTP LIST ({code}): {msg}"));
        }
        let mut raw = Vec::new();
        tokio::time::timeout(FTP_IO_TIMEOUT, data.read_to_end(&mut raw))
            .await
            .map_err(|_| "Таймаут чтения списка файлов FTP".to_string())?
            .map_err(|e| format!("Ошибка чтения списка FTP: {e}"))?;
        drop(data);
        let (fin_code, fin_msg) = self.read_response().await?;
        if fin_code != 226 && fin_code != 250 {
            return Err(format!(
                "FTP LIST завершён с ошибкой ({fin_code}): {fin_msg}"
            ));
        }

        let text = String::from_utf8_lossy(&raw);
        let mut entries = Vec::new();
        for line in text.lines() {
            if let Some(e) = parse_list_line(line, &base_path) {
                if e.name != "." && e.name != ".." {
                    entries.push(e);
                }
            }
        }
        Ok(entries)
    }

    async fn list_mlsd(&mut self, base_path: &str) -> Result<Vec<RemoteEntry>, String> {
        let mut data = self.open_passive_data_stream().await?;
        let (code, msg) = self.command("MLSD").await?;
        if code != 150 && code != 125 {
            return Err(format!("FTP MLSD ({code}): {msg}"));
        }
        let mut raw = Vec::new();
        tokio::time::timeout(FTP_IO_TIMEOUT, data.read_to_end(&mut raw))
            .await
            .map_err(|_| "Таймаут чтения MLSD".to_string())?
            .map_err(|e| format!("Ошибка чтения MLSD: {e}"))?;
        drop(data);
        let (fin_code, fin_msg) = self.read_response().await?;
        if fin_code != 226 && fin_code != 250 {
            return Err(format!("FTP MLSD ({fin_code}): {fin_msg}"));
        }

        let text = String::from_utf8_lossy(&raw);
        let mut entries = Vec::new();
        for line in text.lines() {
            if let Some(e) = parse_mlsd_line(line, base_path) {
                if e.name != "." && e.name != ".." {
                    entries.push(e);
                }
            }
        }
        Ok(entries)
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let (code, msg) = self.command(&format!("MKD {path}")).await?;
        if code == 257 || code == 250 {
            Ok(())
        } else {
            Err(format!("Не удалось создать папку ({code}): {msg}"))
        }
    }

    pub async fn delete_file(&mut self, path: &str) -> Result<(), String> {
        let (code, msg) = self.command(&format!("DELE {path}")).await?;
        if code == 250 {
            Ok(())
        } else {
            Err(format!("Не удалось удалить файл ({code}): {msg}"))
        }
    }

    pub async fn rmdir(&mut self, path: &str) -> Result<(), String> {
        let (code, msg) = self.command(&format!("RMD {path}")).await?;
        if code == 250 {
            Ok(())
        } else {
            Err(format!("Не удалось удалить папку ({code}): {msg}"))
        }
    }

    pub async fn remove_dir_recursive(&mut self, path: &str) -> Result<(), String> {
        let mut stack = vec![(path.to_string(), false)];
        while let Some((cur, visited)) = stack.pop() {
            if visited {
                self.rmdir(&cur).await?;
            } else {
                stack.push((cur.clone(), true));
                let entries = self.list_dir(&cur).await?;
                for e in entries {
                    if e.kind == EntryKind::Directory {
                        stack.push((e.path, false));
                    } else {
                        self.delete_file(&e.path).await?;
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<(), String> {
        let (c1, m1) = self.command(&format!("RNFR {old_path}")).await?;
        if c1 != 350 {
            return Err(format!("FTP RNFR ({c1}): {m1}"));
        }
        let (c2, m2) = self.command(&format!("RNTO {new_path}")).await?;
        if c2 == 250 {
            Ok(())
        } else {
            Err(format!("FTP RNTO ({c2}): {m2}"))
        }
    }

    pub async fn site_chmod(&mut self, path: &str, mode: u32) -> Result<(), String> {
        let (code, msg) = self
            .command(&format!("SITE CHMOD {:o} {path}", mode & 0o7777))
            .await?;
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(format!("FTP SITE CHMOD ({code}): {msg}"))
        }
    }

    pub async fn download_file(
        &mut self,
        remote_path: &str,
        local_path: &Path,
        cancel: &AtomicBool,
        base_transferred: u64,
        reporter: &mut ProgressReporter,
    ) -> Result<u64, String> {
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Не удалось создать локальную папку: {e}"))?;
        }
        let mut data = self.open_passive_data_stream().await?;
        let (code, msg) = self.command(&format!("RETR {remote_path}")).await?;
        if code != 150 && code != 125 {
            return Err(format!("FTP RETR ({code}): {msg}"));
        }

        let mut file = tokio::fs::File::create(local_path)
            .await
            .map_err(|e| format!("Не удалось создать локальный файл: {e}"))?;
        let mut buf = vec![0u8; FTP_BUFFER_SIZE];
        let mut downloaded = 0u64;

        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(data);
                let _ = tokio::fs::remove_file(local_path).await;
                return Err("Отменено пользователем".into());
            }
            let n = data
                .read(&mut buf)
                .await
                .map_err(|e| format!("Ошибка чтения FTP потока: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .await
                .map_err(|e| format!("Ошибка записи локального файла: {e}"))?;
            downloaded += n as u64;
            reporter.update(base_transferred + downloaded, false);
        }
        let _ = file.flush().await;
        drop(data);

        let (fin_code, fin_msg) = self.read_response().await?;
        if fin_code != 226 && fin_code != 250 {
            return Err(format!(
                "FTP скачивание завершилось с ошибкой ({fin_code}): {fin_msg}"
            ));
        }
        reporter.update(base_transferred + downloaded, true);
        Ok(downloaded)
    }

    pub async fn upload_file(
        &mut self,
        local_path: &Path,
        remote_path: &str,
        cancel: &AtomicBool,
        base_transferred: u64,
        reporter: &mut ProgressReporter,
    ) -> Result<u64, String> {
        let mut file = tokio::fs::File::open(local_path)
            .await
            .map_err(|e| format!("Не удалось открыть локальный файл: {e}"))?;

        let mut data = self.open_passive_data_stream().await?;
        let (code, msg) = self.command(&format!("STOR {remote_path}")).await?;
        if code != 150 && code != 125 {
            return Err(format!("FTP STOR ({code}): {msg}"));
        }

        let mut buf = vec![0u8; FTP_BUFFER_SIZE];
        let mut uploaded = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(data);
                return Err("Отменено пользователем".into());
            }
            let n = file
                .read(&mut buf)
                .await
                .map_err(|e| format!("Ошибка чтения локального файла: {e}"))?;
            if n == 0 {
                break;
            }
            data.write_all(&buf[..n])
                .await
                .map_err(|e| format!("Ошибка передачи данных FTP: {e}"))?;
            uploaded += n as u64;
            reporter.update(base_transferred + uploaded, false);
        }
        data.shutdown()
            .await
            .map_err(|e| format!("Ошибка закрытия канала данных FTP: {e}"))?;
        drop(data);

        let (fin_code, fin_msg) = self.read_response().await?;
        if fin_code != 226 && fin_code != 250 {
            return Err(format!(
                "FTP загрузка завершилась с ошибкой ({fin_code}): {fin_msg}"
            ));
        }
        reporter.update(base_transferred + uploaded, true);
        Ok(uploaded)
    }

    pub async fn upload_dir_recursive(
        &mut self,
        local_dir: &Path,
        remote_dir: &str,
        cancel: &AtomicBool,
        acc: &mut u64,
        reporter: &mut ProgressReporter,
    ) -> Result<(), String> {
        let mut stack = vec![(local_dir.to_path_buf(), remote_dir.to_string())];
        while let Some((ldir, rdir)) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Отменено пользователем".into());
            }
            let _ = self.mkdir(&rdir).await;
            let mut entries = tokio::fs::read_dir(&ldir)
                .await
                .map_err(|e| format!("Ошибка чтения папки {}: {e}", ldir.display()))?;
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| format!("Ошибка обхода папки: {e}"))?
            {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Отменено пользователем".into());
                }
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                let rchild = join_remote_path(&rdir, &name);
                let meta = entry
                    .metadata()
                    .await
                    .map_err(|e| format!("Ошибка метаданных: {e}"))?;
                if meta.is_dir() {
                    stack.push((path, rchild));
                } else if meta.is_file() {
                    let n = self
                        .upload_file(&path, &rchild, cancel, *acc, reporter)
                        .await?;
                    *acc += n;
                }
            }
        }
        Ok(())
    }

    pub async fn download_dir_recursive(
        &mut self,
        remote_dir: &str,
        local_dir: &Path,
        cancel: &AtomicBool,
        acc: &mut u64,
        reporter: &mut ProgressReporter,
    ) -> Result<(), String> {
        let mut stack = vec![(remote_dir.to_string(), local_dir.to_path_buf())];
        while let Some((rdir, ldir)) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Отменено пользователем".into());
            }
            tokio::fs::create_dir_all(&ldir)
                .await
                .map_err(|e| format!("Не удалось создать папку {}: {e}", ldir.display()))?;
            let entries = self.list_dir(&rdir).await?;
            for entry in entries {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Отменено пользователем".into());
                }
                let lchild = ldir.join(&entry.name);
                if entry.kind == EntryKind::Directory {
                    stack.push((entry.path, lchild));
                } else {
                    let n = self
                        .download_file(&entry.path, &lchild, cancel, *acc, reporter)
                        .await?;
                    *acc += n;
                }
            }
        }
        Ok(())
    }
}

pub fn parse_epsv_port(msg: &str) -> Option<u16> {
    // 229 Entering Extended Passive Mode (|||6446|)
    let start = msg.find('(')?;
    let end = msg[start + 1..].find(')')?;
    let inside = &msg[start + 1..start + 1 + end];
    let mut chars = inside.chars();
    let delim = chars.next()?;
    let parts: Vec<&str> = inside.split(delim).collect();
    if parts.len() >= 4 {
        parts[3].parse::<u16>().ok()
    } else {
        None
    }
}

pub fn parse_pasv_addr(msg: &str) -> Option<(String, u16)> {
    // 227 Entering Passive Mode (192,168,1,10,195,80).
    let start = msg.find('(')?;
    let end = msg[start + 1..].find(')')?;
    let nums: Vec<u16> = msg[start + 1..start + 1 + end]
        .split(',')
        .filter_map(|s| s.trim().parse::<u16>().ok())
        .collect();
    if nums.len() == 6 {
        let ip = format!("{}.{}.{}.{}", nums[0], nums[1], nums[2], nums[3]);
        let port = nums[4] * 256 + nums[5];
        Some((ip, port))
    } else {
        None
    }
}

pub fn parse_mlsd_line(line: &str, base_path: &str) -> Option<RemoteEntry> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let (facts_part, name_part) = trimmed.split_once(' ')?;
    let name = name_part.trim().to_string();
    if name.is_empty() {
        return None;
    }

    let mut kind = EntryKind::File;
    let mut size = 0u64;
    let mut modified = None;
    let mut perm_mode = None;
    let mut perm_str = String::new();

    for fact in facts_part.split(';') {
        if let Some((k, v)) = fact.split_once('=') {
            match k.to_ascii_lowercase().as_str() {
                "type" => match v.to_ascii_lowercase().as_str() {
                    "dir" | "cdir" | "pdir" => {
                        if v.eq_ignore_ascii_case("cdir") || v.eq_ignore_ascii_case("pdir") {
                            return None;
                        }
                        kind = EntryKind::Directory;
                    }
                    "os.unix=symlink" | "symlink" => kind = EntryKind::Symlink,
                    _ => kind = EntryKind::File,
                },
                "size" | "sizd" => {
                    size = v.parse().unwrap_or(0);
                }
                "modify" => {
                    if v.len() >= 14 {
                        if let Ok(dt) = NaiveDateTime::parse_from_str(&v[..14], "%Y%m%d%H%M%S") {
                            modified = Some(dt.and_utc().timestamp());
                        }
                    }
                }
                "unix.mode" => {
                    if let Ok(m) = u32::from_str_radix(v.trim_start_matches('0'), 8) {
                        perm_mode = Some(m & 0o7777);
                    }
                }
                "perm" => {
                    perm_str = v.to_string();
                }
                _ => {}
            }
        }
    }

    let permissions_str = match perm_mode {
        Some(m) => crate::transfer::format_unix_mode(m, kind),
        None if !perm_str.is_empty() => perm_str,
        None => {
            if kind == EntryKind::Directory {
                "drwxr-xr-x".into()
            } else {
                "-rw-r--r--".into()
            }
        }
    };

    Some(RemoteEntry {
        path: join_remote_path(base_path, &name),
        name,
        kind,
        size,
        permissions: perm_mode,
        permissions_str,
        modified,
        owner: String::new(),
    })
}

pub fn parse_list_line(line: &str, base_path: &str) -> Option<RemoteEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("total ") {
        return None;
    }

    // 1. Unix-style ls -l:
    // drwxr-xr-x   2 user group   4096 Dec  9 01:20 folder name
    let first = trimmed.chars().next()?;
    if matches!(first, '-' | 'd' | 'l' | 'b' | 'c' | 'p' | 's') && trimmed.len() > 10 {
        let mut parts = trimmed.splitn(9, char::is_whitespace);
        let perms = parts.next()?.to_string();
        // Skip empty tokens from multiple spaces by re-splitting cleanly
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() >= 9 {
            let kind = match first {
                'd' => EntryKind::Directory,
                'l' => EntryKind::Symlink,
                _ => EntryKind::File,
            };
            let owner = tokens[2].to_string();
            let size = tokens[4].parse::<u64>().unwrap_or(0);
            // Locate start of 9th token in original string to preserve spaces in filenames
            let mut idx = 0usize;
            let mut seen = 0usize;
            let bytes = trimmed.as_bytes();
            let mut in_tok = false;
            while idx < bytes.len() {
                let ws = bytes[idx].is_ascii_whitespace();
                if !ws && !in_tok {
                    seen += 1;
                    if seen == 9 {
                        break;
                    }
                    in_tok = true;
                } else if ws {
                    in_tok = false;
                }
                idx += 1;
            }
            let raw_name = trimmed[idx..].trim();
            let name = if kind == EntryKind::Symlink {
                raw_name
                    .split(" -> ")
                    .next()
                    .unwrap_or(raw_name)
                    .to_string()
            } else {
                raw_name.to_string()
            };
            if name.is_empty() {
                return None;
            }
            return Some(RemoteEntry {
                path: join_remote_path(base_path, &name),
                name,
                kind,
                size,
                permissions: None,
                permissions_str: perms,
                modified: None,
                owner,
            });
        }
    }

    // 2. Windows/DOS-style IIS FTP:
    // 12-09-26  01:20AM       <DIR>          logs
    // 12-09-26  01:20AM               12345  report.txt
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() >= 4 && (tokens[0].contains('-') || tokens[0].contains('/')) {
        let is_dir = tokens[2].eq_ignore_ascii_case("<DIR>");
        let size = if is_dir {
            0
        } else {
            tokens[2].parse::<u64>().unwrap_or(0)
        };
        let name = tokens[3..].join(" ");
        let kind = if is_dir {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        return Some(RemoteEntry {
            path: join_remote_path(base_path, &name),
            name,
            kind,
            size,
            permissions: None,
            permissions_str: if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" }.into(),
            modified: None,
            owner: String::new(),
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HostProtocol;
    use std::collections::HashMap;
    use tokio::net::TcpListener;

    #[test]
    fn test_ftp_parsers() {
        assert_eq!(
            parse_epsv_port("229 Entering Extended Passive Mode (|||54321|)"),
            Some(54321)
        );
        assert_eq!(
            parse_pasv_addr("227 Entering Passive Mode (127,0,0,1,195,80)."),
            Some(("127.0.0.1".into(), 50000))
        );

        let mlsd = parse_mlsd_line(
            "type=file;size=4096;modify=20261209012000;unix.mode=0644; app.conf",
            "/etc",
        )
        .unwrap();
        assert_eq!(mlsd.name, "app.conf");
        assert_eq!(mlsd.path, "/etc/app.conf");
        assert_eq!(mlsd.size, 4096);
        assert_eq!(mlsd.kind, EntryKind::File);
        assert_eq!(mlsd.permissions, Some(0o644));

        let unix = parse_list_line(
            "drwxr-xr-x   2 deploy staff   4096 Dec  9 01:20 my folder",
            "/var/www",
        )
        .unwrap();
        assert_eq!(unix.name, "my folder");
        assert_eq!(unix.path, "/var/www/my folder");
        assert_eq!(unix.kind, EntryKind::Directory);
        assert_eq!(unix.owner, "deploy");

        let dos = parse_list_line("12-09-26  01:20AM       <DIR>          backups", "/").unwrap();
        assert_eq!(dos.name, "backups");
        assert_eq!(dos.kind, EntryKind::Directory);
    }

    #[tokio::test]
    async fn ftp_end_to_end_local_server() {
        let root = tempfile::tempdir().unwrap();
        let local_dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_root = root.path().to_path_buf();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = tokio::io::split(sock);
            let mut reader = BufReader::new(r);
            let _ = w.write_all(b"220 EvertyTestFTP Ready\r\n").await;

            let mut cwd = String::from("/");
            let mut data_listener: Option<TcpListener> = None;
            let mut rename_from: Option<String> = None;

            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                let (cmd, arg) = trimmed
                    .split_once(' ')
                    .map(|(c, a)| (c.to_uppercase(), a.trim().to_string()))
                    .unwrap_or_else(|| (trimmed.to_uppercase(), String::new()));

                match cmd.as_str() {
                    "USER" => {
                        let _ = w.write_all(b"331 Password required\r\n").await;
                    }
                    "PASS" => {
                        let _ = w.write_all(b"230 Logged in\r\n").await;
                    }
                    "FEAT" => {
                        let _ = w
                            .write_all(b"211-Features:\r\n UTF8\r\n MLSD\r\n211 End\r\n")
                            .await;
                    }
                    "OPTS" | "TYPE" | "NOOP" => {
                        let _ = w.write_all(b"200 OK\r\n").await;
                    }
                    "PWD" => {
                        let _ = w
                            .write_all(format!("257 \"{cwd}\" is current directory\r\n").as_bytes())
                            .await;
                    }
                    "CWD" => {
                        cwd = if arg.starts_with('/') {
                            arg
                        } else {
                            join_remote_path(&cwd, &arg)
                        };
                        let _ = w.write_all(b"250 Directory changed\r\n").await;
                    }
                    "EPSV" => {
                        let dl = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                        let dp = dl.local_addr().unwrap().port();
                        data_listener = Some(dl);
                        let _ = w
                            .write_all(
                                format!("229 Entering Extended Passive Mode (|||{dp}|)\r\n")
                                    .as_bytes(),
                            )
                            .await;
                    }
                    "MKD" => {
                        let target = srv_root.join(arg.trim_start_matches('/'));
                        let _ = std::fs::create_dir_all(&target);
                        let _ = w.write_all(b"257 Created\r\n").await;
                    }
                    "STOR" => {
                        let target = srv_root.join(arg.trim_start_matches('/'));
                        let _ = w.write_all(b"150 Opening data connection\r\n").await;
                        if let Some(dl) = data_listener.take() {
                            let (mut ds, _) = dl.accept().await.unwrap();
                            let mut buf = Vec::new();
                            let _ = ds.read_to_end(&mut buf).await;
                            let _ = std::fs::write(&target, &buf);
                        }
                        let _ = w.write_all(b"226 Transfer complete\r\n").await;
                    }
                    "RETR" => {
                        let target = srv_root.join(arg.trim_start_matches('/'));
                        let bytes = std::fs::read(&target).unwrap();
                        let _ = w.write_all(b"150 Opening data connection\r\n").await;
                        if let Some(dl) = data_listener.take() {
                            let (mut ds, _) = dl.accept().await.unwrap();
                            let _ = ds.write_all(&bytes).await;
                            let _ = ds.shutdown().await;
                        }
                        let _ = w.write_all(b"226 Transfer complete\r\n").await;
                    }
                    "MLSD" => {
                        let dir = srv_root.join(cwd.trim_start_matches('/'));
                        let _ = w.write_all(b"150 Opening data connection\r\n").await;
                        if let Some(dl) = data_listener.take() {
                            let (mut ds, _) = dl.accept().await.unwrap();
                            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                                let name = entry.file_name().to_string_lossy().to_string();
                                let meta = entry.metadata().unwrap();
                                let t = if meta.is_dir() { "dir" } else { "file" };
                                let l = format!(
                                    "type={t};size={};modify=20261209012000; {name}\r\n",
                                    meta.len()
                                );
                                let _ = ds.write_all(l.as_bytes()).await;
                            }
                            let _ = ds.shutdown().await;
                        }
                        let _ = w.write_all(b"226 Transfer complete\r\n").await;
                    }
                    "RNFR" => {
                        rename_from = Some(arg);
                        let _ = w.write_all(b"350 Ready\r\n").await;
                    }
                    "RNTO" => {
                        if let Some(from) = rename_from.take() {
                            let _ = std::fs::rename(
                                srv_root.join(from.trim_start_matches('/')),
                                srv_root.join(arg.trim_start_matches('/')),
                            );
                        }
                        let _ = w.write_all(b"250 Renamed\r\n").await;
                    }
                    "DELE" => {
                        let _ = std::fs::remove_file(srv_root.join(arg.trim_start_matches('/')));
                        let _ = w.write_all(b"250 Deleted\r\n").await;
                    }
                    "QUIT" => {
                        let _ = w.write_all(b"221 Bye\r\n").await;
                        break;
                    }
                    _ => {
                        let _ = w.write_all(b"502 Not implemented\r\n").await;
                    }
                }
            }
        });

        let host = HostConfig {
            id: "ftp-test".into(),
            secret_ref: None,
            name: "Local FTP".into(),
            hostname: "127.0.0.1".into(),
            port,
            username: "ftpuser".into(),
            protocol: HostProtocol::Ftp,
            group: None,
            tags: vec![],
            badge_color: None,
            auth: AuthConfig::Password {
                password: Some("secret".into()),
            },
            default_command: None,
            env: HashMap::new(),
            jump_host: None,
            bookmarks: vec![],
        };

        let mut client = FtpClient::connect(&host).await.unwrap();
        assert_eq!(client.pwd().await.unwrap(), "/");
        client.mkdir("/uploads").await.unwrap();

        let payload: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 199) as u8).collect();
        let src = local_dir.path().join("archive.dat");
        std::fs::write(&src, &payload).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        let cancel = AtomicBool::new(false);
        let mut rep = ProgressReporter::new("f1".into(), 1, payload.len() as u64, tx.clone());
        client
            .upload_file(&src, "/uploads/archive.dat", &cancel, 0, &mut rep)
            .await
            .unwrap();

        let list = client.list_dir("/uploads").await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "archive.dat");
        assert_eq!(list[0].size as usize, payload.len());

        client
            .rename("/uploads/archive.dat", "/uploads/final.dat")
            .await
            .unwrap();

        let dst = local_dir.path().join("got.dat");
        let mut rep2 = ProgressReporter::new("f1".into(), 2, payload.len() as u64, tx);
        client
            .download_file("/uploads/final.dat", &dst, &cancel, 0, &mut rep2)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), payload);

        client.delete_file("/uploads/final.dat").await.unwrap();
        assert!(client.list_dir("/uploads").await.unwrap().is_empty());

        client.quit().await.unwrap();
        let _ = server.await;
    }
}
