use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::config::{HostConfig, HostProtocol};
use crate::ftp::FtpClient;
use crate::sftp::SftpClient;
use crate::ssh;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub permissions: Option<u32>,
    pub permissions_str: String,
    pub modified: Option<i64>,
    pub owner: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TransferItem {
    pub id: u64,
    pub direction: TransferDirection,
    pub file_name: String,
    pub local_path: PathBuf,
    pub remote_path: String,
    pub transferred: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub state: TransferState,
    pub started_at: Instant,
}

impl TransferItem {
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            if matches!(self.state, TransferState::Completed) {
                1.0
            } else {
                0.0
            }
        } else {
            (self.transferred as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Debug, Clone)]
pub enum FileEvent {
    Connected {
        session_id: String,
        protocol: HostProtocol,
        initial_path: String,
        entries: Vec<RemoteEntry>,
    },
    Disconnected {
        session_id: String,
        error: Option<String>,
    },
    DirListed {
        session_id: String,
        path: String,
        entries: Vec<RemoteEntry>,
    },
    OpSuccess {
        session_id: String,
        message: String,
        refresh_path: Option<String>,
    },
    OpError {
        session_id: String,
        error: String,
    },
    TransferStarted {
        session_id: String,
        transfer_id: u64,
        direction: TransferDirection,
        file_name: String,
        local_path: PathBuf,
        remote_path: String,
        total: u64,
    },
    TransferProgress {
        session_id: String,
        transfer_id: u64,
        transferred: u64,
        total: u64,
        speed_bps: f64,
    },
    TransferFinished {
        session_id: String,
        transfer_id: u64,
        state: TransferState,
        refresh_dir: Option<String>,
    },
}

#[derive(Debug)]
pub enum FileCommand {
    ListDir {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Rename {
        old_path: String,
        new_path: String,
    },
    Delete {
        path: String,
        is_dir: bool,
    },
    Chmod {
        path: String,
        mode: u32,
    },
    Upload {
        transfer_id: u64,
        local_path: PathBuf,
        remote_dir: String,
        cancel: Arc<AtomicBool>,
    },
    Download {
        transfer_id: u64,
        remote_path: String,
        is_dir: bool,
        local_dir: PathBuf,
        cancel: Arc<AtomicBool>,
    },
    EditRemoteFile {
        remote_path: String,
        file_name: String,
    },
}

pub struct FileSessionHandle {
    pub session_id: String,
    pub protocol: HostProtocol,
    pub host: HostConfig,
    pub cmd_tx: mpsc::Sender<FileCommand>,
    pub is_connected: Arc<parking_lot::RwLock<bool>>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for FileSessionHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl FileSessionHandle {
    pub fn send_cmd(&self, cmd: FileCommand) -> Result<(), String> {
        self.cmd_tx
            .try_send(cmd)
            .map_err(|e| format!("Очередь файловых операций переполнена или закрыта: {e}"))
    }
}

pub type SftpChannelOpener =
    mpsc::Sender<tokio::sync::oneshot::Sender<Result<russh::Channel<russh::client::Msg>, String>>>;

/// Formats Unix permission bits (e.g. 0o755) into standard rwxr-xr-x string.
pub fn format_unix_mode(mode: u32, kind: EntryKind) -> String {
    let prefix = match kind {
        EntryKind::Directory => 'd',
        EntryKind::Symlink => 'l',
        EntryKind::File => '-',
    };
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    let mut out = String::with_capacity(10);
    out.push(prefix);
    for (mask, ch) in bits {
        if (mode & mask) != 0 {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out
}

/// Joins a POSIX remote directory path with a child name cleanly.
pub fn join_remote_path(dir: &str, name: &str) -> String {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        format!("/{}", name.trim_start_matches('/'))
    } else {
        format!("{trimmed}/{}", name.trim_start_matches('/'))
    }
}

/// Returns parent POSIX path for a remote path.
pub fn parent_remote_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

/// Formats byte size into human-readable string (B, KB, MB, GB, TB).
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats transfer speed in bytes/sec into human-readable string.
pub fn format_speed(bps: f64) -> String {
    if bps <= 0.0 || !bps.is_finite() {
        return "—".to_string();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if bps >= GB {
        format!("{:.2} GB/s", bps / GB)
    } else if bps >= MB {
        format!("{:.1} MB/s", bps / MB)
    } else if bps >= KB {
        format!("{:.0} KB/s", bps / KB)
    } else {
        format!("{:.0} B/s", bps)
    }
}

/// Formats estimated time remaining for a transfer.
pub fn format_eta(transferred: u64, total: u64, speed_bps: f64) -> Option<String> {
    if total == 0 || transferred >= total || speed_bps <= 1.0 || !speed_bps.is_finite() {
        return None;
    }
    let secs = ((total - transferred) as f64 / speed_bps).ceil() as u64;
    if secs < 60 {
        Some(format!("~{secs}s"))
    } else if secs < 3600 {
        Some(format!("~{}m {:02}s", secs / 60, secs % 60))
    } else {
        Some(format!("~{}h {:02}m", secs / 3600, (secs % 3600) / 60))
    }
}

/// Opens a local file in the user's native OS default editor/application.
pub fn open_local_file_in_editor(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("Не удалось открыть файл в редакторе: {e}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/c", "start", ""])
            .arg(path)
            .spawn()
            .map_err(|e| format!("Не удалось открыть файл в редакторе: {e}"))?;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("Не удалось открыть файл в редакторе: {e}"))?;
    }
    Ok(())
}

fn sanitize_temp_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "file.txt".into()
    } else {
        clean
    }
}

pub struct ProgressReporter {
    session_id: String,
    transfer_id: u64,
    event_tx: mpsc::Sender<AppEvent>,
    started: Instant,
    last_emit: Instant,
    total: u64,
}

impl ProgressReporter {
    pub fn new(
        session_id: String,
        transfer_id: u64,
        total: u64,
        event_tx: mpsc::Sender<AppEvent>,
    ) -> Self {
        let now = Instant::now();
        Self {
            session_id,
            transfer_id,
            event_tx,
            started: now,
            last_emit: now - Duration::from_millis(200),
            total,
        }
    }

    pub fn update(&mut self, transferred: u64, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < Duration::from_millis(55) {
            return;
        }
        self.last_emit = now;
        let elapsed = now.duration_since(self.started).as_secs_f64().max(0.001);
        let speed_bps = transferred as f64 / elapsed;
        let _ = self
            .event_tx
            .try_send(AppEvent::File(FileEvent::TransferProgress {
                session_id: self.session_id.clone(),
                transfer_id: self.transfer_id,
                transferred,
                total: self.total.max(transferred),
                speed_bps,
            }));
    }
}

/// Connects a file manager session (SFTP or FTP).
/// If `existing_sftp_opener` is provided, SFTP opens a multiplexed channel on the active SSH session
/// with zero re-authentication!
pub async fn connect_file_session(
    host: HostConfig,
    session_id: String,
    protocol: HostProtocol,
    existing_sftp_opener: Option<SftpChannelOpener>,
    event_tx: mpsc::Sender<AppEvent>,
) -> Result<FileSessionHandle, String> {
    match protocol {
        HostProtocol::Ftp => connect_ftp_worker(host, session_id, event_tx).await,
        HostProtocol::Ssh | HostProtocol::Sftp => {
            connect_sftp_worker(host, session_id, existing_sftp_opener, event_tx).await
        }
    }
}

async fn connect_sftp_worker(
    host: HostConfig,
    session_id: String,
    existing_opener: Option<SftpChannelOpener>,
    event_tx: mpsc::Sender<AppEvent>,
) -> Result<FileSessionHandle, String> {
    // Either reuse the live SSH connection's channel opener or establish a dedicated SSH session.
    let (opener_tx, owned_ssh_guard) = if let Some(opener) = existing_opener {
        (opener, None)
    } else {
        let (session, jump_session) = ssh::establish_ssh_session(
            &host,
            &session_id,
            event_tx.clone(),
            ssh::get_known_hosts_path(),
        )
        .await?;
        let (req_tx, mut req_rx) = mpsc::channel::<
            tokio::sync::oneshot::Sender<Result<russh::Channel<russh::client::Msg>, String>>,
        >(16);
        let (ssh_stop_tx, mut ssh_stop_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let session = session;
            let _jump = jump_session;
            loop {
                tokio::select! {
                    _ = &mut ssh_stop_rx => break,
                    req = req_rx.recv() => {
                        let Some(reply_tx) = req else { break; };
                        let res = session
                            .channel_open_session()
                            .await
                            .map_err(|e| format!("Не удалось открыть SFTP канал: {e}"));
                        let _ = reply_tx.send(res);
                    }
                }
            }
        });
        (req_tx, Some(ssh_stop_tx))
    };

    let mut browse_client = open_sftp_over_opener(&opener_tx).await?;
    let initial_path = browse_client
        .realpath(".")
        .await
        .unwrap_or_else(|_| "/".to_string());
    let entries = browse_client.list_dir(&initial_path).await?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<FileCommand>(64);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let is_connected = Arc::new(parking_lot::RwLock::new(true));
    let is_connected_clone = is_connected.clone();
    let runner_id = session_id.clone();

    let _ = event_tx
        .send(AppEvent::File(FileEvent::Connected {
            session_id: session_id.clone(),
            protocol: HostProtocol::Sftp,
            initial_path: initial_path.clone(),
            entries,
        }))
        .await;

    tokio::spawn(async move {
        let _owned_guard = owned_ssh_guard;
        let mut current_dir = initial_path;
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break; };
                    match cmd {
                        FileCommand::ListDir { path } => {
                            let target = match browse_client.realpath(&path).await {
                                Ok(real) => real,
                                Err(_) => path,
                            };
                            match browse_client.list_dir(&target).await {
                                Ok(entries) => {
                                    current_dir = target.clone();
                                    let _ = event_tx.send(AppEvent::File(FileEvent::DirListed {
                                        session_id: runner_id.clone(),
                                        path: target,
                                        entries,
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Mkdir { path } => {
                            match browse_client.mkdir(&path).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Папка создана: {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Rename { old_path, new_path } => {
                            match browse_client.rename(&old_path, &new_path).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Переименовано: {new_path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Delete { path, is_dir } => {
                            let res = if is_dir {
                                browse_client.remove_dir_recursive(&path).await
                            } else {
                                browse_client.remove_file(&path).await
                            };
                            match res {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Удалено: {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Chmod { path, mode } => {
                            match browse_client.chmod(&path, mode).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Права обновлены ({mode:o}): {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Upload { transfer_id, local_path, remote_dir, cancel } => {
                            // Spawn transfer on its own multiplexed SFTP channel so browsing stays instant!
                            let opener_clone = opener_tx.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            tokio::spawn(async move {
                                run_sftp_upload(opener_clone, sid, transfer_id, local_path, remote_dir, cancel, tx).await;
                            });
                        }
                        FileCommand::Download { transfer_id, remote_path, is_dir, local_dir, cancel } => {
                            let opener_clone = opener_tx.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            tokio::spawn(async move {
                                run_sftp_download(opener_clone, sid, transfer_id, remote_path, is_dir, local_dir, cancel, tx).await;
                            });
                        }
                        FileCommand::EditRemoteFile { remote_path, file_name } => {
                            let opener_clone = opener_tx.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            let alive = is_connected_clone.clone();
                            tokio::spawn(async move {
                                run_sftp_live_edit(opener_clone, sid, remote_path, file_name, alive, tx).await;
                            });
                        }
                    }
                }
            }
        }
        *is_connected_clone.write() = false;
        let _ = event_tx
            .send(AppEvent::File(FileEvent::Disconnected {
                session_id: runner_id,
                error: None,
            }))
            .await;
    });

    Ok(FileSessionHandle {
        session_id,
        protocol: HostProtocol::Sftp,
        host,
        cmd_tx,
        is_connected,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn open_sftp_over_opener(
    opener: &SftpChannelOpener,
) -> Result<SftpClient<russh::ChannelStream<russh::client::Msg>>, String> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    opener
        .send(reply_tx)
        .await
        .map_err(|_| "SSH соединение закрыто".to_string())?;
    let channel = reply_rx
        .await
        .map_err(|_| "SSH соединение прервано при открытии SFTP".to_string())??;
    tokio::time::timeout(
        Duration::from_secs(15),
        channel.request_subsystem(true, "sftp"),
    )
    .await
    .map_err(|_| "Таймаут запуска подсистемы SFTP (15 сек)".to_string())?
    .map_err(|e| format!("Сервер не поддерживает SFTP подсистему: {e}"))?;
    let stream = channel.into_stream();
    SftpClient::init(stream).await
}

async fn run_sftp_upload(
    opener: SftpChannelOpener,
    session_id: String,
    transfer_id: u64,
    local_path: PathBuf,
    remote_dir: String,
    cancel: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let file_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let remote_target = join_remote_path(&remote_dir, &file_name);
    let is_dir = local_path.is_dir();
    let total = if is_dir {
        compute_local_dir_size(&local_path).unwrap_or(0)
    } else {
        std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0)
    };

    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferStarted {
            session_id: session_id.clone(),
            transfer_id,
            direction: TransferDirection::Upload,
            file_name,
            local_path: local_path.clone(),
            remote_path: remote_target.clone(),
            total,
        }))
        .await;

    let mut client = match open_sftp_over_opener(&opener).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferFinished {
                    session_id,
                    transfer_id,
                    state: TransferState::Failed(e),
                    refresh_dir: None,
                }))
                .await;
            return;
        }
    };

    let mut reporter =
        ProgressReporter::new(session_id.clone(), transfer_id, total, event_tx.clone());
    let res = if is_dir {
        let mut acc = 0u64;
        client
            .upload_dir_recursive(
                &local_path,
                &remote_target,
                &cancel,
                &mut acc,
                &mut reporter,
            )
            .await
    } else {
        client
            .upload_file(&local_path, &remote_target, &cancel, 0, &mut reporter)
            .await
            .map(|_| ())
    };

    let state = match res {
        Ok(()) => {
            reporter.update(total, true);
            TransferState::Completed
        }
        Err(_) if cancel.load(Ordering::Relaxed) => TransferState::Cancelled,
        Err(e) => TransferState::Failed(e),
    };
    let refresh_dir = matches!(state, TransferState::Completed).then_some(remote_dir);
    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferFinished {
            session_id,
            transfer_id,
            state,
            refresh_dir,
        }))
        .await;
}

async fn run_sftp_download(
    opener: SftpChannelOpener,
    session_id: String,
    transfer_id: u64,
    remote_path: String,
    is_dir: bool,
    local_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let file_name = remote_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download")
        .to_string();
    let local_target = local_dir.join(&file_name);

    let mut client = match open_sftp_over_opener(&opener).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferStarted {
                    session_id: session_id.clone(),
                    transfer_id,
                    direction: TransferDirection::Download,
                    file_name,
                    local_path: local_target,
                    remote_path,
                    total: 0,
                }))
                .await;
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferFinished {
                    session_id,
                    transfer_id,
                    state: TransferState::Failed(e),
                    refresh_dir: None,
                }))
                .await;
            return;
        }
    };

    let total = if is_dir {
        0
    } else {
        client.stat(&remote_path).await.map(|a| a.size).unwrap_or(0)
    };

    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferStarted {
            session_id: session_id.clone(),
            transfer_id,
            direction: TransferDirection::Download,
            file_name,
            local_path: local_target.clone(),
            remote_path: remote_path.clone(),
            total,
        }))
        .await;

    let mut reporter =
        ProgressReporter::new(session_id.clone(), transfer_id, total, event_tx.clone());
    let res = if is_dir {
        let mut acc = 0u64;
        client
            .download_dir_recursive(
                &remote_path,
                &local_target,
                &cancel,
                &mut acc,
                &mut reporter,
            )
            .await
    } else {
        client
            .download_file(&remote_path, &local_target, &cancel, 0, &mut reporter)
            .await
            .map(|_| ())
    };

    let state = match res {
        Ok(()) => {
            reporter.update(total, true);
            TransferState::Completed
        }
        Err(_) if cancel.load(Ordering::Relaxed) => TransferState::Cancelled,
        Err(e) => TransferState::Failed(e),
    };
    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferFinished {
            session_id,
            transfer_id,
            state,
            refresh_dir: None,
        }))
        .await;
}

async fn connect_ftp_worker(
    host: HostConfig,
    session_id: String,
    event_tx: mpsc::Sender<AppEvent>,
) -> Result<FileSessionHandle, String> {
    let mut client = FtpClient::connect(&host).await?;
    let initial_path = client.pwd().await.unwrap_or_else(|_| "/".to_string());
    let entries = client.list_dir(&initial_path).await?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<FileCommand>(64);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let is_connected = Arc::new(parking_lot::RwLock::new(true));
    let is_connected_clone = is_connected.clone();
    let runner_id = session_id.clone();
    let host_for_transfers = host.clone();

    let _ = event_tx
        .send(AppEvent::File(FileEvent::Connected {
            session_id: session_id.clone(),
            protocol: HostProtocol::Ftp,
            initial_path: initial_path.clone(),
            entries,
        }))
        .await;

    tokio::spawn(async move {
        let mut current_dir = initial_path;
        let mut keepalive = tokio::time::interval(Duration::from_secs(45));
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        keepalive.tick().await; // skip immediate tick
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = client.quit().await;
                    break;
                }
                _ = keepalive.tick() => {
                    if client.noop().await.is_err() {
                        // Try transparent reconnect on idle timeout
                        if let Ok(reconnected) = FtpClient::connect(&host_for_transfers).await {
                            client = reconnected;
                            let _ = client.cwd(&current_dir).await;
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        let _ = client.quit().await;
                        break;
                    };
                    match cmd {
                        FileCommand::ListDir { path } => {
                            match client.list_dir(&path).await {
                                Ok(entries) => {
                                    let resolved = client.pwd().await.unwrap_or(path);
                                    current_dir = resolved.clone();
                                    let _ = event_tx.send(AppEvent::File(FileEvent::DirListed {
                                        session_id: runner_id.clone(),
                                        path: resolved,
                                        entries,
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Mkdir { path } => {
                            match client.mkdir(&path).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Папка создана: {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Rename { old_path, new_path } => {
                            match client.rename(&old_path, &new_path).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Переименовано: {new_path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Delete { path, is_dir } => {
                            let res = if is_dir {
                                client.remove_dir_recursive(&path).await
                            } else {
                                client.delete_file(&path).await
                            };
                            match res {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Удалено: {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Chmod { path, mode } => {
                            match client.site_chmod(&path, mode).await {
                                Ok(()) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpSuccess {
                                        session_id: runner_id.clone(),
                                        message: format!("Права обновлены ({mode:o}): {path}"),
                                        refresh_path: Some(current_dir.clone()),
                                    })).await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(AppEvent::File(FileEvent::OpError {
                                        session_id: runner_id.clone(),
                                        error: e,
                                    })).await;
                                }
                            }
                        }
                        FileCommand::Upload { transfer_id, local_path, remote_dir, cancel } => {
                            let h = host_for_transfers.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            tokio::spawn(async move {
                                run_ftp_upload(h, sid, transfer_id, local_path, remote_dir, cancel, tx).await;
                            });
                        }
                        FileCommand::Download { transfer_id, remote_path, is_dir, local_dir, cancel } => {
                            let h = host_for_transfers.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            tokio::spawn(async move {
                                run_ftp_download(h, sid, transfer_id, remote_path, is_dir, local_dir, cancel, tx).await;
                            });
                        }
                        FileCommand::EditRemoteFile { remote_path, file_name } => {
                            let h = host_for_transfers.clone();
                            let tx = event_tx.clone();
                            let sid = runner_id.clone();
                            let alive = is_connected_clone.clone();
                            tokio::spawn(async move {
                                run_ftp_live_edit(h, sid, remote_path, file_name, alive, tx).await;
                            });
                        }
                    }
                }
            }
        }
        *is_connected_clone.write() = false;
        let _ = event_tx
            .send(AppEvent::File(FileEvent::Disconnected {
                session_id: runner_id,
                error: None,
            }))
            .await;
    });

    Ok(FileSessionHandle {
        session_id,
        protocol: HostProtocol::Ftp,
        host,
        cmd_tx,
        is_connected,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn run_ftp_upload(
    host: HostConfig,
    session_id: String,
    transfer_id: u64,
    local_path: PathBuf,
    remote_dir: String,
    cancel: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let file_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let remote_target = join_remote_path(&remote_dir, &file_name);
    let is_dir = local_path.is_dir();
    let total = if is_dir {
        compute_local_dir_size(&local_path).unwrap_or(0)
    } else {
        std::fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0)
    };

    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferStarted {
            session_id: session_id.clone(),
            transfer_id,
            direction: TransferDirection::Upload,
            file_name,
            local_path: local_path.clone(),
            remote_path: remote_target.clone(),
            total,
        }))
        .await;

    let mut client = match FtpClient::connect(&host).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferFinished {
                    session_id,
                    transfer_id,
                    state: TransferState::Failed(e),
                    refresh_dir: None,
                }))
                .await;
            return;
        }
    };

    let mut reporter =
        ProgressReporter::new(session_id.clone(), transfer_id, total, event_tx.clone());
    let res = if is_dir {
        let mut acc = 0u64;
        client
            .upload_dir_recursive(
                &local_path,
                &remote_target,
                &cancel,
                &mut acc,
                &mut reporter,
            )
            .await
    } else {
        client
            .upload_file(&local_path, &remote_target, &cancel, 0, &mut reporter)
            .await
            .map(|_| ())
    };
    let _ = client.quit().await;

    let state = match res {
        Ok(()) => {
            reporter.update(total, true);
            TransferState::Completed
        }
        Err(_) if cancel.load(Ordering::Relaxed) => TransferState::Cancelled,
        Err(e) => TransferState::Failed(e),
    };
    let refresh_dir = matches!(state, TransferState::Completed).then_some(remote_dir);
    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferFinished {
            session_id,
            transfer_id,
            state,
            refresh_dir,
        }))
        .await;
}

async fn run_ftp_download(
    host: HostConfig,
    session_id: String,
    transfer_id: u64,
    remote_path: String,
    is_dir: bool,
    local_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let file_name = remote_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("download")
        .to_string();
    let local_target = local_dir.join(&file_name);

    let mut client = match FtpClient::connect(&host).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferStarted {
                    session_id: session_id.clone(),
                    transfer_id,
                    direction: TransferDirection::Download,
                    file_name,
                    local_path: local_target,
                    remote_path,
                    total: 0,
                }))
                .await;
            let _ = event_tx
                .send(AppEvent::File(FileEvent::TransferFinished {
                    session_id,
                    transfer_id,
                    state: TransferState::Failed(e),
                    refresh_dir: None,
                }))
                .await;
            return;
        }
    };

    let total = if is_dir {
        0
    } else {
        client.size(&remote_path).await.unwrap_or(0)
    };

    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferStarted {
            session_id: session_id.clone(),
            transfer_id,
            direction: TransferDirection::Download,
            file_name,
            local_path: local_target.clone(),
            remote_path: remote_path.clone(),
            total,
        }))
        .await;

    let mut reporter =
        ProgressReporter::new(session_id.clone(), transfer_id, total, event_tx.clone());
    let res = if is_dir {
        let mut acc = 0u64;
        client
            .download_dir_recursive(
                &remote_path,
                &local_target,
                &cancel,
                &mut acc,
                &mut reporter,
            )
            .await
    } else {
        client
            .download_file(&remote_path, &local_target, &cancel, 0, &mut reporter)
            .await
            .map(|_| ())
    };
    let _ = client.quit().await;

    let state = match res {
        Ok(()) => {
            reporter.update(total, true);
            TransferState::Completed
        }
        Err(_) if cancel.load(Ordering::Relaxed) => TransferState::Cancelled,
        Err(e) => TransferState::Failed(e),
    };
    let _ = event_tx
        .send(AppEvent::File(FileEvent::TransferFinished {
            session_id,
            transfer_id,
            state,
            refresh_dir: None,
        }))
        .await;
}

fn compute_local_dir_size(path: &std::path::Path) -> std::io::Result<u64> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            total = total.saturating_add(compute_local_dir_size(&entry.path()).unwrap_or(0));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

async fn run_sftp_live_edit(
    opener: SftpChannelOpener,
    session_id: String,
    remote_path: String,
    file_name: String,
    alive: Arc<parking_lot::RwLock<bool>>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let safe_name = sanitize_temp_filename(&file_name);
    let temp_dir = std::env::temp_dir()
        .join("evertyssh-edit")
        .join(&session_id);
    let local_path = temp_dir.join(&safe_name);

    let mut client = match open_sftp_over_opener(&opener).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::OpError {
                    session_id,
                    error: e,
                }))
                .await;
            return;
        }
    };

    let cancel = AtomicBool::new(false);
    let mut dummy_rep = ProgressReporter::new(session_id.clone(), 0, 0, event_tx.clone());
    if let Err(e) = client
        .download_file(&remote_path, &local_path, &cancel, 0, &mut dummy_rep)
        .await
    {
        let _ = event_tx
            .send(AppEvent::File(FileEvent::OpError {
                session_id,
                error: e,
            }))
            .await;
        return;
    }
    drop(client);

    if let Err(e) = open_local_file_in_editor(&local_path) {
        let _ = event_tx
            .send(AppEvent::File(FileEvent::OpError {
                session_id,
                error: e,
            }))
            .await;
        return;
    }

    let _ = event_tx
        .send(AppEvent::File(FileEvent::OpSuccess {
            session_id: session_id.clone(),
            message: format!("✎ Открыто в редакторе (автозагрузка при сохранении): {file_name}"),
            refresh_path: None,
        }))
        .await;

    let mut last_sig = file_signature(&local_path).await;
    let mut ticker = tokio::time::interval(Duration::from_millis(800));
    ticker.tick().await;
    while *alive.read() {
        ticker.tick().await;
        if !*alive.read() {
            break;
        }
        let sig = file_signature(&local_path).await;
        if sig.is_some() && sig != last_sig {
            // Brief debounce so editor finishes atomic write/flush
            tokio::time::sleep(Duration::from_millis(160)).await;
            last_sig = file_signature(&local_path).await;
            match open_sftp_over_opener(&opener).await {
                Ok(mut up_client) => {
                    let mut rep = ProgressReporter::new(session_id.clone(), 0, 0, event_tx.clone());
                    match up_client
                        .upload_file(&local_path, &remote_path, &cancel, 0, &mut rep)
                        .await
                    {
                        Ok(_) => {
                            let _ = event_tx
                                .send(AppEvent::File(FileEvent::OpSuccess {
                                    session_id: session_id.clone(),
                                    message: format!("✓ Автосохранено на сервер: {file_name}"),
                                    refresh_path: Some(parent_remote_path(&remote_path)),
                                }))
                                .await;
                        }
                        Err(e) => {
                            let _ = event_tx
                                .send(AppEvent::File(FileEvent::OpError {
                                    session_id: session_id.clone(),
                                    error: format!("Ошибка автосохранения {file_name}: {e}"),
                                }))
                                .await;
                        }
                    }
                }
                Err(e) => {
                    let _ = event_tx
                        .send(AppEvent::File(FileEvent::OpError {
                            session_id: session_id.clone(),
                            error: format!("Ошибка автосохранения {file_name}: {e}"),
                        }))
                        .await;
                }
            }
        }
    }
    let _ = tokio::fs::remove_file(&local_path).await;
}

async fn run_ftp_live_edit(
    host: HostConfig,
    session_id: String,
    remote_path: String,
    file_name: String,
    alive: Arc<parking_lot::RwLock<bool>>,
    event_tx: mpsc::Sender<AppEvent>,
) {
    let safe_name = sanitize_temp_filename(&file_name);
    let temp_dir = std::env::temp_dir()
        .join("evertyssh-edit")
        .join(&session_id);
    let local_path = temp_dir.join(&safe_name);

    let mut client = match FtpClient::connect(&host).await {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx
                .send(AppEvent::File(FileEvent::OpError {
                    session_id,
                    error: e,
                }))
                .await;
            return;
        }
    };

    let cancel = AtomicBool::new(false);
    let mut dummy_rep = ProgressReporter::new(session_id.clone(), 0, 0, event_tx.clone());
    if let Err(e) = client
        .download_file(&remote_path, &local_path, &cancel, 0, &mut dummy_rep)
        .await
    {
        let _ = client.quit().await;
        let _ = event_tx
            .send(AppEvent::File(FileEvent::OpError {
                session_id,
                error: e,
            }))
            .await;
        return;
    }
    let _ = client.quit().await;

    if let Err(e) = open_local_file_in_editor(&local_path) {
        let _ = event_tx
            .send(AppEvent::File(FileEvent::OpError {
                session_id,
                error: e,
            }))
            .await;
        return;
    }

    let _ = event_tx
        .send(AppEvent::File(FileEvent::OpSuccess {
            session_id: session_id.clone(),
            message: format!("✎ Открыто в редакторе (автозагрузка при сохранении): {file_name}"),
            refresh_path: None,
        }))
        .await;

    let mut last_sig = file_signature(&local_path).await;
    let mut ticker = tokio::time::interval(Duration::from_millis(800));
    ticker.tick().await;
    while *alive.read() {
        ticker.tick().await;
        if !*alive.read() {
            break;
        }
        let sig = file_signature(&local_path).await;
        if sig.is_some() && sig != last_sig {
            tokio::time::sleep(Duration::from_millis(160)).await;
            last_sig = file_signature(&local_path).await;
            match FtpClient::connect(&host).await {
                Ok(mut up_client) => {
                    let mut rep = ProgressReporter::new(session_id.clone(), 0, 0, event_tx.clone());
                    match up_client
                        .upload_file(&local_path, &remote_path, &cancel, 0, &mut rep)
                        .await
                    {
                        Ok(_) => {
                            let _ = event_tx
                                .send(AppEvent::File(FileEvent::OpSuccess {
                                    session_id: session_id.clone(),
                                    message: format!("✓ Автосохранено на сервер: {file_name}"),
                                    refresh_path: Some(parent_remote_path(&remote_path)),
                                }))
                                .await;
                        }
                        Err(e) => {
                            let _ = event_tx
                                .send(AppEvent::File(FileEvent::OpError {
                                    session_id: session_id.clone(),
                                    error: format!("Ошибка автосохранения {file_name}: {e}"),
                                }))
                                .await;
                        }
                    }
                    let _ = up_client.quit().await;
                }
                Err(e) => {
                    let _ = event_tx
                        .send(AppEvent::File(FileEvent::OpError {
                            session_id: session_id.clone(),
                            error: format!("Ошибка автосохранения {file_name}: {e}"),
                        }))
                        .await;
                }
            }
        }
    }
    let _ = tokio::fs::remove_file(&local_path).await;
}

async fn file_signature(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}
