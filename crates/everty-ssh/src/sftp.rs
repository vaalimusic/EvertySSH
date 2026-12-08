use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufReader, BufWriter,
    ReadHalf, WriteHalf,
};

use crate::transfer::{
    format_unix_mode, join_remote_path, EntryKind, ProgressReporter, RemoteEntry,
};

// SFTP v3 packet types (draft-ietf-secsh-filexfer-02)
const SSH_FXP_INIT: u8 = 1;
const SSH_FXP_VERSION: u8 = 2;
const SSH_FXP_OPEN: u8 = 3;
const SSH_FXP_CLOSE: u8 = 4;
const SSH_FXP_READ: u8 = 5;
const SSH_FXP_WRITE: u8 = 6;
const SSH_FXP_LSTAT: u8 = 7;
const SSH_FXP_SETSTAT: u8 = 9;
const SSH_FXP_OPENDIR: u8 = 11;
const SSH_FXP_READDIR: u8 = 12;
const SSH_FXP_REMOVE: u8 = 13;
const SSH_FXP_MKDIR: u8 = 14;
const SSH_FXP_RMDIR: u8 = 15;
const SSH_FXP_REALPATH: u8 = 16;
const SSH_FXP_STAT: u8 = 17;
const SSH_FXP_RENAME: u8 = 18;
const SSH_FXP_STATUS: u8 = 101;
const SSH_FXP_HANDLE: u8 = 102;
const SSH_FXP_DATA: u8 = 103;
const SSH_FXP_NAME: u8 = 104;
const SSH_FXP_ATTRS: u8 = 105;

// Status codes
const SSH_FX_OK: u32 = 0;
const SSH_FX_EOF: u32 = 1;
const SSH_FX_NO_SUCH_FILE: u32 = 2;
const SSH_FX_PERMISSION_DENIED: u32 = 3;

// Open flags
const SSH_FXF_READ: u32 = 0x0000_0001;
const SSH_FXF_WRITE: u32 = 0x0000_0002;
const SSH_FXF_CREAT: u32 = 0x0000_0008;
const SSH_FXF_TRUNC: u32 = 0x0000_0010;

// Attr flags
const SSH_FILEXFER_ATTR_SIZE: u32 = 0x0000_0001;
const SSH_FILEXFER_ATTR_UIDGID: u32 = 0x0000_0002;
const SSH_FILEXFER_ATTR_PERMISSIONS: u32 = 0x0000_0004;
const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x0000_0008;
const SSH_FILEXFER_ATTR_EXTENDED: u32 = 0x8000_0000;

/// 32 KiB chunks with 16 in-flight pipelined requests = 512 KiB sliding window.
/// Saturates broadband and LAN links even over high-latency SSH connections.
const SFTP_CHUNK_SIZE: usize = 32 * 1024;
const SFTP_PIPELINE_DEPTH: usize = 16;
const MAX_PACKET_SIZE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct SftpAttrs {
    pub size: u64,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub permissions: Option<u32>,
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

impl SftpAttrs {
    pub fn kind(&self) -> EntryKind {
        match self.permissions.map(|p| p & 0o170000) {
            Some(0o040000) => EntryKind::Directory,
            Some(0o120000) => EntryKind::Symlink,
            _ => EntryKind::File,
        }
    }
}

pub struct SftpClient<S> {
    reader: BufReader<ReadHalf<S>>,
    writer: BufWriter<WriteHalf<S>>,
    next_id: u32,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> SftpClient<S> {
    pub async fn init(stream: S) -> Result<Self, String> {
        let (r, w) = tokio::io::split(stream);
        let mut client = Self {
            reader: BufReader::with_capacity(128 * 1024, r),
            writer: BufWriter::with_capacity(128 * 1024, w),
            next_id: 1,
        };

        let mut payload = Vec::with_capacity(5);
        payload.push(SSH_FXP_INIT);
        payload.extend_from_slice(&3u32.to_be_bytes());
        client.write_packet(&payload).await?;
        client
            .writer
            .flush()
            .await
            .map_err(|e| format!("SFTP flush: {e}"))?;

        let (pkt_type, body) = client.read_packet().await?;
        if pkt_type != SSH_FXP_VERSION {
            return Err(format!("Неожиданный ответ SFTP INIT: тип {pkt_type}"));
        }
        let mut cur = PacketReader::new(&body);
        let version = cur.read_u32()?;
        if version < 2 {
            return Err(format!("Неподдерживаемая версия SFTP сервера: {version}"));
        }
        Ok(client)
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    async fn write_packet(&mut self, payload: &[u8]) -> Result<(), String> {
        let len = payload.len() as u32;
        self.writer
            .write_all(&len.to_be_bytes())
            .await
            .map_err(|e| format!("SFTP write length: {e}"))?;
        self.writer
            .write_all(payload)
            .await
            .map_err(|e| format!("SFTP write payload: {e}"))?;
        Ok(())
    }

    async fn read_packet(&mut self) -> Result<(u8, Vec<u8>), String> {
        let mut len_buf = [0u8; 4];
        self.reader
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| format!("SFTP соединение закрыто: {e}"))?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 || len > MAX_PACKET_SIZE {
            return Err(format!("Некорректный размер SFTP пакета: {len}"));
        }
        let mut buf = vec![0u8; len];
        self.reader
            .read_exact(&mut buf)
            .await
            .map_err(|e| format!("SFTP ошибка чтения пакета: {e}"))?;
        let pkt_type = buf[0];
        let body = buf.split_off(1);
        Ok((pkt_type, body))
    }

    async fn send_and_recv(&mut self, payload: &[u8]) -> Result<(u8, Vec<u8>), String> {
        self.write_packet(payload).await?;
        self.writer
            .flush()
            .await
            .map_err(|e| format!("SFTP flush: {e}"))?;
        self.read_packet().await
    }

    pub async fn realpath(&mut self, path: &str) -> Result<String, String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_REALPATH, id);
        w.write_str(path);
        let (pkt_type, body) = self.send_and_recv(w.as_slice()).await?;
        match pkt_type {
            SSH_FXP_NAME => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                let count = r.read_u32()?;
                if count == 0 {
                    return Ok("/".to_string());
                }
                let filename = r.read_string()?;
                Ok(filename)
            }
            SSH_FXP_STATUS => Err(parse_status_error(&body)),
            other => Err(format!("Неожиданный ответ REALPATH: {other}")),
        }
    }

    pub async fn stat(&mut self, path: &str) -> Result<SftpAttrs, String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_STAT, id);
        w.write_str(path);
        let (pkt_type, body) = self.send_and_recv(w.as_slice()).await?;
        match pkt_type {
            SSH_FXP_ATTRS => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                parse_attrs(&mut r)
            }
            SSH_FXP_STATUS => Err(parse_status_error(&body)),
            other => Err(format!("Неожиданный ответ STAT: {other}")),
        }
    }

    pub async fn lstat(&mut self, path: &str) -> Result<SftpAttrs, String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_LSTAT, id);
        w.write_str(path);
        let (pkt_type, body) = self.send_and_recv(w.as_slice()).await?;
        match pkt_type {
            SSH_FXP_ATTRS => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                parse_attrs(&mut r)
            }
            SSH_FXP_STATUS => Err(parse_status_error(&body)),
            other => Err(format!("Неожиданный ответ LSTAT: {other}")),
        }
    }

    pub async fn list_dir(&mut self, path: &str) -> Result<Vec<RemoteEntry>, String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_OPENDIR, id);
        w.write_str(path);
        let (pkt_type, body) = self.send_and_recv(w.as_slice()).await?;
        let handle = match pkt_type {
            SSH_FXP_HANDLE => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                r.read_bytes()?
            }
            SSH_FXP_STATUS => return Err(parse_status_error(&body)),
            other => return Err(format!("Неожиданный ответ OPENDIR: {other}")),
        };

        let mut entries = Vec::new();
        loop {
            let rid = self.alloc_id();
            let mut rw = PacketWriter::new(SSH_FXP_READDIR, rid);
            rw.write_bytes(&handle);
            let (pt, body) = self.send_and_recv(rw.as_slice()).await?;
            match pt {
                SSH_FXP_NAME => {
                    let mut r = PacketReader::new(&body);
                    let _id = r.read_u32()?;
                    let count = r.read_u32()?;
                    for _ in 0..count {
                        let name = r.read_string()?;
                        let longname = r.read_string()?;
                        let attrs = parse_attrs(&mut r)?;
                        if name == "." || name == ".." {
                            continue;
                        }
                        let mut kind = attrs.kind();
                        // Fallback if server omitted POSIX file type bits
                        if attrs.permissions.is_none() {
                            if longname.starts_with('d') {
                                kind = EntryKind::Directory;
                            } else if longname.starts_with('l') {
                                kind = EntryKind::Symlink;
                            }
                        }
                        let permissions_str = match attrs.permissions {
                            Some(p) => format_unix_mode(p, kind),
                            None => longname
                                .split_whitespace()
                                .next()
                                .unwrap_or("----------")
                                .to_string(),
                        };
                        let owner = extract_owner_from_longname(&longname)
                            .or_else(|| attrs.uid.map(|u| u.to_string()))
                            .unwrap_or_default();
                        let full_path = join_remote_path(path, &name);
                        entries.push(RemoteEntry {
                            name,
                            path: full_path,
                            kind,
                            size: attrs.size,
                            permissions: attrs.permissions.map(|p| p & 0o7777),
                            permissions_str,
                            modified: attrs.mtime.map(|m| m as i64),
                            owner,
                        });
                    }
                }
                SSH_FXP_STATUS => {
                    let (code, msg) = parse_status_code(&body);
                    if code == SSH_FX_EOF {
                        break;
                    }
                    let _ = self.close_handle(&handle).await;
                    return Err(format_sftp_status(code, &msg));
                }
                other => {
                    let _ = self.close_handle(&handle).await;
                    return Err(format!("Неожиданный ответ READDIR: {other}"));
                }
            }
        }

        let _ = self.close_handle(&handle).await;
        // Resolve symlink targets that point to directories (best effort)
        for entry in &mut entries {
            if entry.kind == EntryKind::Symlink {
                if let Ok(st) = self.stat(&entry.path).await {
                    if st.kind() == EntryKind::Directory {
                        entry.kind = EntryKind::Directory;
                    }
                }
            }
        }
        Ok(entries)
    }

    async fn close_handle(&mut self, handle: &[u8]) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_CLOSE, id);
        w.write_bytes(handle);
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_MKDIR, id);
        w.write_str(path);
        w.write_u32(0); // empty ATTRS
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    pub async fn remove_file(&mut self, path: &str) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_REMOVE, id);
        w.write_str(path);
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    pub async fn rmdir(&mut self, path: &str) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_RMDIR, id);
        w.write_str(path);
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    pub async fn remove_dir_recursive(&mut self, path: &str) -> Result<(), String> {
        let mut stack = vec![(path.to_string(), false)];
        while let Some((cur, visited)) = stack.pop() {
            if visited {
                self.rmdir(&cur).await?;
            } else {
                stack.push((cur.clone(), true));
                let items = self.list_dir(&cur).await?;
                for item in items {
                    // Use lstat so symlinks are unlinked rather than traversed
                    let is_real_dir = match self.lstat(&item.path).await {
                        Ok(a) => a.kind() == EntryKind::Directory,
                        Err(_) => item.kind == EntryKind::Directory,
                    };
                    if is_real_dir {
                        stack.push((item.path, false));
                    } else {
                        self.remove_file(&item.path).await?;
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_RENAME, id);
        w.write_str(old_path);
        w.write_str(new_path);
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    pub async fn chmod(&mut self, path: &str, mode: u32) -> Result<(), String> {
        let id = self.alloc_id();
        let mut w = PacketWriter::new(SSH_FXP_SETSTAT, id);
        w.write_str(path);
        w.write_u32(SSH_FILEXFER_ATTR_PERMISSIONS);
        w.write_u32(mode & 0o7777);
        let (pt, body) = self.send_and_recv(w.as_slice()).await?;
        expect_ok_status(pt, &body)
    }

    /// Pipelined high-speed SFTP download.
    /// Keeps up to `SFTP_PIPELINE_DEPTH` READ requests in flight concurrently.
    pub async fn download_file(
        &mut self,
        remote_path: &str,
        local_path: &Path,
        cancel: &AtomicBool,
        base_transferred: u64,
        reporter: &mut ProgressReporter,
    ) -> Result<u64, String> {
        let open_id = self.alloc_id();
        let mut ow = PacketWriter::new(SSH_FXP_OPEN, open_id);
        ow.write_str(remote_path);
        ow.write_u32(SSH_FXF_READ);
        ow.write_u32(0); // empty ATTRS
        let (pt, body) = self.send_and_recv(ow.as_slice()).await?;
        let handle = match pt {
            SSH_FXP_HANDLE => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                r.read_bytes()?
            }
            SSH_FXP_STATUS => return Err(parse_status_error(&body)),
            other => return Err(format!("Неожиданный ответ OPEN: {other}")),
        };

        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Не удалось создать локальную папку: {e}"))?;
        }
        let mut file = tokio::fs::File::create(local_path)
            .await
            .map_err(|e| format!("Не удалось создать локальный файл: {e}"))?;

        let mut next_offset: u64 = 0;
        let mut eof_reached = false;
        let mut downloaded: u64 = 0;
        // Track pending requests: req_id -> (offset, requested_len)
        let mut inflight: BTreeMap<u32, (u64, u32)> = BTreeMap::new();
        // Extra queue for short-read tails
        let mut retry_ranges: VecDeque<(u64, u32)> = VecDeque::new();
        let mut error: Option<String> = None;

        loop {
            if cancel.load(Ordering::Relaxed) {
                error = Some("Отменено пользователем".into());
                break;
            }

            // Fill pipeline up to SFTP_PIPELINE_DEPTH
            let mut wrote_any = false;
            while inflight.len() < SFTP_PIPELINE_DEPTH {
                if let Some((off, len)) = retry_ranges.pop_front() {
                    let rid = self.alloc_id();
                    let mut rw = PacketWriter::new(SSH_FXP_READ, rid);
                    rw.write_bytes(&handle);
                    rw.write_u64(off);
                    rw.write_u32(len);
                    if let Err(e) = self.write_packet(rw.as_slice()).await {
                        error = Some(e);
                        break;
                    }
                    inflight.insert(rid, (off, len));
                    wrote_any = true;
                } else if !eof_reached {
                    let rid = self.alloc_id();
                    let req_len = SFTP_CHUNK_SIZE as u32;
                    let mut rw = PacketWriter::new(SSH_FXP_READ, rid);
                    rw.write_bytes(&handle);
                    rw.write_u64(next_offset);
                    rw.write_u32(req_len);
                    if let Err(e) = self.write_packet(rw.as_slice()).await {
                        error = Some(e);
                        break;
                    }
                    inflight.insert(rid, (next_offset, req_len));
                    next_offset += req_len as u64;
                    wrote_any = true;
                } else {
                    break;
                }
            }
            if error.is_some() {
                break;
            }
            if wrote_any {
                if let Err(e) = self.writer.flush().await {
                    error = Some(format!("SFTP flush: {e}"));
                    break;
                }
            }
            if inflight.is_empty() {
                break;
            }

            let (pt, body) = match self.read_packet().await {
                Ok(pkt) => pkt,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            };
            match pt {
                SSH_FXP_DATA => {
                    let mut r = PacketReader::new(&body);
                    let rid = match r.read_u32() {
                        Ok(v) => v,
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    };
                    let data = match r.read_bytes() {
                        Ok(d) => d,
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    };
                    if let Some((off, req_len)) = inflight.remove(&rid) {
                        if !data.is_empty() {
                            if let Err(e) = file.seek(std::io::SeekFrom::Start(off)).await {
                                error = Some(format!("Ошибка записи файла (seek): {e}"));
                                break;
                            }
                            if let Err(e) = file.write_all(&data).await {
                                error = Some(format!("Ошибка записи локального файла: {e}"));
                                break;
                            }
                            downloaded += data.len() as u64;
                            reporter.update(base_transferred + downloaded, false);
                            // If the server returned a short read before EOF, request remaining slice
                            if (data.len() as u32) < req_len && !eof_reached {
                                retry_ranges.push_back((
                                    off + data.len() as u64,
                                    req_len - data.len() as u32,
                                ));
                            }
                        } else {
                            eof_reached = true;
                        }
                    }
                }
                SSH_FXP_STATUS => {
                    let mut r = PacketReader::new(&body);
                    let rid = r.read_u32().unwrap_or(0);
                    let code = r.read_u32().unwrap_or(4);
                    let msg = r.read_string().unwrap_or_default();
                    inflight.remove(&rid);
                    if code == SSH_FX_EOF {
                        eof_reached = true;
                    } else {
                        error = Some(format_sftp_status(code, &msg));
                        break;
                    }
                }
                other => {
                    error = Some(format!("Неожиданный пакет при скачивании: {other}"));
                    break;
                }
            }
        }

        let _ = file.flush().await;
        // Drain any remaining inflight responses cleanly if no transport error occurred
        if error.is_none() {
            let _ = self.close_handle(&handle).await;
            reporter.update(base_transferred + downloaded, true);
            Ok(downloaded)
        } else {
            let _ = tokio::fs::remove_file(local_path).await;
            Err(error.unwrap())
        }
    }

    /// Pipelined high-speed SFTP upload.
    /// Keeps up to `SFTP_PIPELINE_DEPTH` WRITE requests in flight concurrently.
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

        let open_id = self.alloc_id();
        let mut ow = PacketWriter::new(SSH_FXP_OPEN, open_id);
        ow.write_str(remote_path);
        ow.write_u32(SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_TRUNC);
        ow.write_u32(0); // empty ATTRS
        let (pt, body) = self.send_and_recv(ow.as_slice()).await?;
        let handle = match pt {
            SSH_FXP_HANDLE => {
                let mut r = PacketReader::new(&body);
                let _rid = r.read_u32()?;
                r.read_bytes()?
            }
            SSH_FXP_STATUS => return Err(parse_status_error(&body)),
            other => return Err(format!("Неожиданный ответ OPEN (upload): {other}")),
        };

        let mut offset: u64 = 0;
        let mut uploaded: u64 = 0;
        let mut eof_local = false;
        let mut inflight: BTreeMap<u32, u64> = BTreeMap::new();
        let mut buf = vec![0u8; SFTP_CHUNK_SIZE];
        let mut error: Option<String> = None;

        loop {
            if cancel.load(Ordering::Relaxed) {
                error = Some("Отменено пользователем".into());
                break;
            }

            let mut wrote_any = false;
            while !eof_local && inflight.len() < SFTP_PIPELINE_DEPTH {
                let n = match file.read(&mut buf).await {
                    Ok(0) => {
                        eof_local = true;
                        break;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        error = Some(format!("Ошибка чтения локального файла: {e}"));
                        break;
                    }
                };
                let rid = self.alloc_id();
                let mut ww = PacketWriter::new(SSH_FXP_WRITE, rid);
                ww.write_bytes(&handle);
                ww.write_u64(offset);
                ww.write_bytes(&buf[..n]);
                if let Err(e) = self.write_packet(ww.as_slice()).await {
                    error = Some(e);
                    break;
                }
                inflight.insert(rid, n as u64);
                offset += n as u64;
                wrote_any = true;
            }
            if error.is_some() {
                break;
            }
            if wrote_any {
                if let Err(e) = self.writer.flush().await {
                    error = Some(format!("SFTP flush: {e}"));
                    break;
                }
            }
            if inflight.is_empty() {
                break;
            }

            let (pt, body) = match self.read_packet().await {
                Ok(p) => p,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            };
            if pt != SSH_FXP_STATUS {
                error = Some(format!("Неожиданный ответ WRITE: {pt}"));
                break;
            }
            let mut r = PacketReader::new(&body);
            let rid = r.read_u32().unwrap_or(0);
            let code = r.read_u32().unwrap_or(4);
            let msg = r.read_string().unwrap_or_default();
            if code != SSH_FX_OK {
                error = Some(format_sftp_status(code, &msg));
                break;
            }
            if let Some(chunk_len) = inflight.remove(&rid) {
                uploaded += chunk_len;
                reporter.update(base_transferred + uploaded, false);
            }
        }

        if error.is_none() {
            self.close_handle(&handle).await?;
            reporter.update(base_transferred + uploaded, true);
            Ok(uploaded)
        } else {
            Err(error.unwrap())
        }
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
            let _ = self.mkdir(&rdir).await; // Ignore if already exists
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
                    .map_err(|e| format!("Ошибка метаданных {}: {e}", path.display()))?;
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

struct PacketWriter {
    buf: Vec<u8>,
}

impl PacketWriter {
    fn new(pkt_type: u8, request_id: u32) -> Self {
        let mut buf = Vec::with_capacity(64);
        buf.push(pkt_type);
        buf.extend_from_slice(&request_id.to_be_bytes());
        Self { buf }
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn write_bytes(&mut self, b: &[u8]) {
        self.write_u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }

    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf
    }
}

struct PacketReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PacketReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.data.len() {
            return Err("Неожиданный конец SFTP пакета (u32)".into());
        }
        let v = u32::from_be_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        if self.pos + 8 > self.data.len() {
            return Err("Неожиданный конец SFTP пакета (u64)".into());
        }
        let v = u64::from_be_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.read_u32()? as usize;
        if self.pos + len > self.data.len() {
            return Err("Неожиданный конец SFTP пакета (bytes)".into());
        }
        let out = self.data[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(out)
    }

    fn read_string(&mut self) -> Result<String, String> {
        let b = self.read_bytes()?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
}

fn parse_attrs(r: &mut PacketReader<'_>) -> Result<SftpAttrs, String> {
    let flags = r.read_u32()?;
    let mut attrs = SftpAttrs::default();
    if (flags & SSH_FILEXFER_ATTR_SIZE) != 0 {
        attrs.size = r.read_u64()?;
    }
    if (flags & SSH_FILEXFER_ATTR_UIDGID) != 0 {
        attrs.uid = Some(r.read_u32()?);
        attrs.gid = Some(r.read_u32()?);
    }
    if (flags & SSH_FILEXFER_ATTR_PERMISSIONS) != 0 {
        attrs.permissions = Some(r.read_u32()?);
    }
    if (flags & SSH_FILEXFER_ATTR_ACMODTIME) != 0 {
        attrs.atime = Some(r.read_u32()?);
        attrs.mtime = Some(r.read_u32()?);
    }
    if (flags & SSH_FILEXFER_ATTR_EXTENDED) != 0 {
        let count = r.read_u32()?;
        for _ in 0..count {
            let _ = r.read_bytes()?;
            let _ = r.read_bytes()?;
        }
    }
    Ok(attrs)
}

fn parse_status_code(body: &[u8]) -> (u32, String) {
    let mut r = PacketReader::new(body);
    let _rid = r.read_u32().unwrap_or(0);
    let code = r.read_u32().unwrap_or(4);
    let msg = r.read_string().unwrap_or_default();
    (code, msg)
}

fn parse_status_error(body: &[u8]) -> String {
    let (code, msg) = parse_status_code(body);
    format_sftp_status(code, &msg)
}

fn format_sftp_status(code: u32, msg: &str) -> String {
    let detail = if msg.trim().is_empty() {
        String::new()
    } else {
        format!(": {msg}")
    };
    match code {
        SSH_FX_OK => "OK".into(),
        SSH_FX_EOF => "Достигнут конец файла (EOF)".into(),
        SSH_FX_NO_SUCH_FILE => format!("Файл или папка не найдены{detail}"),
        SSH_FX_PERMISSION_DENIED => format!("Недостаточно прав доступа{detail}"),
        other => format!("Ошибка SFTP ({other}){detail}"),
    }
}

fn expect_ok_status(pkt_type: u8, body: &[u8]) -> Result<(), String> {
    if pkt_type != SSH_FXP_STATUS {
        return Err(format!("Ожидался SSH_FXP_STATUS, получен {pkt_type}"));
    }
    let (code, msg) = parse_status_code(body);
    if code == SSH_FX_OK {
        Ok(())
    } else {
        Err(format_sftp_status(code, &msg))
    }
}

fn extract_owner_from_longname(longname: &str) -> Option<String> {
    // Typical ls -l format: drwxr-xr-x 2 root root 4096 Dec 9 01:00 folder
    let parts: Vec<&str> = longname.split_whitespace().collect();
    if parts.len() >= 4 {
        Some(parts[2].to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::duplex;

    /// Minimal in-process SFTP v3 server backed by a temporary directory on disk,
    /// exercising real binary SFTP framing and pipelined I/O.
    async fn run_mock_sftp_server<S: AsyncRead + AsyncWrite + Unpin>(
        mut stream: S,
        root: std::path::PathBuf,
    ) {
        let mut open_files: HashMap<Vec<u8>, std::fs::File> = HashMap::new();
        let mut open_dirs: HashMap<Vec<u8>, (std::path::PathBuf, bool)> = HashMap::new();
        let mut next_h = 1u32;

        loop {
            let mut len_buf = [0u8; 4];
            if stream.read_exact(&mut len_buf).await.is_err() {
                break;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut pkt = vec![0u8; len];
            if stream.read_exact(&mut pkt).await.is_err() {
                break;
            }
            let ptype = pkt[0];
            let body = &pkt[1..];

            let reply: Vec<u8> = match ptype {
                SSH_FXP_INIT => {
                    let mut out = vec![SSH_FXP_VERSION];
                    out.extend_from_slice(&3u32.to_be_bytes());
                    out
                }
                SSH_FXP_REALPATH => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let p = r.read_string().unwrap();
                    let resolved = if p == "." || p.is_empty() {
                        "/".to_string()
                    } else {
                        p
                    };
                    let mut w = PacketWriter::new(SSH_FXP_NAME, id);
                    w.write_u32(1);
                    w.write_str(&resolved);
                    w.write_str(&resolved);
                    w.write_u32(0);
                    w.buf
                }
                SSH_FXP_MKDIR => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let p = r.read_string().unwrap();
                    let target = root.join(p.trim_start_matches('/'));
                    let code = if std::fs::create_dir_all(&target).is_ok() {
                        SSH_FX_OK
                    } else {
                        4
                    };
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(code);
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                SSH_FXP_OPEN => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let p = r.read_string().unwrap();
                    let flags = r.read_u32().unwrap();
                    let target = root.join(p.trim_start_matches('/'));
                    let f = if (flags & SSH_FXF_WRITE) != 0 {
                        std::fs::OpenOptions::new()
                            .create(true)
                            .write(true)
                            .truncate(true)
                            .open(&target)
                    } else {
                        std::fs::File::open(&target)
                    };
                    match f {
                        Ok(file) => {
                            let h = format!("f{next_h}").into_bytes();
                            next_h += 1;
                            open_files.insert(h.clone(), file);
                            let mut w = PacketWriter::new(SSH_FXP_HANDLE, id);
                            w.write_bytes(&h);
                            w.buf
                        }
                        Err(_) => {
                            let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                            w.write_u32(SSH_FX_NO_SUCH_FILE);
                            w.write_str("not found");
                            w.write_str("en");
                            w.buf
                        }
                    }
                }
                SSH_FXP_WRITE => {
                    use std::io::{Seek, Write};
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let h = r.read_bytes().unwrap();
                    let off = r.read_u64().unwrap();
                    let data = r.read_bytes().unwrap();
                    let ok = if let Some(f) = open_files.get_mut(&h) {
                        f.seek(std::io::SeekFrom::Start(off)).is_ok() && f.write_all(&data).is_ok()
                    } else {
                        false
                    };
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(if ok { SSH_FX_OK } else { 4 });
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                SSH_FXP_READ => {
                    use std::io::{Read, Seek};
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let h = r.read_bytes().unwrap();
                    let off = r.read_u64().unwrap();
                    let req = r.read_u32().unwrap() as usize;
                    if let Some(f) = open_files.get_mut(&h) {
                        let _ = f.seek(std::io::SeekFrom::Start(off));
                        let mut buf = vec![0u8; req];
                        let n = f.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                            w.write_u32(SSH_FX_EOF);
                            w.write_str("EOF");
                            w.write_str("en");
                            w.buf
                        } else {
                            let mut w = PacketWriter::new(SSH_FXP_DATA, id);
                            w.write_bytes(&buf[..n]);
                            w.buf
                        }
                    } else {
                        let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                        w.write_u32(4);
                        w.write_str("bad handle");
                        w.write_str("en");
                        w.buf
                    }
                }
                SSH_FXP_OPENDIR => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let p = r.read_string().unwrap();
                    let target = root.join(p.trim_start_matches('/'));
                    let h = format!("d{next_h}").into_bytes();
                    next_h += 1;
                    open_dirs.insert(h.clone(), (target, false));
                    let mut w = PacketWriter::new(SSH_FXP_HANDLE, id);
                    w.write_bytes(&h);
                    w.buf
                }
                SSH_FXP_READDIR => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let h = r.read_bytes().unwrap();
                    if let Some((dir, done)) = open_dirs.get_mut(&h) {
                        if *done {
                            let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                            w.write_u32(SSH_FX_EOF);
                            w.write_str("EOF");
                            w.write_str("en");
                            w.buf
                        } else {
                            *done = true;
                            let items: Vec<_> = std::fs::read_dir(&*dir)
                                .unwrap()
                                .filter_map(|e| e.ok())
                                .collect();
                            let mut w = PacketWriter::new(SSH_FXP_NAME, id);
                            w.write_u32(items.len() as u32);
                            for e in items {
                                let name = e.file_name().to_string_lossy().to_string();
                                let meta = e.metadata().unwrap();
                                let mode = if meta.is_dir() { 0o040755 } else { 0o100644 };
                                w.write_str(&name);
                                w.write_str(&format!(
                                    "-rw-r--r-- 1 user group {} Jan 1 00:00 {name}",
                                    meta.len()
                                ));
                                w.write_u32(SSH_FILEXFER_ATTR_SIZE | SSH_FILEXFER_ATTR_PERMISSIONS);
                                w.write_u64(meta.len());
                                w.write_u32(mode);
                            }
                            w.buf
                        }
                    } else {
                        let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                        w.write_u32(4);
                        w.write_str("bad dir");
                        w.write_str("en");
                        w.buf
                    }
                }
                SSH_FXP_CLOSE => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let h = r.read_bytes().unwrap();
                    open_files.remove(&h);
                    open_dirs.remove(&h);
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(SSH_FX_OK);
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                SSH_FXP_RENAME => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let old_p = r.read_string().unwrap();
                    let new_p = r.read_string().unwrap();
                    let ok = std::fs::rename(
                        root.join(old_p.trim_start_matches('/')),
                        root.join(new_p.trim_start_matches('/')),
                    )
                    .is_ok();
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(if ok { SSH_FX_OK } else { 4 });
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                SSH_FXP_REMOVE => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let p = r.read_string().unwrap();
                    let ok = std::fs::remove_file(root.join(p.trim_start_matches('/'))).is_ok();
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(if ok { SSH_FX_OK } else { 4 });
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                SSH_FXP_SETSTAT => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap();
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(SSH_FX_OK);
                    w.write_str("");
                    w.write_str("en");
                    w.buf
                }
                _ => {
                    let mut r = PacketReader::new(body);
                    let id = r.read_u32().unwrap_or(0);
                    let mut w = PacketWriter::new(SSH_FXP_STATUS, id);
                    w.write_u32(8);
                    w.write_str("unsupported");
                    w.write_str("en");
                    w.buf
                }
            };

            let rlen = reply.len() as u32;
            if stream.write_all(&rlen.to_be_bytes()).await.is_err()
                || stream.write_all(&reply).await.is_err()
            {
                break;
            }
        }
    }

    #[tokio::test]
    async fn sftp_pipelined_upload_download_list_rename_delete() {
        let server_dir = tempfile::tempdir().unwrap();
        let local_dir = tempfile::tempdir().unwrap();
        let (client_io, server_io) = duplex(256 * 1024);

        let srv_root = server_dir.path().to_path_buf();
        let server_task = tokio::spawn(run_mock_sftp_server(server_io, srv_root));

        let mut client = SftpClient::init(client_io).await.unwrap();
        assert_eq!(client.realpath(".").await.unwrap(), "/");

        client.mkdir("/sub").await.unwrap();

        // Create a 300 KiB payload (> 9 pipelined chunks) to exercise full sliding-window pipelining
        let payload: Vec<u8> = (0..(300 * 1024)).map(|i| (i % 251) as u8).collect();
        let src_file = local_dir.path().join("big.bin");
        std::fs::write(&src_file, &payload).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        let cancel = AtomicBool::new(false);
        let mut rep = ProgressReporter::new("s1".into(), 1, payload.len() as u64, tx.clone());
        let uploaded = client
            .upload_file(&src_file, "/sub/big.bin", &cancel, 0, &mut rep)
            .await
            .unwrap();
        assert_eq!(uploaded as usize, payload.len());

        let entries = client.list_dir("/sub").await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "big.bin");
        assert_eq!(entries[0].size as usize, payload.len());

        client
            .rename("/sub/big.bin", "/sub/renamed.bin")
            .await
            .unwrap();
        client.chmod("/sub/renamed.bin", 0o600).await.unwrap();

        let dst_file = local_dir.path().join("downloaded.bin");
        let mut rep2 = ProgressReporter::new("s1".into(), 2, payload.len() as u64, tx);
        let downloaded = client
            .download_file("/sub/renamed.bin", &dst_file, &cancel, 0, &mut rep2)
            .await
            .unwrap();
        assert_eq!(downloaded as usize, payload.len());
        assert_eq!(std::fs::read(&dst_file).unwrap(), payload);

        client.remove_file("/sub/renamed.bin").await.unwrap();
        assert!(client.list_dir("/sub").await.unwrap().is_empty());

        drop(client);
        let _ = server_task.await;
    }
}
