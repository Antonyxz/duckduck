#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use sevenz_rust::{Password, SevenZReader};
use tauri::{DragDropEvent, Emitter, Manager, State, WindowEvent};
use zip::ZipArchive;

mod dragout;
mod archive_edit;
mod shell_integration;
mod entry_reader;
mod associations;
mod batch_gather;
mod shell_selection;

/// 压缩包内的一个条目（文件 / 文件夹）
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct EntryInfo {
    name: String,
    is_dir: bool,
    size: u64,
    compressed_size: u64,
    date: String,
}

/// 把 (year, month, day, hour, minute, second) 格式化成 YYYY-MM-DD HH:MM
fn fmt_datetime(year: u16, month: u8, day: u8, hour: u8, minute: u8, _second: u8) -> String {
    if year == 0 {
        return String::new();
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", year, month, day, hour, minute)
}

/// Unix 秒时间戳转 YYYY-MM-DD HH:MM（不引入 chrono，手写 civil-from-days）
fn fmt_unix(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (hour, minute) = ((rem / 3600) as u8, ((rem % 3600) / 60) as u8);
    // Howard Hinnant civil_from_days
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += if m <= 2 { 1 } else { 0 };
    fmt_datetime(y as u16, m as u8, d as u8, hour, minute, 0)
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct ArchiveInfo {
    path: String,
    format: String,
    entries: Vec<EntryInfo>,
}

/// 解压/压缩进度（前端轮询显示进度条）
#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProgressInfo {
    pub(crate) active: bool,
    pub(crate) done: bool,
    pub(crate) error: Option<String>,
    pub(crate) current: String,
    pub(crate) target: String,
    pub(crate) total_bytes: u64,
    pub(crate) done_bytes: u64,
    pub(crate) skipped: u64,
    /// 当前正在处理的源（压缩包 / 文件）名称
    pub(crate) item: String,
    /// 批量任务总数与已完成数量
    pub(crate) total_items: u32,
    pub(crate) done_items: u32,
}

/// 通过系统右键菜单 / 命令行启动时携带的动作
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct LaunchAction {
    mode: String, // "open" | "smart-extract" | "compress-zip" | "compress-7z" | "compress-zip-each" | "compress-7z-each"
    paths: Vec<String>,
}

/// 当前打开的压缩包（一次只看一个，简单起见用全局状态）
#[derive(Default)]
struct AppState {
    current: Mutex<Option<PathBuf>>,
    dropped: Mutex<Vec<String>>,
    progress: Arc<Mutex<ProgressInfo>>,
    launch: Mutex<Option<LaunchAction>>,
    pending_batch: Option<batch_gather::PendingBatch>,
}

/// 解析启动参数：
/// `duckduck.exe <压缩包>`、`duckduck.exe --smart-extract <压缩包>...`、
/// `duckduck.exe --compress-zip <文件或文件夹>...`、`--compress-7z`、
/// `--compress-zip-each`、`--compress-7z-each`
fn parse_launch_args(args: &[String]) -> Option<LaunchAction> {
    let mut mode = "open".to_string();
    let mut paths: Vec<String> = Vec::new();
    for a in args {
        match a.as_str() {
            "--smart-extract" => mode = "smart-extract".to_string(),
            "--compress-zip" => mode = "compress-zip".to_string(),
            "--compress-7z" => mode = "compress-7z".to_string(),
            "--compress-zip-each" => mode = "compress-zip-each".to_string(),
            "--compress-7z-each" => mode = "compress-7z-each".to_string(),
            other if !other.starts_with("--") => paths.push(other.to_string()),
            _ => {}
        }
    }
    // 打开主界面一次只加载一个压缩包
    if mode == "open" && paths.len() > 1 {
        paths.truncate(1);
    }
    if paths.is_empty() {
        None
    } else {
        Some(LaunchAction { mode, paths })
    }
}

fn parse_launch_action() -> Option<LaunchAction> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_launch_args(&args)
}

/// 取走启动动作（前端页面加载后调用一次）。
/// 后台汇总进程会等待同一批路径收集完成后再返回完整列表。
/// 传入 mode 时只取匹配该模式的启动动作，不匹配则保留给另一个窗口处理。
#[tauri::command]
async fn take_launch_action(
    mode: Option<String>,
    state: State<'_, AppState>,
) -> Result<Option<LaunchAction>, String> {
    if let Some(pending) = state.pending_batch.clone() {
        if let Some(want) = &mode {
            if want != &pending.mode {
                return Ok(None);
            }
        }
        let p_mode = pending.mode.clone();
        let paths = tauri::async_runtime::spawn_blocking(move || pending.wait())
            .await
            .map_err(|e| format!("等待批量任务失败：{}", e))?;
        if paths.is_empty() {
            return Ok(None);
        }
        return Ok(Some(LaunchAction {
            mode: p_mode,
            paths,
        }));
    }
    let mut guard = state.launch.lock().map_err(|e| e.to_string())?;
    let result = match (&*guard, &mode) {
        (Some(a), Some(m)) if &a.mode != m => None,
        (Some(_), _) => guard.take(),
        _ => None,
    };
    Ok(result)
}

/// 退出任务进度小窗（智能解压 / 压缩）对应的整个进程
#[tauri::command]
fn quit_task(app: tauri::AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn get_progress(state: State<'_, AppState>) -> ProgressInfo {
    state
        .progress
        .lock()
        .map(|p| p.clone())
        .unwrap_or_default()
}

/// 取出 Rust 端窗口拖放事件收到的文件路径列表（前端轮询调用）
#[tauri::command]
fn take_dropped_files(state: State<'_, AppState>) -> Vec<String> {
    state
        .dropped
        .lock()
        .map(|mut d| std::mem::take(&mut *d))
        .unwrap_or_default()
}

fn mark_skipped(prog: &Arc<Mutex<ProgressInfo>>) {
    if let Ok(mut p) = prog.lock() {
        p.skipped += 1;
    }
}

/// 每次调用都创建独立临时目录（进程号 + 纳秒 + 序号），避免多实例/多任务互相覆盖或误删
fn unique_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{}_{}_{}_{}", prefix, std::process::id(), ts, n));
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建临时目录：{}", e))?;
    Ok(dir)
}

/// 预览 / 双击打开使用的进程级独立临时目录（同一进程内复用，便于重复预览同一文件）
fn preview_dir() -> PathBuf {
    use std::sync::OnceLock;
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        unique_temp_dir("duckduck_preview")
            .unwrap_or_else(|_| std::env::temp_dir().join(format!("duckduck_preview_{}", std::process::id())))
    })
    .clone()
}

pub(crate) fn detect_format(path: &Path) -> String {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        "tar.gz".into()
    } else if lower.ends_with(".zip") {
        "zip".into()
    } else if lower.ends_with(".7z") {
        "7z".into()
    } else if lower.ends_with(".rar") {
        "rar".into()
    } else if lower.ends_with(".tar") {
        "tar".into()
    } else if lower.ends_with(".gz") {
        "gz".into()
    } else {
        "unknown".into()
    }
}

/// 统一路径分隔符：Windows zip 常用 '\'，前端和 tar 用 '/'
pub(crate) fn normalize_sep(name: &str) -> String {
    name.replace('\\', "/")
}

/// 把条目名解析成安全的输出路径，阻止 ".." / 绝对路径穿越
fn safe_target(dest: &Path, name: &str) -> Option<PathBuf> {
    let rel = Path::new(name);
    if rel.is_absolute() {
        return None;
    }
    let mut out = dest.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                #[cfg(windows)]
                {
                    // 拒绝 Windows 备用数据流（如 "file:stream"）等含冒号的段
                    if part.to_string_lossy().contains(':') {
                        return None;
                    }
                }
                out.push(part);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn is_reparse_or_symlink(md: &fs::Metadata) -> bool {
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// 逐级确保 base 下的 parts 目录存在；任何一级是符号链接/重解析点或非目录都拒绝。
fn ensure_dir_safe(base: &Path, parts: &[&std::ffi::OsStr]) -> Result<PathBuf, String> {
    let mut cur = base.to_path_buf();
    for part in parts {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(md) => {
                if is_reparse_or_symlink(&md) {
                    return Err(format!("拒绝写入链接路径：{}", cur.display()));
                }
                if !md.is_dir() {
                    return Err(format!("路径组件不是文件夹：{}", cur.display()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| format!("无法创建目录：{}", e))?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(cur)
}

/// 准备写入目标：
/// - 校验条目名不含 `..` / 绝对路径（Windows 还会拒绝冒号）；
/// - 逐级检查父目录，拒绝经过符号链接 / 重解析点 / 同名文件冲突（防止路径逃逸）；
/// - 已存在的普通文件：overwrite=false 时返回 Ok(None) 表示跳过（默认解压策略：不覆盖已有文件），
///   overwrite=true 时允许覆盖（仅用于本应用私有的临时目录）。
fn prepare_target(
    dest: &Path,
    name: &str,
    is_dir: bool,
    overwrite: bool,
) -> Result<Option<PathBuf>, String> {
    if safe_target(dest, name).is_none() {
        return Err("非法的条目路径".into());
    }
    let rel = Path::new(name);
    let parts: Vec<&std::ffi::OsStr> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return Ok(None);
    }

    if !dest.exists() {
        fs::create_dir_all(dest).map_err(|e| format!("无法创建目标目录：{}", e))?;
    }
    let dest_md = fs::symlink_metadata(dest).map_err(|e| e.to_string())?;
    if is_reparse_or_symlink(&dest_md) {
        return Err(format!("目标目录是链接，已拒绝写入：{}", dest.display()));
    }
    if !dest_md.is_dir() {
        return Err(format!("目标不是文件夹：{}", dest.display()));
    }

    if is_dir {
        let dir = ensure_dir_safe(dest, &parts)?;
        return Ok(Some(dir));
    }

    let parent = ensure_dir_safe(dest, &parts[..parts.len() - 1])?;
    let target = parent.join(parts[parts.len() - 1]);
    match fs::symlink_metadata(&target) {
        Ok(md) => {
            if is_reparse_or_symlink(&md) {
                return Err(format!("拒绝覆盖链接：{}", target.display()));
            }
            if md.is_dir() {
                return Err(format!("目标已存在同名文件夹：{}", target.display()));
            }
            if overwrite {
                Ok(Some(target))
            } else {
                // 明确策略：默认解压不覆盖已有文件，由调用方计为跳过
                Ok(None)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(target)),
        Err(e) => Err(e.to_string()),
    }
}

/// 列出压缩包里的所有条目
fn collect_entries(p: &Path, fmt: &str) -> Result<Vec<EntryInfo>, String> {
    let mut entries: Vec<EntryInfo> = Vec::new();

    match fmt {
        "zip" => {
            let mut archive = entry_reader::open_zip(p)?;
            entries.reserve(archive.len());
            for i in 0..archive.len() {
                let f = archive.by_index_raw(i).map_err(|e| e.to_string())?;
                let date = f
                    .last_modified()
                    .map(|dt| {
                        fmt_datetime(
                            dt.year(),
                            dt.month(),
                            dt.day(),
                            dt.hour(),
                            dt.minute(),
                            dt.second(),
                        )
                    })
                    .unwrap_or_default();
                entries.push(EntryInfo {
                    name: normalize_sep(f.name()),
                    is_dir: f.is_dir(),
                    size: f.size(),
                    compressed_size: f.compressed_size(),
                    date,
                });
            }
        }
        "7z" => {
            let reader = SevenZReader::open(p, Password::empty())
                .map_err(|e| format!("无法读取 7z（可能已加密）：{}", e))?;
            for f in reader.archive().files.iter() {
                entries.push(EntryInfo {
                    name: f.name().to_string(),
                    is_dir: f.is_directory(),
                    size: f.size(),
                    compressed_size: f.compressed_size,
                    date: String::new(), // 7z 的 FileTime 转换较复杂，暂留空
                });
            }
        }
        "rar" => {
            use rar_reader::{Archive, Limits};
            let archive = Archive::open_path(p, Limits::default())
                .map_err(|e| format!("无法读取 RAR（可能已加密或损坏）：{}", e))?;
            for f in archive.entries() {
                let date = f
                    .modified
                    .map(|d| {
                        format!(
                            "{:04}-{:02}-{:02} {:02}:{:02}",
                            d.year, d.month, d.day, d.hour, d.minute
                        )
                    })
                    .unwrap_or_default();
                entries.push(EntryInfo {
                    name: normalize_sep(&f.name),
                    is_dir: f.is_dir(),
                    size: f.size,
                    compressed_size: f.packed_size,
                    date,
                });
            }
        }
        "tar" | "tar.gz" => {
            let file = File::open(p).map_err(|e| format!("无法打开文件：{}", e))?;
            if fmt == "tar.gz" {
                let dec = flate2::read::GzDecoder::new(file);
                let mut ar = tar::Archive::new(dec);
                collect_tar(&mut ar, &mut entries)?;
            } else {
                let mut ar = tar::Archive::new(file);
                collect_tar(&mut ar, &mut entries)?;
            }
        }
        "gz" => {
            entries.push(EntryInfo {
                name: p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file")
                    .to_string(),
                is_dir: false,
                size: 0,
                compressed_size: 0,
                date: String::new(),
            });
        }
        other => return Err(format!("暂不支持的格式：{}", other)),
    }

    Ok(entries)
}

#[tauri::command]
async fn open_archive(path: String, state: State<'_, AppState>) -> Result<ArchiveInfo, String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(format!("文件不存在：{}", path));
    }
    let p2 = p.clone();
    // 读取条目（尤其是 tar.gz 需要遍历解压流）可能很慢，放到后台线程避免卡住 UI
    let (fmt, entries) = tauri::async_runtime::spawn_blocking(move || -> Result<(String, Vec<EntryInfo>), String> {
        let fmt = detect_format(&p2);
        let entries = collect_entries(&p2, &fmt)?;
        Ok((fmt, entries))
    })
    .await
    .map_err(|e| format!("读取压缩包失败：{}", e))??;

    *state.current.lock().map_err(|e| e.to_string())? = Some(p.clone());
    Ok(ArchiveInfo {
        path: p.to_string_lossy().to_string(),
        format: fmt,
        entries,
    })
}

fn collect_tar<R: Read>(ar: &mut tar::Archive<R>, entries: &mut Vec<EntryInfo>) -> Result<(), String> {
    for entry in ar.entries().map_err(|e| format!("无法读取 tar：{}", e))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .to_string();
        let date = entry
            .header()
            .mtime()
            .map(fmt_unix)
            .unwrap_or_default();
        entries.push(EntryInfo {
            name,
            is_dir: entry.header().entry_type().is_dir(),
            size: entry.header().size().map_err(|e| e.to_string())?,
            compressed_size: 0,
            date,
        });
    }
    Ok(())
}

/// 解压选中的一个条目到目标文件夹，返回解压后的完整路径。
/// 只用于本应用私有临时目录（overwrite=true），仍拒绝经过符号链接/重解析点的路径。
#[tauri::command]
fn extract_entry(path: String, name: String, dest: String) -> Result<String, String> {
    let p = PathBuf::from(&path);
    let out = PathBuf::from(&dest);
    let target = prepare_target(&out, &name, false, true)?.ok_or("目标已存在")?;
    entry_reader::read_one(&p, &name, |src| {
        let mut dst = File::create(&target)?;
        std::io::copy(src, &mut dst)
    })?;
    Ok(target.to_string_lossy().to_string())
}

/// 把写入的字节累计到解压进度
struct ProgressWriter<W: Write> {
    inner: W,
    progress: Arc<Mutex<ProgressInfo>>,
}

impl<W: Write> Write for ProgressWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        if n > 0 {
            if let Ok(mut p) = self.progress.lock() {
                p.done_bytes = p.done_bytes.saturating_add(n as u64);
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 分块拷贝并实时累加进度（64KB 一块，大文件也能平滑更新）
fn copy_with_progress<R: Read + ?Sized, W: Write>(
    r: &mut R,
    w: &mut W,
    progress: &Arc<Mutex<ProgressInfo>>,
) -> std::io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        total += n as u64;
        if let Ok(mut p) = progress.lock() {
            p.done_bytes += n as u64;
        }
    }
    Ok(total)
}

fn set_progress_current(progress: &Arc<Mutex<ProgressInfo>>, name: &str) {
    if let Ok(mut p) = progress.lock() {
        p.current = name.to_string();
    }
}

/// 解压全部条目的内部实现；传入 progress 时实时上报进度
fn extract_all_inner(
    p: &Path,
    out: &Path,
    progress: Option<&Arc<Mutex<ProgressInfo>>>,
) -> Result<(), String> {
    fs::create_dir_all(out).map_err(|e| format!("无法创建目标目录：{}", e))?;
    let fmt = detect_format(p);
    // 没有外部进度时用个本地占位，简化分支
    let local = Arc::new(Mutex::new(ProgressInfo::default()));
    let prog = progress.unwrap_or(&local);

    match fmt.as_str() {
        "zip" => {
            let mut archive = entry_reader::open_zip(p)?;
            for i in 0..archive.len() {
                let mut f = archive.by_index(i).map_err(|e| e.to_string())?;
                let name = f.name().to_string();
                let is_dir = f.is_dir();
                let target = match prepare_target(out, &name, is_dir, false) {
                    Ok(Some(t)) => t,
                    _ => {
                        mark_skipped(prog);
                        continue;
                    }
                };
                if is_dir {
                    continue;
                }
                set_progress_current(prog, &name);
                let mut w = File::create(&target).map_err(|e| e.to_string())?;
                copy_with_progress(&mut f, &mut w, prog).map_err(|e| e.to_string())?;
            }
        }
        "7z" => {
            let mut reader = SevenZReader::open(p, Password::empty()).map_err(|e| e.to_string())?;
            let out2 = out.to_path_buf();
            let prog_arc = prog.clone();
            reader
                .for_each_entries(|entry, src| {
                    let name = entry.name();
                    let is_dir = entry.is_directory();
                    let target = match prepare_target(&out2, name, is_dir, false) {
                        Ok(Some(t)) => t,
                        _ => {
                            mark_skipped(&prog_arc);
                            return Ok(true);
                        }
                    };
                    if is_dir {
                        return Ok(true);
                    }
                    set_progress_current(&prog_arc, name);
                    let mut w = match File::create(&target) {
                        Ok(w) => w,
                        Err(_) => {
                            mark_skipped(&prog_arc);
                            return Ok(true);
                        }
                    };
                    if copy_with_progress(src, &mut w, &prog_arc).is_err() {
                        mark_skipped(&prog_arc);
                    }
                    Ok(true)
                })
                .map_err(|e| e.to_string())?;
        }
        "rar" => {
            use rar_reader::{Archive, Limits};
            let mut archive = Archive::open_path(p, Limits::default())
                .map_err(|e| format!("无法读取 RAR：{}", e))?;
            let count = archive.entries().len();
            for index in 0..count {
                let (name, is_dir, is_file, encrypted) = {
                    let e = &archive.entries()[index];
                    (normalize_sep(&e.name), e.is_dir(), e.is_file(), e.encrypted)
                };
                if is_dir {
                    if prepare_target(out, &name, true, false).is_err() {
                        mark_skipped(prog);
                    }
                    continue;
                }
                if !is_file || encrypted {
                    mark_skipped(prog);
                    continue;
                }
                let target = match prepare_target(out, &name, false, false) {
                    Ok(Some(t)) => t,
                    _ => {
                        mark_skipped(prog);
                        continue;
                    }
                };
                set_progress_current(prog, &name);
                let file = match File::create(&target) {
                    Ok(f) => f,
                    Err(_) => {
                        mark_skipped(prog);
                        continue;
                    }
                };
                let mut writer = ProgressWriter {
                    inner: file,
                    progress: prog.clone(),
                };
                if let Err(e) = archive.extract(index, &mut writer) {
                    drop(writer);
                    let _ = fs::remove_file(&target);
                    return Err(format!("解压 RAR 条目失败（{}）：{}", name, e));
                }
            }
        }
        "tar" | "tar.gz" => {
            let file = File::open(p).map_err(|e| e.to_string())?;
            if fmt == "tar.gz" {
                let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(file));
                extract_tar_with_progress(&mut ar, out, prog)?;
            } else {
                let mut ar = tar::Archive::new(file);
                extract_tar_with_progress(&mut ar, out, prog)?;
            }
        }
        "gz" => {
            let file = File::open(p).map_err(|e| e.to_string())?;
            let mut dec = flate2::read::GzDecoder::new(file);
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            set_progress_current(prog, name);
            match prepare_target(out, name, false, false) {
                Ok(Some(target)) => {
                    let mut w = File::create(&target).map_err(|e| e.to_string())?;
                    copy_with_progress(&mut dec, &mut w, prog).map_err(|e| e.to_string())?;
                }
                _ => mark_skipped(prog),
            }
        }
        other => return Err(format!("暂不支持的格式：{}", other)),
    }
    Ok(())
}

/// 逐条解压 tar 并上报进度；符号链接/硬链接/设备等非普通条目一律跳过，
/// 防止借助链接逃逸目标目录。
fn extract_tar_with_progress<R: Read>(
    ar: &mut tar::Archive<R>,
    out: &Path,
    progress: &Arc<Mutex<ProgressInfo>>,
) -> Result<(), String> {
    let entries = ar.entries().map_err(|e| format!("解压失败：{}", e))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("解压失败：{}", e))?;
        let name = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .to_string();
        let et = entry.header().entry_type();
        if et.is_dir() {
            if prepare_target(out, &name, true, false).is_err() {
                mark_skipped(progress);
            }
            continue;
        }
        if !et.is_file() {
            mark_skipped(progress);
            continue;
        }
        set_progress_current(progress, &name);
        let target = match prepare_target(out, &name, false, false) {
            Ok(Some(t)) => t,
            _ => {
                mark_skipped(progress);
                continue;
            }
        };
        let mut w = File::create(&target).map_err(|e| e.to_string())?;
        copy_with_progress(&mut entry, &mut w, progress).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 解压全部条目到目标文件夹
#[tauri::command]
fn extract_all(path: String, dest: String) -> Result<(), String> {
    extract_all_inner(&PathBuf::from(&path), &PathBuf::from(&dest), None)
}

fn gzip_size(p: &Path) -> u64 {
    use std::io::{Seek, SeekFrom};
    let mut buf = [0; 4];
    let result = File::open(p).and_then(|mut file| {
        file.seek(SeekFrom::End(-4))?;
        file.read_exact(&mut buf)
    });
    if result.is_ok() { u32::from_le_bytes(buf) as u64 } else { 0 }
}

/// 弹出系统文件对话框，选择压缩包，返回路径（取消返回 None）
#[tauri::command]
fn pick_archive() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("选择压缩包")
        .add_filter(
            "压缩包",
            &["zip", "7z", "tar", "gz", "tgz", "bz2", "rar", "zst"],
        )
        .add_filter("所有文件", &["*"])
        .pick_file()
        .map(|p| p.to_string_lossy().to_string())
}

/// 去掉压缩包的后缀，得到“压缩包名”作为同名文件夹名
fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let lower = name.to_lowercase();
    for suffix in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tbz2", ".zip", ".7z", ".rar", ".tar", ".gz",
    ] {
        if lower.ends_with(suffix) {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    name.to_string()
}

/// 压缩包内是否已经由单个顶层文件夹包住所有条目（文件夹名不必与压缩包同名）
fn has_single_top_folder(entries: &[EntryInfo]) -> bool {
    let mut top: Option<String> = None;
    let mut has_children = false;
    for e in entries {
        let norm = normalize_sep(&e.name);
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        if parts.len() > 1 || e.is_dir {
            has_children = true;
        }
        match &top {
            None => top = Some(parts[0].to_lowercase()),
            Some(t) if t == &parts[0].to_lowercase() => {}
            _ => return false,
        }
    }
    has_children && top.is_some()
}

struct SmartPlan {
    path: PathBuf,
    target: PathBuf,
}

/// 为单个压缩包计算智能解压目标目录与总字节数（不解压数据）
fn plan_smart_extract(p: &Path) -> Result<(SmartPlan, u64), String> {
    if !p.exists() {
        return Err(format!("文件不存在：{}", p.display()));
    }
    let fmt = detect_format(p);
    let parent = match p.parent() {
        Some(par) if !par.as_os_str().is_empty() => par.to_path_buf(),
        _ => PathBuf::from("."),
    };
    if fmt == "gz" {
        return Ok((
            SmartPlan {
                path: p.to_path_buf(),
                target: parent,
            },
            gzip_size(p),
        ));
    }
    let entries = collect_entries(p, &fmt)?;
    let stem = archive_stem(p);
    let target = if !stem.is_empty() && has_single_top_folder(&entries) {
        parent
    } else {
        parent.join(&stem)
    };
    // 复用目录判断时的清单，避免为计算进度再次完整解码 tar.gz。
    let total = entries
        .iter()
        .filter(|e| !e.is_dir)
        .fold(0u64, |sum, e| sum.saturating_add(e.size));
    Ok((
        SmartPlan {
            path: p.to_path_buf(),
            target,
        },
        total,
    ))
}

fn batch_error_text(failed: &[(String, String)], total_inputs: usize) -> String {
    if total_inputs <= 1 {
        return failed
            .first()
            .map(|(_, e)| e.clone())
            .unwrap_or_else(|| "处理失败".into());
    }
    let head: Vec<String> = failed
        .iter()
        .take(3)
        .map(|(n, e)| format!("{}：{}", n, e))
        .collect();
    if failed.len() > 3 {
        format!("{} 个项目失败：{} 等", failed.len(), head.join("；"))
    } else {
        format!("{} 个项目失败：{}", failed.len(), head.join("；"))
    }
}

/// 批量智能解压：依次处理多个压缩包，整体累计进度；单个失败不中断其余。
fn smart_extract_many_run(
    paths: &[PathBuf],
    progress: &Arc<Mutex<ProgressInfo>>,
) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Err("没有要解压的压缩包".into());
    }
    let mut planned: Vec<(String, Result<SmartPlan, String>)> = Vec::with_capacity(paths.len());
    let mut total = 0u64;
    for p in paths {
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| p.to_string_lossy().to_string());
        match plan_smart_extract(p) {
            Ok((plan, bytes)) => {
                total = total.saturating_add(bytes);
                planned.push((name, Ok(plan)));
            }
            Err(e) => planned.push((name, Err(e))),
        }
    }
    if let Ok(mut g) = progress.lock() {
        g.total_bytes = total;
        g.done_bytes = 0;
        g.total_items = paths.len() as u32;
        g.done_items = 0;
    }

    let mut targets: Vec<String> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for (name, plan) in planned {
        if let Ok(mut g) = progress.lock() {
            g.item = name.clone();
        }
        match plan {
            Err(e) => failed.push((name, e)),
            Ok(plan) => match extract_all_inner(&plan.path, &plan.target, Some(progress)) {
                Ok(()) => targets.push(plan.target.to_string_lossy().to_string()),
                Err(e) => failed.push((name, e)),
            },
        }
        if let Ok(mut g) = progress.lock() {
            g.done_items += 1;
        }
    }
    if !failed.is_empty() {
        return Err(batch_error_text(&failed, paths.len()));
    }
    Ok(targets)
}

#[cfg(test)]
fn smart_extract_run(p: &Path, progress: &Arc<Mutex<ProgressInfo>>) -> Result<String, String> {
    let paths = [p.to_path_buf()];
    let mut targets = smart_extract_many_run(&paths, progress)?;
    targets
        .pop()
        .ok_or_else(|| "解压未产生目标目录".to_string())
}

/// 智能解压到当前文件夹（压缩包所在目录）：
/// 包里已有单个顶层文件夹就直接解压，否则自动包一层同名文件夹。
/// 支持传入多个压缩包，在后台线程依次处理并实时更新整体进度。
#[tauri::command]
fn smart_extract(paths: Vec<String>, state: State<'_, AppState>) -> Result<(), String> {
    if paths.is_empty() {
        return Err("未找到要解压的压缩包".into());
    }
    let list: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    {
        let mut g = state.progress.lock().map_err(|e| e.to_string())?;
        if g.active {
            return Err("已有解压任务正在进行".into());
        }
        *g = ProgressInfo {
            active: true,
            ..Default::default()
        };
    }
    let progress = state.progress.clone();
    let progress_thread = progress.clone();
    std::thread::spawn(move || {
        let result = smart_extract_many_run(&list, &progress_thread);
        if let Ok(mut g) = progress.lock() {
            g.active = false;
            g.done = true;
            match result {
                Ok(targets) => {
                    if targets.len() == 1 {
                        g.target = targets[0].clone();
                    }
                }
                Err(e) => g.error = Some(e),
            }
        }
    });
    Ok(())
}

/// 把外部文件/文件夹压缩为 zip 或 7z（后台线程，实时更新进度）。
/// `together=true` 合并成一个压缩包；`false` 每个源分别生成压缩包。
#[tauri::command]
fn compress_paths(
    paths: Vec<String>,
    format: String,
    together: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("未找到要压缩的文件或文件夹".into());
    }
    if format != "zip" && format != "7z" {
        return Err(format!("不支持的压缩格式：{}", format));
    }
    let sources: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    {
        let mut g = state.progress.lock().map_err(|e| e.to_string())?;
        if g.active {
            return Err("已有任务正在进行".into());
        }
        *g = ProgressInfo {
            active: true,
            ..Default::default()
        };
    }
    let progress = state.progress.clone();
    let progress_thread = progress.clone();
    let fmt = format.clone();
    std::thread::spawn(move || {
        let result = archive_edit::compress_many(&sources, &fmt, together, &progress_thread)
            .map(|outs| {
                if outs.len() == 1 {
                    outs[0].to_string_lossy().to_string()
                } else {
                    String::new()
                }
            });
        if let Ok(mut g) = progress.lock() {
            g.active = false;
            g.done = true;
            match result {
                Ok(out) => g.target = out,
                Err(e) => g.error = Some(e),
            }
        }
    });
    Ok(())
}

/// 把选中的文件/文件夹解压到临时目录，再启动系统级拖拽。
/// 拖到资源管理器 / 桌面松手，文件就会解压到目标位置。
#[tauri::command]
async fn drag_out(app: tauri::AppHandle, path: String, names: Vec<String>) -> Result<(), String> {
    if names.is_empty() {
        return Err("没有选中任何项".into());
    }
    // 提取过程（可能很慢）放到后台线程，避免阻塞 UI
    let (tmp_root, items) = tauri::async_runtime::spawn_blocking(
        move || -> Result<(PathBuf, Vec<PathBuf>), String> {
            let p = PathBuf::from(&path);
            let tmp_root = unique_temp_dir("duckduck_drag")?;
            match entry_reader::extract_selection(&p, &names, &tmp_root) {
                Ok(items) => Ok((tmp_root, items)),
                Err(e) => {
                    let _ = fs::remove_dir_all(&tmp_root);
                    Err(e)
                }
            }
        },
    )
    .await
    .map_err(|e| format!("准备拖出失败：{}", e))??;

    if items.is_empty() {
        let _ = fs::remove_dir_all(&tmp_root);
        return Err("没有可拖出的文件".into());
    }
    // DoDragDrop 必须在 UI 主线程（拥有窗口消息循环）调用，否则收不到鼠标事件会一直卡住
    let tmp_for_cleanup = tmp_root.clone();
    let res = app.run_on_main_thread(move || {
        let _ = dragout::start_drag(items);
        // 拖放完成（接收方已复制完文件）后清理本次任务的独立临时目录
        let _ = fs::remove_dir_all(&tmp_for_cleanup);
    });
    if let Err(e) = res {
        let _ = fs::remove_dir_all(&tmp_root);
        return Err(format!("无法调度到主线程：{}", e));
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewInfo {
    kind: String, // "text" | "image" | "unsupported"
    content: String,
    truncated: bool,
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 解析简单的 OpenXML 标签名为 (name, closing, self_closing)
fn parse_tag(tag_inner: &str) -> (&str, bool, bool) {
    let s = tag_inner.trim();
    if let Some(rest) = s.strip_prefix('/') {
        let name = rest
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        (name, true, false)
    } else {
        let self_close = s.ends_with('/');
        let name = s
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        (name, false, self_close)
    }
}

/// 从 OOXML 片段提取文本：text_elem 文本元素，para_elem 段落元素（结束时换行）
fn ooxml_text(xml: &str, text_elem: &str, para_elem: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(lt) = xml[pos..].find('<').map(|x| pos + x) {
        let Some(gt) = xml[lt..].find('>').map(|x| lt + x) else {
            break;
        };
        let inner = &xml[lt + 1..gt];
        let (name, closing, self_closing) = parse_tag(inner);
        if closing {
            if name == para_elem {
                out.push('\n');
            }
            pos = gt + 1;
            continue;
        }
        if self_closing {
            if name == "w:br" || name == "a:br" {
                out.push('\n');
            } else if name == "w:tab" {
                out.push('\t');
            }
            pos = gt + 1;
            continue;
        }
        if name == text_elem {
            let close = format!("</{}>", text_elem);
            if let Some(rel) = xml[gt + 1..].find(&close) {
                out.push_str(&xml_unescape(&xml[gt + 1..gt + 1 + rel]));
                pos = gt + 1 + rel + close.len();
                continue;
            }
        }
        pos = gt + 1;
    }
    out
}

fn open_zip_from(path: &str) -> Result<ZipArchive<File>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    ZipArchive::new(file).map_err(|e| e.to_string())
}

fn read_zip_text(zip: &mut ZipArchive<File>, name: &str) -> Result<String, String> {
    let mut f = zip.by_name(name).map_err(|e| e.to_string())?;
    let mut s = String::new();
    f.read_to_string(&mut s).map_err(|e| e.to_string())?;
    Ok(s)
}

fn docx_preview(path: &str) -> Result<String, String> {
    let mut zip = open_zip_from(path)?;
    let xml = read_zip_text(&mut zip, "word/document.xml")?;
    Ok(ooxml_text(&xml, "w:t", "w:p"))
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct SheetTable {
    name: String,
    rows: Vec<Vec<String>>,
    truncated: bool,
}

const XLSX_MAX_ROWS: usize = 300;
const XLSX_MAX_COLS: usize = 50;
const XLSX_MAX_SHEETS: usize = 12;

fn xlsx_push_ref(buf: &mut String, e: &quick_xml::events::BytesRef) {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        buf.push(ch);
    } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(e.as_ref()) {
        buf.push_str(s);
    } else {
        buf.push('&');
        buf.push_str(e.as_ref());
        buf.push(';');
    }
}

fn xlsx_attr(e: &quick_xml::events::BytesStart, key: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.as_ref() == key).and_then(|a| {
        a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()
            .map(|v| v.into_owned())
    })
}

/// 解析 sharedStrings.xml：支持普通文本、富文本多个 <t>，忽略拼音注释 <rPh>
fn xlsx_shared_strings_xml(xml: &str) -> Vec<String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut phonetic = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "si" => {
                    cur.clear();
                    in_si = true;
                    in_t = false;
                    phonetic = 0;
                }
                "rPh" if in_si => phonetic += 1,
                "t" if in_si && phonetic == 0 => in_t = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "rPh" if phonetic > 0 => phonetic -= 1,
                "si" => {
                    in_si = false;
                    in_t = false;
                    out.push(std::mem::take(&mut cur));
                }
                _ => {}
            },
            Ok(Event::Text(e)) if in_si && in_t => cur.push_str(&e.xml10_content()),
            Ok(Event::GeneralRef(e)) if in_si && in_t => xlsx_push_ref(&mut cur, &e),
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn col_index(cell_ref: &str) -> usize {
    let mut n = 0usize;
    for c in cell_ref.chars() {
        if c.is_ascii_alphabetic() {
            n = n * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
        } else {
            break;
        }
    }
    n.saturating_sub(1)
}

/// 从 workbook.xml + rels 解析工作表名称和实际文件路径；失败时回退按 sheetN 扫描
fn xlsx_sheet_list(zip: &mut ZipArchive<File>) -> Vec<(String, String)> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    use std::collections::HashMap;

    let wb = read_zip_text(zip, "xl/workbook.xml").unwrap_or_default();
    let rels = read_zip_text(zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let mut targets: HashMap<String, String> = HashMap::new();
    {
        let mut reader = Reader::from_str(&rels);
        loop {
            let e = match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e))
                    if e.local_name().as_ref() == "Relationship" =>
                {
                    e
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => continue,
            };
            if let (Some(id), Some(target)) = (xlsx_attr(&e, "Id"), xlsx_attr(&e, "Target")) {
                let cleaned = target.trim_start_matches('/');
                let path = if target.starts_with('/') || cleaned.starts_with("xl/") {
                    cleaned.to_string()
                } else {
                    format!("xl/{}", cleaned.trim_start_matches("./"))
                };
                targets.insert(id, path);
            }
        }
    }

    let mut sheets: Vec<(String, String)> = Vec::new();
    {
        let mut reader = Reader::from_str(&wb);
        loop {
            let e = match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e))
                    if e.local_name().as_ref() == "sheet" =>
                {
                    e
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => continue,
            };
            let name = xlsx_attr(&e, "name")
                .unwrap_or_else(|| format!("工作表 {}", sheets.len() + 1));
            let rid = xlsx_attr(&e, "r:id").or_else(|| xlsx_attr(&e, "id"));
            if let Some(path) = rid
                .and_then(|id| targets.get(&id).cloned())
                .or_else(|| Some(format!("xl/worksheets/sheet{}.xml", sheets.len() + 1)))
            {
                sheets.push((name, path));
            }
        }
    }

    if sheets.is_empty() {
        let mut names = Vec::new();
        for i in 0..zip.len() {
            if let Ok(f) = zip.by_index_raw(i) {
                let name = f.name().to_string();
                if name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml") {
                    names.push(name);
                }
            }
        }
        names.sort_by_key(|n| {
            n.trim_start_matches("xl/worksheets/sheet")
                .trim_end_matches(".xml")
                .parse::<usize>()
                .unwrap_or(0)
        });
        sheets = names
            .into_iter()
            .enumerate()
            .map(|(i, n)| (format!("工作表 {}", i + 1), n))
            .collect();
    }
    sheets
}

/// 解析 worksheet XML 为二维单元格文本；按 r="C5" 定位行列，支持稀疏列/行、公式缓存值、inlineStr
fn xlsx_sheet_rows(xml: &str, shared: &[String]) -> (Vec<Vec<String>>, bool) {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(xml);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut row_idx: Option<usize> = None;
    let mut next_row = 0usize;
    let mut in_cell = false;
    let mut cell_col = 0usize;
    let mut cell_type = String::new();
    let mut cell_text = String::new();
    let mut in_v = false;
    let mut in_t = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "row" => {
                    let r = xlsx_attr(&e, "r")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .map(|n| n.saturating_sub(1))
                        .unwrap_or(next_row);
                    if r >= XLSX_MAX_ROWS {
                        truncated = true;
                        break;
                    }
                    if rows.len() <= r {
                        rows.resize_with(r + 1, Vec::new);
                    }
                    row_idx = Some(r);
                    next_row = r + 1;
                }
                "c" if row_idx.is_some() => {
                    in_cell = true;
                    in_v = false;
                    in_t = false;
                    cell_text.clear();
                    cell_type = xlsx_attr(&e, "t").unwrap_or_default();
                    cell_col = match xlsx_attr(&e, "r") {
                        Some(r) => col_index(&r),
                        None => rows[row_idx.unwrap()].len(),
                    };
                    if cell_col >= XLSX_MAX_COLS {
                        truncated = true;
                        in_cell = false;
                    }
                }
                "v" if in_cell => in_v = true,
                "t" if in_cell => in_t = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "v" => in_v = false,
                "t" => in_t = false,
                "c" => {
                    if in_cell {
                        in_cell = false;
                        in_v = false;
                        in_t = false;
                        let raw = std::mem::take(&mut cell_text);
                        let val = match cell_type.as_str() {
                            "s" => raw
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|i| shared.get(i).cloned())
                                .unwrap_or_default(),
                            "b" => match raw.trim() {
                                "1" => "TRUE".to_string(),
                                "0" => "FALSE".to_string(),
                                _ => raw,
                            },
                            _ => raw,
                        };
                        if let Some(ri) = row_idx {
                            if ri < rows.len() && cell_col < XLSX_MAX_COLS {
                                let row = &mut rows[ri];
                                if row.len() <= cell_col {
                                    row.resize(cell_col + 1, String::new());
                                }
                                row[cell_col] = val;
                            }
                        }
                    }
                }
                "row" => {
                    if let Some(ri) = row_idx {
                        if ri < rows.len() {
                            let row = &mut rows[ri];
                            while row.last().map(|s| s.is_empty()).unwrap_or(false) {
                                row.pop();
                            }
                        }
                    }
                    row_idx = None;
                }
                _ => {}
            },
            Ok(Event::Text(e)) if in_cell && (in_v || in_t) => {
                cell_text.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(e)) if in_cell && (in_v || in_t) => {
                xlsx_push_ref(&mut cell_text, &e);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    while rows
        .last()
        .map(|r| r.iter().all(|s| s.is_empty()))
        .unwrap_or(false)
    {
        rows.pop();
    }
    (rows, truncated)
}

/// 返回 (表格 JSON, 是否截断)；JSON 为 [{ name, rows, truncated }]
fn xlsx_preview(path: &str) -> Result<(String, bool), String> {
    let mut zip = open_zip_from(path)?;
    let shared = read_zip_text(&mut zip, "xl/sharedStrings.xml")
        .map(|xml| xlsx_shared_strings_xml(&xml))
        .unwrap_or_default();

    let sheet_list = xlsx_sheet_list(&mut zip);
    if sheet_list.is_empty() {
        return Err("无法读取表格内容".into());
    }
    let mut tables: Vec<SheetTable> = Vec::new();
    let mut any_truncated = false;
    for (idx, (name, sheet_path)) in sheet_list.into_iter().enumerate() {
        if idx >= XLSX_MAX_SHEETS {
            any_truncated = true;
            break;
        }
        let Ok(xml) = read_zip_text(&mut zip, &sheet_path) else {
            continue;
        };
        let (rows, truncated) = xlsx_sheet_rows(&xml, &shared);
        any_truncated |= truncated;
        tables.push(SheetTable {
            name,
            rows,
            truncated,
        });
    }
    if tables.is_empty() {
        return Err("无法读取表格内容".into());
    }
    let json = serde_json::to_string(&tables).map_err(|e| e.to_string())?;
    Ok((json, any_truncated))
}

fn pptx_preview(path: &str) -> Result<String, String> {
    let mut zip = open_zip_from(path)?;
    let mut slides: Vec<(usize, String)> = Vec::new();
    for i in 0..zip.len() {
        if let Ok(f) = zip.by_index_raw(i) {
            let name = f.name().to_string();
            if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
                let num: usize = name
                    .trim_start_matches("ppt/slides/slide")
                    .trim_end_matches(".xml")
                    .parse()
                    .unwrap_or(0);
                slides.push((num, name));
            }
        }
    }
    slides.sort_by_key(|(n, _)| *n);
    if slides.is_empty() {
        return Err("无法读取演示文稿内容".into());
    }
    let mut out = String::new();
    for (idx, (_, name)) in slides.iter().enumerate() {
        let xml = read_zip_text(&mut zip, name)?;
        let text = ooxml_text(&xml, "a:t", "a:p");
        out.push_str(&format!("── 幻灯片 {} ──\n", idx + 1));
        out.push_str(text.trim());
        out.push_str("\n\n");
    }
    Ok(out.trim_end().to_string())
}

/// 读取压缩包内某个文件的内容用于右侧预览（后台线程执行，避免提取大文件卡住 UI）
#[tauri::command]
async fn preview_file(path: String, name: String) -> Result<PreviewInfo, String> {
    tauri::async_runtime::spawn_blocking(move || preview_file_blocking(path, name))
        .await
        .map_err(|e| format!("预览失败：{}", e))?
}

fn preview_file_blocking(path: String, name: String) -> Result<PreviewInfo, String> {
    let norm = normalize_sep(&name);
    let leaf = norm.rsplit('/').next().unwrap_or("");
    let ext = leaf
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();

    let img_mime = match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        _ => None,
    };

    let media_kind = match ext.as_str() {
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" => Some("audio"),
        "mp4" | "avi" | "mov" | "mkv" | "wmv" | "flv" | "webm" | "m4v" => Some("video"),
        _ => None,
    };

    let office_kind = match ext.as_str() {
        "docx" => Some("docx"),
        "xlsx" => Some("xlsx"),
        "pptx" => Some("pptx"),
        "pdf" => Some("pdf"),
        _ => None,
    };

    // 已知不支持的类型直接返回，避免无谓解压
    const BINARY: &[&str] = &[
        "exe", "dll", "so", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "psd",
        "ai", "db", "sqlite",
    ];
    if img_mime.is_none()
        && media_kind.is_none()
        && office_kind.is_none()
        && BINARY.contains(&ext.as_str())
    {
        return Ok(PreviewInfo {
            kind: "unsupported".into(),
            content: String::new(),
            truncated: false,
        });
    }

    // 旧版 Office 二进制格式
    if matches!(ext.as_str(), "doc" | "xls" | "ppt") {
        return Ok(PreviewInfo {
            kind: "unsupported".into(),
            content: "旧版 Office 格式（.doc/.xls/.ppt）暂不支持预览，可双击用系统程序打开"
                .into(),
            truncated: false,
        });
    }

    if media_kind.is_none() && office_kind.is_none() {
        // 图片直接从条目读取，文本只多读一个字节来判断是否截断。
        const LIMIT: usize = 512 * 1024;
        let mut bytes = Vec::new();
        entry_reader::read_one(Path::new(&path), &name, |src| {
            if img_mime.is_some() {
                src.read_to_end(&mut bytes)
            } else {
                src.take((LIMIT + 1) as u64).read_to_end(&mut bytes)
            }
        })?;
        if let Some(mime) = img_mime {
            return Ok(PreviewInfo {
                kind: "image".into(),
                content: format!("data:{};base64,{}", mime, base64_encode(&bytes)),
                truncated: false,
            });
        }
        if bytes.iter().take(8192).any(|&b| b == 0) {
            return Ok(PreviewInfo {
                kind: "unsupported".into(),
                content: String::new(),
                truncated: false,
            });
        }
        let truncated = bytes.len() > LIMIT;
        bytes.truncate(LIMIT);
        return Ok(PreviewInfo {
            kind: "text".into(),
            content: String::from_utf8_lossy(&bytes).into_owned(),
            truncated,
        });
    }

    let extracted = extract_entry(path, name, preview_dir().to_string_lossy().to_string())?;
    // 音视频 / PDF：把临时文件路径返回给前端，用 asset 协议加载
    if let Some(kind) = media_kind {
        return Ok(PreviewInfo {
            kind: kind.into(),
            content: extracted,
            truncated: false,
        });
    }
    if office_kind == Some("pdf") {
        return Ok(PreviewInfo {
            kind: "pdf".into(),
            content: extracted,
            truncated: false,
        });
    }

    // Office 文档：xlsx 返回结构化表格，其余解析为文本
    let office_text = match office_kind {
        Some("docx") => docx_preview(&extracted)?,
        Some("xlsx") => {
            let (json, truncated) = xlsx_preview(&extracted)?;
            return Ok(PreviewInfo {
                kind: "table".into(),
                content: json,
                truncated,
            });
        }
        Some("pptx") => pptx_preview(&extracted)?,
        _ => return Err("无法识别文档类型".into()),
    };
    Ok(PreviewInfo {
        kind: "text".into(),
        content: office_text,
        truncated: false,
    })
}

/// 把外部文件/文件夹添加进压缩包（dir 为压缩包内的当前目录）
#[tauri::command]
async fn add_to_archive(path: String, dir: String, sources: Vec<String>) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(format!("压缩包不存在：{}", path));
    }
    let srcs: Vec<PathBuf> = sources.into_iter().map(PathBuf::from).collect();
    // 重写压缩包可能耗时，放后台线程避免阻塞 UI
    tauri::async_runtime::spawn_blocking(move || archive_edit::add_to_archive(&p, &dir, &srcs))
        .await
        .map_err(|e| format!("添加失败：{}", e))?
}

/// 从压缩包中移除条目（文件或整个文件夹）
#[tauri::command]
async fn remove_from_archive(path: String, names: Vec<String>) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(format!("压缩包不存在：{}", path));
    }
    tauri::async_runtime::spawn_blocking(move || archive_edit::remove_from_archive(&p, &names))
        .await
        .map_err(|e| format!("移除失败：{}", e))?
}

/// 双击条目：临时解压一个文件并用系统默认程序打开
#[tauri::command]
async fn open_entry(path: String, name: String) -> Result<(), String> {
    let extracted = tauri::async_runtime::spawn_blocking(move || {
        let tmp_root = preview_dir();
        extract_entry(path, name, tmp_root.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("打开失败：{}", e))??;

    #[cfg(target_os = "windows")]
    {
        // 用 ShellExecuteW 以独立参数打开文件，不经过 cmd 解释器，避免文件名中的
        // & | ^ 等元字符被当成命令语法执行。
        use std::os::windows::ffi::OsStrExt;
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let wide: Vec<u16> = std::ffi::OsStr::new(&extracted)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let h = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (h.0 as isize) <= 32 {
            return Err(format!("无法打开：{}", extracted));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new("xdg-open")
            .arg(&extracted)
            .spawn()
            .map_err(|e| format!("无法打开：{}", e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_zip() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../_testdata/测试.zip")
    }

    #[test]
    fn extracts_all_entries() {
        let out = std::env::temp_dir().join("duckduck_test_all");
        let _ = fs::remove_dir_all(&out);
        extract_all(
            test_zip().to_string_lossy().to_string(),
            out.to_string_lossy().to_string(),
        )
        .expect("解压全部应成功");
        assert!(out.join("你好.txt").exists(), "应解出中文名文件");
        assert!(out.join("子目录/nested.txt").exists(), "应保留目录层级");
        let content = fs::read_to_string(out.join("你好.txt")).unwrap();
        assert!(content.contains("DuckDuck"), "内容应正确");
    }

    #[test]
    fn smart_extract_wraps_when_missing_top_folder() {
        // 测试.zip 内是 你好.txt 与 子目录/nested.txt，没有 "测试/" 顶层文件夹
        // 智能解压应在压缩包所在目录下自动创建 测试/ 文件夹并解压进去
        let work = std::env::temp_dir().join("duckduck_test_smart");
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let zip_path = work.join("测试.zip");
        fs::copy(test_zip(), &zip_path).unwrap();
        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        let target = smart_extract_run(&zip_path, &prog).unwrap();
        assert!(Path::new(&target).join("你好.txt").exists(), "应自动包一层同名文件夹");
        assert!(Path::new(&target).join("子目录/nested.txt").exists());
    }

    #[test]
    fn smart_extract_no_extra_wrap_when_top_exists() {
        let work = std::env::temp_dir().join("duckduck_test_smart2");
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        // 构造一个顶层已有文件夹、但名字与压缩包不同的 zip（模拟 ventoy-1.1.19-windows.zip）
        let zip_path = work.join("ventoy-1.1.19-windows.zip");
        {
            use zip::write::SimpleFileOptions;
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file("ventoy-1.1.19/a.txt", SimpleFileOptions::default()).unwrap();
            use std::io::Write;
            w.write_all(b"hi").unwrap();
            w.finish().unwrap();
        }
        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        let target = smart_extract_run(&zip_path, &prog).unwrap();
        // 已有单个顶层文件夹 → 目标就是所在目录，不再多包一层
        assert_eq!(Path::new(&target), work.as_path());
        assert!(work.join("ventoy-1.1.19/a.txt").exists(), "不应多包一层同名文件夹");
        assert!(!work.join("ventoy-1.1.19-windows").exists(), "不应创建额外文件夹");
    }

    #[test]
    fn smart_extract_wraps_when_top_files_mixed() {
        let work = std::env::temp_dir().join("duckduck_test_smart3");
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let zip_path = work.join("混排.zip");
        make_test_zip(
            &zip_path,
            &[("a.txt", b"a"), ("dir/b.txt", b"b")],
        );
        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        let target = smart_extract_run(&zip_path, &prog).unwrap();
        assert_eq!(Path::new(&target), work.join("混排").as_path());
        assert!(work.join("混排/a.txt").exists());
        assert!(work.join("混排/dir/b.txt").exists());
    }

    #[test]
    fn parse_launch_args_supports_multiple_paths_and_modes() {
        let a = parse_launch_args(&[
            "--compress-zip-each".into(),
            "C:\\alpha".into(),
            "C:\\beta".into(),
        ])
        .unwrap();
        assert_eq!(a.mode, "compress-zip-each");
        assert_eq!(a.paths, vec!["C:\\alpha".to_string(), "C:\\beta".to_string()]);

        let open = parse_launch_args(&["x.zip".into(), "y.zip".into()]).unwrap();
        assert_eq!(open.mode, "open");
        assert_eq!(open.paths, vec!["x.zip".to_string()]);

        assert!(parse_launch_args(&["--smart-extract".into()]).is_none());
        let s = parse_launch_args(&[
            "--smart-extract".into(),
            "a.zip".into(),
            "b.7z".into(),
        ])
        .unwrap();
        assert_eq!(s.mode, "smart-extract");
        assert_eq!(s.paths.len(), 2);
    }

    #[test]
    fn smart_extract_many_processes_all_and_reports_failure() {
        let work = unique_temp_dir("duckduck_smart_many").unwrap();
        let flat = work.join("flat.zip");
        let wrapped = work.join("wrapped.zip");
        make_test_zip(&flat, &[("a.txt", b"aaa")]);
        make_test_zip(&wrapped, &[("inner/b.txt", b"bbb")]);

        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        let targets = smart_extract_many_run(&[flat.clone(), wrapped.clone()], &prog).unwrap();
        assert_eq!(targets.len(), 2);
        assert!(work.join("flat/a.txt").exists(), "散落文件应包一层同名文件夹");
        assert!(work.join("inner/b.txt").exists(), "已有顶层文件夹不应多包一层");
        {
            let p = prog.lock().unwrap();
            assert_eq!(p.total_items, 2);
            assert_eq!(p.done_items, 2);
            assert!(p.total_bytes > 0);
            assert_eq!(p.done_bytes, p.total_bytes);
            assert_eq!(p.skipped, 0);
        }

        // 一个失败不影响其余压缩包，错误里带上文件名
        let missing = work.join("missing.zip");
        let extra = work.join("extra.zip");
        make_test_zip(&extra, &[("c.txt", b"ccc")]);
        let prog2 = Arc::new(Mutex::new(ProgressInfo::default()));
        let err = smart_extract_many_run(&[missing, extra], &prog2).unwrap_err();
        assert!(err.contains("missing.zip"), "错误应包含失败文件名：{}", err);
        assert!(work.join("extra/c.txt").exists(), "其余压缩包仍应解压");
        {
            let p = prog2.lock().unwrap();
            assert_eq!(p.total_items, 2);
            assert_eq!(p.done_items, 2);
        }
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn extracts_single_entry() {
        let out = std::env::temp_dir().join("duckduck_test_one");
        let _ = fs::remove_dir_all(&out);
        let target = extract_entry(
            test_zip().to_string_lossy().to_string(),
            "子目录/nested.txt".to_string(),
            out.to_string_lossy().to_string(),
        )
        .expect("解压单个条目应成功");
        assert!(Path::new(&target).exists());
    }

    fn make_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let f = fs::File::create(path).unwrap();
        let mut w = zip::ZipWriter::new(f);
        for (name, data) in entries {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn preview_distinguishes_exact_limit_and_short_prefix() {
        let work = unique_temp_dir("duckduck_preview_test").unwrap();
        let path = work.join("logs.zip");
        let data = vec![b'x'; 512 * 1024 + 1];
        make_test_zip(&path, &[
            ("exact.txt", &data[..data.len() - 1]),
            ("folder\\large.txt", &data),
            ("binary.dat", b"a\0b"),
            ("sample.png", b"abc"),
        ]);
        let preview = |name: &str| preview_file_blocking(path.display().to_string(), name.into()).unwrap();
        let exact = preview("exact.txt");
        let large = preview("folder/large.txt");
        assert!(!exact.truncated && large.truncated);
        assert_eq!(large.content, exact.content);
        assert_eq!(large.content.len(), 512 * 1024);
        assert_eq!(preview("binary.dat").kind, "unsupported");
        assert_eq!(preview("sample.png").content, "data:image/png;base64,YWJj");
        fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn selection_preserves_order_and_folder_boundaries() {
        let work = unique_temp_dir("duckduck_batch_test").unwrap();
        let root = work.join("data");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("sub2")).unwrap();
        fs::write(root.join("sub/a.txt"), b"first").unwrap();
        fs::write(root.join("sub/b.txt"), b"second").unwrap();
        fs::write(root.join("sub2/c.txt"), b"skip").unwrap();
        fs::write(root.join("empty.txt"), b"").unwrap();
        let progress = Arc::new(Mutex::new(ProgressInfo::default()));
        let zip = archive_edit::compress_run(&root, "zip", &progress).unwrap();
        let seven = archive_edit::compress_run(&root, "7z", &progress).unwrap();
        let tgz = work.join("sample.tar.gz");
        let encoder = flate2::write::GzEncoder::new(File::create(&tgz).unwrap(), Default::default());
        let mut tar = tar::Builder::new(encoder);
        tar.append_dir_all("data", &root).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        for (i, path) in [zip, seven, tgz].iter().enumerate() {
            let out = work.join(format!("out{i}"));
            let names = ["data/empty.txt".into(), "data/sub".into()];
            let items = entry_reader::extract_selection(path, &names, &out).unwrap();
            assert_eq!(items, [out.join("data/empty.txt"), out.join("data/sub")]);
            assert_eq!(fs::read(&items[0]).unwrap(), b"");
            assert_eq!(fs::read(items[1].join("a.txt")).unwrap(), b"first");
            assert_eq!(fs::read(items[1].join("b.txt")).unwrap(), b"second");
            assert!(!out.join("data/sub2").exists());
            let preview = preview_file_blocking(path.display().to_string(), "data/sub/b.txt".into()).unwrap();
            assert_eq!(preview.content, "second");
        }
        fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn smart_extract_tar_gz_reuses_total() {
        let work = unique_temp_dir("duckduck_tgz").unwrap();
        let path = work.join("sample.tgz");
        let encoder = flate2::write::GzEncoder::new(File::create(&path).unwrap(), Default::default());
        let mut tar = tar::Builder::new(encoder);
        for name in ["a", "b"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, &b"abc"[..]).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        smart_extract_run(&path, &prog).unwrap();
        let stats = prog.lock().unwrap();
        assert_eq!(stats.total_bytes, 6);
        assert_eq!(stats.done_bytes, 6);
        fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn extraction_skips_existing_files_and_blocks_traversal() {
        let work = std::env::temp_dir().join("duckduck_test_safety");
        let _ = fs::remove_dir_all(&work);
        let dest = work.join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("a.txt"), b"keep me").unwrap();

        let zip_path = work.join("evil.zip");
        make_test_zip(
            &zip_path,
            &[
                ("a.txt", b"new content"),
                ("../escape.txt", b"pwned"),
                ("sub/b.txt", b"ok"),
            ],
        );

        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        extract_all_inner(&zip_path, &dest, Some(&prog)).expect("解压应继续，只跳过问题条目");
        assert_eq!(
            fs::read(dest.join("a.txt")).unwrap(),
            b"keep me",
            "默认策略不得覆盖已有文件"
        );
        assert!(dest.join("sub/b.txt").exists(), "正常条目应解出");
        assert!(
            !work.join("escape.txt").exists(),
            "路径穿越条目不得写到目标目录之外"
        );
        let skipped = prog.lock().unwrap().skipped;
        assert!(skipped >= 2, "已存在文件与非法路径都应计为跳过，实际 {}", skipped);
    }

    #[test]
    fn extraction_refuses_symlink_traversal() {
        let work = std::env::temp_dir().join("duckduck_test_symlink");
        let _ = fs::remove_dir_all(&work);
        let dest = work.join("dest");
        let outside = work.join("outside");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(&outside).unwrap();

        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&outside, dest.join("link"));
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, dest.join("link"));
        // 无权限创建符号链接的环境直接跳过该断言
        if made.is_err() {
            eprintln!("skipping symlink test: cannot create symlink");
            return;
        }

        let zip_path = work.join("link.zip");
        make_test_zip(&zip_path, &[("link/pwn.txt", b"pwned")]);
        let prog = Arc::new(Mutex::new(ProgressInfo::default()));
        extract_all_inner(&zip_path, &dest, Some(&prog)).expect("不应崩溃");
        assert!(
            !outside.join("pwn.txt").exists(),
            "不得沿符号链接写出目标目录"
        );
        assert!(prog.lock().unwrap().skipped >= 1);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_alternate_data_stream_names() {
        let dest = std::env::temp_dir().join("duckduck_test_colon");
        let _ = fs::create_dir_all(&dest);
        assert!(prepare_target(&dest, "a:b.txt", false, false).is_err());
    }

    #[test]
    fn xlsx_preview_builds_structured_tables() {
        let work = unique_temp_dir("duckduck_xlsx_test").unwrap();
        let path = work.join("book.xlsx");
        {
            use std::io::Write;
            use zip::write::SimpleFileOptions;
            let mut z = zip::ZipWriter::new(File::create(&path).unwrap());
            let opt = SimpleFileOptions::default();
            let files: [(&str, &str); 5] = [
                (
                    "xl/workbook.xml",
                    r#"<workbook xmlns:r="r"><sheets><sheet name="接口清单" sheetId="1" r:id="rId1"/><sheet name="空表" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="/xl/worksheets/sheet2.xml"/></Relationships>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<sst><si><t>标题 &amp; 说明</t></si><si><r><t>富</t></r><r><t>文本</t></r><rPh><t>pinyin</t></rPh></si><si><t>值</t></si></sst>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c><c r="D1" t="b"><v>1</v></c></row><row r="2"><c r="B2" t="inlineStr"><is><t>内联文本</t></is></c><c r="C2"><f>1+1</f><v>2</v></c><c r="E2" t="str"><f>A1</f><v>ab</v></c></row><row r="3"><c r="A3" t="s"><v>2</v></c></row></sheetData></worksheet>"#,
                ),
                ("xl/worksheets/sheet2.xml", r#"<worksheet><sheetData/></worksheet>"#),
            ];
            for (name, data) in files {
                z.start_file(name, opt).unwrap();
                z.write_all(data.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let (json, truncated) =
            xlsx_preview(&path.to_string_lossy()).expect("xlsx 应解析为结构化表格");
        assert!(!truncated);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let sheets = v.as_array().unwrap();
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0]["name"], "接口清单");
        assert_eq!(sheets[1]["name"], "空表");
        let rows = sheets[0]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect::<Vec<_>>(),
            vec!["标题 & 说明", "", "富文本", "TRUE"]
        );
        assert_eq!(
            rows[1].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect::<Vec<_>>(),
            vec!["", "内联文本", "2", "", "ab"]
        );
        assert_eq!(rows[2][0], "值");
        assert!(sheets[1]["rows"].as_array().unwrap().is_empty());
        let _ = fs::remove_dir_all(work);
    }

    #[test]
    fn xlsx_sheet_rows_caps_rows_and_cols() {
        let mut xml = String::from("<worksheet><sheetData>");
        for i in 1..=XLSX_MAX_ROWS + 5 {
            xml.push_str(&format!("<row r=\"{i}\"><c r=\"A{i}\"><v>{i}</v></c></row>"));
        }
        xml.push_str("</sheetData></worksheet>");
        let (rows, truncated) = xlsx_sheet_rows(&xml, &[]);
        assert_eq!(rows.len(), XLSX_MAX_ROWS);
        assert!(truncated);
        assert_eq!(rows[0], vec!["1"]);

        let wide = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>a</v></c><c r="AY1"><v>far</v></c></row></sheetData></worksheet>"#;
        let (rows2, tr2) = xlsx_sheet_rows(wide, &[]);
        assert!(tr2, "超过最大列数应标记截断");
        assert_eq!(rows2[0], vec!["a"]);
    }

    #[test]
    fn detects_rar_format_and_stem() {
        assert_eq!(detect_format(Path::new("archive.rar")), "rar");
        assert_eq!(detect_format(Path::new("ARCHIVE.RAR")), "rar");
        assert_eq!(archive_stem(Path::new("archive.rar")), "archive");
    }

    #[test]
    fn malicious_entry_name_is_listed_verbatim() {
        let work = std::env::temp_dir().join("duckduck_test_malicious_name");
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let zip_path = work.join("xss.zip");
        let evil = "<img src=x onerror=alert(1)>.txt";
        make_test_zip(&zip_path, &[(evil, b"hello")]);
        let entries = collect_entries(&zip_path, "zip").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, evil);
    }
}

fn main() {
    // 供安装/卸载程序调用：只写入或清理资源管理器右键菜单与默认应用注册，不启动界面
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|a| a == "--register-shell") {
        let menu_ok = shell_integration::register_context_menu().is_ok();
        // 安装时先尝试静默设为默认；已有 UserChoice 的格式留给完成页的确认界面
        let assoc_ok = associations::register_and_set_defaults(false).is_ok();
        std::process::exit(if menu_ok && assoc_ok { 0 } else { 1 });
    }
    if raw_args.iter().any(|a| a == "--set-default") || raw_args.iter().any(|a| a == "--set-default-ui") {
        let open_ui = raw_args.iter().any(|a| a == "--set-default-ui");
        let ok = associations::register_and_set_defaults(open_ui).is_ok();
        std::process::exit(if ok { 0 } else { 1 });
    }
    if raw_args.iter().any(|a| a == "--unregister-shell") {
        let _ = shell_integration::unregister_context_menu();
        let _ = associations::unregister_associations();
        std::process::exit(0);
    }
    let mut state = AppState::default();
    let mut forced_task_mode: Option<String> = None;
    if let Some(pos) = raw_args.iter().position(|a| a == "--batch-worker") {
        let mode = raw_args.get(pos + 1).cloned().unwrap_or_default();
        if !batch_gather::is_task_mode(&mode) {
            std::process::exit(2);
        }
        // 多进程同时启动后台汇总进程时只有一个竞选成功，其余直接退出
        let Some(pending) = batch_gather::start_worker(&mode) else {
            std::process::exit(0);
        };
        state.pending_batch = Some(pending);
        forced_task_mode = Some(mode);
    } else if let Some(mut action) = parse_launch_action() {
        // 多选时资源管理器按项启动进程：优先从资源管理器当前选中项读取整批路径，
        // 由一个进程直接处理，其余同批进程立即退出；读取失败时退回后台汇总进程。
        if batch_gather::is_task_mode(&action.mode) {
            match batch_gather::resolve_action(&action.mode, &action.paths) {
                batch_gather::BatchResolution::Ready(paths) => action.paths = paths,
                batch_gather::BatchResolution::Duplicate => std::process::exit(0),
                batch_gather::BatchResolution::Worker => {
                    if batch_gather::dispatch_to_worker(&action.mode, &action.paths) {
                        std::process::exit(0);
                    }
                }
            }
        }
        // 交接失败时退化：本进程按普通任务窗口处理自己的路径
        if let Ok(mut l) = state.launch.lock() {
            *l = Some(action);
        }
    }
    let task_mode = forced_task_mode.or_else(|| {
        state
            .launch
            .lock()
            .ok()
            .and_then(|l| l.as_ref().and_then(|a| batch_gather::is_task_mode(&a.mode).then(|| a.mode.clone())))
    });
    let mut context = tauri::generate_context!();
    if task_mode.is_some() {
        // 右键任务只需要进度窗，跳过主界面的 WebView 和脚本初始化。
        context.config_mut().app.windows[0].create = false;
    }
    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            open_archive,
            extract_entry,
            extract_all,
            open_entry,
            pick_archive,
            take_dropped_files,
            smart_extract,
            compress_paths,
            get_progress,
            drag_out,
            preview_file,
            add_to_archive,
            remove_from_archive,
            take_launch_action,
            quit_task
        ])
        .setup(move |app| {
            if let Some(mode) = task_mode {
                let (page, title) = match mode.as_str() {
                    "smart-extract" => ("extract.html", "DuckDuck 智能解压"),
                    "compress-7z" => ("compress.html", "DuckDuck 压缩为 7z"),
                    "compress-7z-each" => ("compress.html", "DuckDuck 分别压缩为 7z"),
                    "compress-zip-each" => ("compress.html", "DuckDuck 分别压缩为 zip"),
                    _ => ("compress.html", "DuckDuck 压缩为 zip"),
                };
                let built = tauri::WebviewWindowBuilder::new(
                    app,
                    "task",
                    tauri::WebviewUrl::App(page.into()),
                )
                .title(title)
                .inner_size(440.0, 176.0)
                .resizable(false)
                .maximizable(false)
                .center()
                .build();
                if built.is_ok() {
                    return Ok(());
                }
                // 小窗创建失败时仍可回退到主界面。
                tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                    .build()?;
            }
            if let Some(main) = app.get_webview_window("main") {
                main.show()?;
            }
            // 安装程序会注册菜单。便携版首次运行或移动后在后台补齐。
            tauri::async_runtime::spawn_blocking(shell_integration::ensure_shell_integration);

            // 保留队列接住页面加载期间的拖放，页面就绪后由事件触发读取。
            let handle = app.handle().clone();
            if let Some(window) = app.get_webview_window("main") {
                window.on_window_event(move |event| {
                    if let WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) = event {
                        let list: Vec<String> = paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                        if !list.is_empty() {
                            if let Some(state) = handle.try_state::<AppState>() {
                                if let Ok(mut dropped) = state.dropped.lock() {
                                    dropped.extend(list);
                                }
                                let _ = handle.emit("files-dropped", ());
                            }
                        }
                    }
                });
            }
            Ok(())
        })
        .run(context)
        .expect("DuckDuck 启动失败");
}

/// 手动运行性能样本：cargo test --release archive_timings -- --ignored --nocapture
#[cfg(test)]
#[test]
#[ignore]
fn archive_timings() {
    use std::time::Instant;
    let dir = unique_temp_dir("duckduck_bench").unwrap();
    let file = dir.join("sample.zip");
    let mut zip = zip::ZipWriter::new(File::create(&file).unwrap());
    for i in 0..3000 {
        zip.start_file(format!("dir/{i}.txt"), zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"hello").unwrap();
    }
    zip.start_file("log.txt", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(&vec![b'x'; 16 * 1024 * 1024]).unwrap();
    drop(zip.finish().unwrap());
    for _ in 0..4 {
        let t = Instant::now();
        assert_eq!(collect_entries(&file, "zip").unwrap().len(), 3001);
        let list = t.elapsed();
        let info = preview_file_blocking(file.display().to_string(), "log.txt".into()).unwrap();
        assert!(info.truncated && info.content.len() == 524288);
        println!("list {:?} preview {:?}", list, t.elapsed() - list);
    }
    fs::remove_dir_all(dir).unwrap();
}
