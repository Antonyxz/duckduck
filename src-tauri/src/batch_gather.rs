//! 把资源管理器多选时同时启动的多个任务实例合并为一个批次。
//! 静态注册表动词在多选时会被资源管理器逐项启动进程；第一个进程通过命名互斥体
//! 成为汇总者并监听命名管道，其余进程把路径发过来后直接退出，最终只弹一个进度窗。

use std::collections::HashSet;

pub enum GatherOutcome {
    /// 本进程负责执行，携带合并后的路径列表（包含自己的路径）
    Leader(Vec<String>),
    /// 已把路径交给正在运行的汇总者，本进程直接退出
    HandedOff,
}

pub fn gather_paths(mode: &str, local_paths: Vec<String>) -> GatherOutcome {
    #[cfg(windows)]
    {
        windows_impl::gather(mode, local_paths)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        GatherOutcome::Leader(local_paths)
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

    use super::{dedupe_paths, GatherOutcome};

    const SILENCE_MS: u64 = 220;
    const MAX_GATHER_MS: u64 = 2500;
    const CLIENT_WAIT_MS: u64 = 1200;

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

    fn send_to_leader(pipe_name: &str, paths: &[String]) -> bool {
        let mut payload = String::new();
        for p in paths {
            payload.push_str(p);
            payload.push('\n');
        }
        let deadline = Instant::now() + Duration::from_millis(CLIENT_WAIT_MS);
        loop {
            if let Ok(mut f) = OpenOptions::new().write(true).open(pipe_name) {
                if f.write_all(payload.as_bytes()).is_ok() && f.flush().is_ok() {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(12));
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
        for _ in 0..60 {
            if let Ok(f) = OpenOptions::new().write(true).open(pipe_name) {
                drop(f);
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn gather_batch(pipe_name: &str, mut paths: Vec<String>) -> Vec<String> {
        let (tx, rx) = mpsc::channel::<String>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let name_for_thread = pipe_name.to_string();
        let listener = thread::spawn(move || listener_loop(name_for_thread, tx, stop_thread));

        let start = Instant::now();
        let mut last_activity = start;
        let max_wait = Duration::from_millis(MAX_GATHER_MS);
        let silence = Duration::from_millis(SILENCE_MS);
        loop {
            let now = Instant::now();
            let until = (last_activity + silence).min(start + max_wait);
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
        dedupe_paths(paths)
    }

    pub fn gather(mode: &str, local_paths: Vec<String>) -> GatherOutcome {
        let (mutex_name, pipe_name) = names(mode);
        let wname = wide(&mutex_name);
        let handle = match unsafe { CreateMutexW(None, true, PCWSTR(wname.as_ptr())) } {
            Ok(h) => h,
            Err(_) => return GatherOutcome::Leader(dedupe_paths(local_paths)),
        };
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_exists {
            // 未获得所有权，只关闭句柄
            unsafe {
                let _ = CloseHandle(handle);
            }
            if send_to_leader(&pipe_name, &local_paths) {
                return GatherOutcome::HandedOff;
            }
            // 汇总者异常退出或已结束：退化为本进程单独处理
            return GatherOutcome::Leader(dedupe_paths(local_paths));
        }

        let all = gather_batch(&pipe_name, local_paths);
        unsafe {
            let _ = ReleaseMutex(handle);
            let _ = CloseHandle(handle);
        }
        GatherOutcome::Leader(all)
    }
}

#[cfg(test)]
mod tests {
    use super::dedupe_paths;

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
}
