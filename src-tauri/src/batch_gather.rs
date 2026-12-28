//! 多选任务批处理。
//! 资源管理器对静态注册表动词会逐项启动进程（Win11 在混合选择等场景下还可能按顺序等待每项启动），
//! 所以每个被启动的客户端进程只把路径交给独立的后台汇总进程后立刻退出；
//! 汇总进程用命名管道收集同一模式的路径，静默一段时间后启动唯一的进度窗口并处理整批。

use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex};

type BatchSlot = Arc<(Mutex<Option<Vec<String>>>, Condvar)>;

/// 后台汇总进程的等待句柄；前端取启动动作时阻塞到汇总完成。
#[derive(Clone)]
pub struct PendingBatch {
    pub mode: String,
    slot: BatchSlot,
}

impl PendingBatch {
    fn new(mode: &str) -> Self {
        Self {
            mode: mode.to_string(),
            slot: Arc::new((Mutex::new(None), Condvar::new())),
        }
    }

    fn publish(&self, paths: Vec<String>) {
        let (lock, cv) = &*self.slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(paths);
        cv.notify_all();
    }

    /// 等待汇总结果（汇总完成的路径列表，可能为空）
    pub fn wait(&self) -> Vec<String> {
        let (lock, cv) = &*self.slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(paths) = guard.as_ref() {
                return paths.clone();
            }
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub fn is_task_mode(mode: &str) -> bool {
    matches!(
        mode,
        "smart-extract"
            | "compress-zip"
            | "compress-7z"
            | "compress-zip-each"
            | "compress-7z-each"
    )
}

pub enum BatchResolution {
    /// 本进程直接处理这批完整路径
    Ready(Vec<String>),
    /// 同一批选择已有进程在处理，本进程直接退出
    Duplicate,
    /// 无法读取资源管理器选中项（如桌面/命令行），退回多进程汇总
    Worker,
}

fn fnv1a(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 归一化路径用于计算批次指纹
fn norm_key(p: &str) -> String {
    p.trim()
        .trim_matches('"')
        .trim_end_matches(|c| c == '\\' || c == '/')
        .replace('/', "\\")
        .to_lowercase()
}

/// 解析当前任务对应的完整选择；资源管理器多选时所有客户端会得到同一组路径，
/// 用按选择指纹命名的互斥体保证只有一个进程处理，其他进程立即退出。
pub fn resolve_action(mode: &str, invoked: &[String]) -> BatchResolution {
    #[cfg(windows)]
    {
        windows_impl::resolve_action(mode, invoked)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        BatchResolution::Ready(dedupe_paths(invoked.to_vec()))
    }
}

/// 客户端：把路径交给汇总进程；没有汇总进程时会启动一个。
/// 返回 false 表示交接失败，本进程按普通任务窗口自行处理。
pub fn dispatch_to_worker(mode: &str, paths: &[String]) -> bool {
    #[cfg(windows)]
    {
        windows_impl::dispatch(mode, paths)
    }
    #[cfg(not(windows))]
    {
        let _ = (mode, paths);
        false
    }
}

/// 汇总进程：竞选成为唯一汇总者并开始收集，返回前端等待用的句柄。
/// 已有汇总进程在运行时返回 None（该进程应直接退出）。
pub fn start_worker(mode: &str) -> Option<PendingBatch> {
    #[cfg(windows)]
    {
        windows_impl::start_worker(mode)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        None
    }
}

pub fn dedupe_paths(paths: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let p = raw.trim_matches('"').trim().to_string();
        if p.is_empty() {
            continue;
        }
        if seen.insert(p.to_lowercase()) {
            out.push(p);
        }
    }
    out
}

#[cfg(windows)]
mod windows_impl {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, HANDLE,
    };
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex};

    use super::{dedupe_paths, PendingBatch};

    /// 最后一条路径到达后再等这么久，确认资源管理器这一批已经全部启动完
    const SILENCE_MS: u64 = 800;
    /// 汇总进程启动后若一直没有任何路径，最多等这么久就退出
    const INITIAL_WAIT_MS: u64 = 2000;
    /// 整批最长等待，防止异常情况下窗口永远不开始
    const MAX_GATHER_MS: u64 = 30000;
    /// 客户端连接汇总进程的最长等待
    const CLIENT_WAIT_MS: u64 = 3500;
    /// 首次连接已有汇总进程的探测时间（之后启动新的汇总进程）
    const PROBE_MS: u64 = 80;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn safe_part(s: &str) -> String {
        let cleaned: String = s
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if cleaned.is_empty() {
            "default".into()
        } else {
            cleaned
        }
    }

    fn names(mode: &str) -> (String, String) {
        let user = safe_part(&std::env::var("USERNAME").unwrap_or_default());
        let mode = safe_part(mode);
        (
            format!(r"Local\DuckDuckBatch_{}_{}", user, mode),
            format!(r"\\.\pipe\DuckDuckBatch_{}_{}", user, mode),
        )
    }

    fn write_paths(pipe_name: &str, paths: &[String]) -> bool {
        let mut payload = String::new();
        for p in paths {
            payload.push_str(p);
            payload.push('\n');
        }
        if payload.is_empty() {
            return false;
        }
        match OpenOptions::new().write(true).open(pipe_name) {
            Ok(mut f) => f.write_all(payload.as_bytes()).is_ok() && f.flush().is_ok(),
            Err(_) => false,
        }
    }

    fn spawn_worker(mode: &str) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let spawned = Command::new(exe)
            .arg("--batch-worker")
            .arg(mode)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        spawned.is_ok()
    }

    pub fn dispatch(mode: &str, paths: &[String]) -> bool {
        let (_, pipe_name) = names(mode);
        // 先看看已有汇总进程能否直接接收（可能它刚处理完上一位、正在重建管道实例）
        let probe_deadline = Instant::now() + Duration::from_millis(PROBE_MS);
        loop {
            if write_paths(&pipe_name, paths) {
                return true;
            }
            if Instant::now() >= probe_deadline {
                break;
            }
            thread::sleep(Duration::from_millis(8));
        }

        // 启动后台汇总进程；同批多个客户端同时启动时只有一个会竞选成功
        let _ = spawn_worker(mode);
        let deadline = Instant::now() + Duration::from_millis(CLIENT_WAIT_MS);
        loop {
            if write_paths(&pipe_name, paths) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(8));
        }
    }

    fn create_server_pipe(pipe_name: &str) -> Option<HANDLE> {
        let w = wide(pipe_name);
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(w.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                None,
            )
        };
        if handle.is_invalid() || handle.0.is_null() {
            None
        } else {
            Some(handle)
        }
    }

    fn listener_loop(pipe_name: String, tx: mpsc::Sender<String>, stop: Arc<AtomicBool>) {
        while !stop.load(Ordering::SeqCst) {
            let Some(handle) = create_server_pipe(&pipe_name) else {
                break;
            };
            let connected = match unsafe { ConnectNamedPipe(handle, None) } {
                Ok(()) => true,
                Err(e) => {
                    let code = e.code().0 as u32;
                    code == (0x8007_0000 | ERROR_PIPE_CONNECTED.0)
                }
            };
            if !connected {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                continue;
            }
            let mut file = unsafe { File::from_raw_handle(handle.0 as RawHandle) };
            let mut buf = Vec::new();
            let _ = file.read_to_end(&mut buf);
            drop(file);
            if buf.is_empty() {
                continue;
            }
            if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                break;
            }
        }
    }

    fn wake_listener(pipe_name: &str) -> bool {
        for _ in 0..80 {
            if let Ok(f) = OpenOptions::new().write(true).open(pipe_name) {
                drop(f);
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn gather_loop(pipe_name: &str, pending: &PendingBatch) {
        let (tx, rx) = mpsc::channel::<String>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let name_for_thread = pipe_name.to_string();
        let listener = thread::spawn(move || listener_loop(name_for_thread, tx, stop_thread));

        let start = Instant::now();
        let mut last_activity = start;
        let mut received_any = false;
        let mut paths: Vec<String> = Vec::new();
        loop {
            let now = Instant::now();
            let idle_deadline = if received_any {
                last_activity + Duration::from_millis(SILENCE_MS)
            } else {
                start + Duration::from_millis(INITIAL_WAIT_MS)
            };
            let until = idle_deadline.min(start + Duration::from_millis(MAX_GATHER_MS));
            if now >= until {
                break;
            }
            match rx.recv_timeout(until - now) {
                Ok(payload) => {
                    let mut added = false;
                    for line in payload.lines() {
                        let p = line.trim_end_matches('\r').trim();
                        if !p.is_empty() {
                            paths.push(p.to_string());
                            added = true;
                        }
                    }
                    if added {
                        last_activity = Instant::now();
                        received_any = true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        stop.store(true, Ordering::SeqCst);
        if wake_listener(pipe_name) {
            let _ = listener.join();
        }
        pending.publish(dedupe_paths(paths));
    }

    pub fn resolve_action(mode: &str, invoked: &[String]) -> super::BatchResolution {
        use super::BatchResolution;
        if invoked.len() != 1 {
            return BatchResolution::Ready(dedupe_paths(invoked.to_vec()));
        }
        let Some(selected) = crate::shell_selection::selected_paths_containing(&invoked[0]) else {
            return BatchResolution::Worker;
        };
        let paths = dedupe_paths(selected);
        if paths.is_empty() {
            return BatchResolution::Worker;
        }
        // 批次指纹：模式 + 排序后的路径列表
        let mut keys: Vec<String> = paths.iter().map(|p| super::norm_key(p)).collect();
        keys.sort();
        let key_input = format!("{}\n{}", mode, keys.join("\n"));
        let user = safe_part(&std::env::var("USERNAME").unwrap_or_default());
        let mutex_name = format!(
            r"Local\DuckDuckJob_{}_{}_{:016x}",
            user,
            safe_part(mode),
            super::fnv1a(&key_input)
        );
        let wname = wide(&mutex_name);
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(wname.as_ptr())) };
        match handle {
            Ok(h) => {
                let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
                if already_exists {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    BatchResolution::Duplicate
                } else {
                    // 持有互斥体直到本进程退出（任务窗口关闭），其他同批客户端会直接退出
                    let _ = h;
                    BatchResolution::Ready(paths)
                }
            }
            Err(_) => BatchResolution::Ready(paths),
        }
    }

    pub fn start_worker(mode: &str) -> Option<PendingBatch> {
        let pending = PendingBatch::new(mode);
        let pending_for_thread = pending.clone();
        let mode_for_thread = mode.to_string();
        let (tx, rx) = mpsc::channel::<bool>();
        thread::spawn(move || {
            let (mutex_name, pipe_name) = names(&mode_for_thread);
            let wname = wide(&mutex_name);
            let handle = match unsafe { CreateMutexW(None, true, PCWSTR(wname.as_ptr())) } {
                Ok(h) => h,
                Err(_) => {
                    let _ = tx.send(false);
                    pending_for_thread.publish(Vec::new());
                    return;
                }
            };
            let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            if already_exists {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                let _ = tx.send(false);
                pending_for_thread.publish(Vec::new());
                return;
            }
            let _ = tx.send(true);
            gather_loop(&pipe_name, &pending_for_thread);
            unsafe {
                let _ = ReleaseMutex(handle);
                let _ = CloseHandle(handle);
            }
        });
        if rx.recv().unwrap_or(false) {
            Some(pending)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{dedupe_paths, is_task_mode};

    #[test]
    fn dedupe_is_case_insensitive_and_skips_empty() {
        let out = dedupe_paths(vec![
            "C:\\A\\x.zip".into(),
            "c:\\a\\X.ZIP".into(),
            "".into(),
            "\"D:\\b.zip\"".into(),
        ]);
        assert_eq!(out, vec!["C:\\A\\x.zip".to_string(), "D:\\b.zip".to_string()]);
    }

    #[test]
    fn recognizes_task_modes() {
        assert!(is_task_mode("smart-extract"));
        assert!(is_task_mode("compress-zip"));
        assert!(is_task_mode("compress-7z-each"));
        assert!(!is_task_mode("open"));
    }

    #[test]
    fn multiple_invoked_paths_are_used_directly() {
        let paths = vec!["C:\\A\\x".to_string(), "C:\\A\\y".to_string()];
        match super::resolve_action("compress-zip", &paths) {
            super::BatchResolution::Ready(p) => assert_eq!(p, paths),
            _ => panic!("多路径命令行参数应直接作为一批处理"),
        }
    }
}
