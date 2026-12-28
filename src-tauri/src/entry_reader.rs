//! 单项预览、打开和批量拖出共用一个读取流程。每次操作只打开一次压缩包。
use super::{detect_format, normalize_sep, prepare_target, safe_target};
use sevenz_rust::{Archive, BlockDecoder};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

fn rar_temp_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "duckduck_rar_{}_{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

// zip 会在每个本地文件头处先定位再跳过文件名。普通 BufReader 的 seek
// 会丢弃缓冲区，顺序浏览许多小文件时用 seek_relative 复用已读的数据。
pub struct ZipReader {
    inner: BufReader<File>,
    pos: u64,
}

impl Read for ZipReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for ZipReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::Start(pos) = to {
            if let Ok(delta) = i64::try_from(i128::from(pos) - i128::from(self.pos)) {
                self.inner.seek_relative(delta)?;
                self.pos = pos;
                return Ok(pos);
            }
        }
        self.pos = self.inner.seek(to)?;
        Ok(self.pos)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.pos)
    }
}

pub fn open_zip(path: &Path) -> Result<ZipArchive<ZipReader>, String> {
    let file = File::open(path).map_err(|e| format!("无法打开文件：{}", e))?;
    ZipArchive::new(ZipReader {
        // 64 KiB 缓冲减少顺序读取很多小条目时的系统调用次数
        inner: BufReader::with_capacity(64 * 1024, file),
        pos: 0,
    })
    .map_err(|e| format!("无法读取 zip：{}", e))
}

/// 单文件直接查索引，只有老式反斜杠路径需要回退到名称匹配。
pub fn read_one<T>(
    path: &Path,
    name: &str,
    mut read: impl FnMut(&mut dyn Read) -> io::Result<T>,
) -> Result<T, String> {
    let name = normalize_sep(name);
    let missing = "压缩包内找不到该文件";
    if detect_format(path) == "zip" {
        let mut zip = open_zip(path)?;
        let index = zip.index_for_name(&name)
            .or_else(|| zip.file_names().position(|n| normalize_sep(n) == name))
            .ok_or(missing)?;
        let mut file = zip.by_index(index).map_err(|e| e.to_string())?;
        return read(&mut file).map_err(|e| e.to_string());
    }
    let mut result = None;
    visit(path, |n| n == name, |_, src| {
        result = Some(read(src).map_err(|e| e.to_string())?);
        Ok(false)
    })?;
    result.ok_or_else(|| missing.to_string())
}

pub fn extract_selection(path: &Path, names: &[String], out: &Path) -> Result<Vec<PathBuf>, String> {
    let names: Vec<_> = names.iter()
        .map(|n| normalize_sep(n).trim_end_matches('/').to_owned())
        .filter(|n| !n.is_empty())
        .collect();
    let selected: HashSet<_> = names.iter().map(String::as_str).collect();
    let matches = |name: &str| {
        selected.contains(name) || name.match_indices('/').any(|(i, _)| selected.contains(&name[..i]))
    };
    if detect_format(path) == "rar" {
        use rar_reader::{Archive, Limits};
        let mut archive = Archive::open_path(path, Limits::default())
            .map_err(|e| format!("无法读取 RAR：{}", e))?;
        let count = archive.entries().len();
        for index in 0..count {
            let (name, is_dir, is_file, encrypted) = {
                let e = &archive.entries()[index];
                (normalize_sep(&e.name), e.is_dir(), e.is_file(), e.encrypted)
            };
            if is_dir || !is_file || encrypted || !matches(&name) {
                continue;
            }
            let target = prepare_target(out, &name, false, true)?
                .ok_or("非法的条目路径")?;
            let mut file = File::create(&target).map_err(|e| e.to_string())?;
            if let Err(e) = archive.extract(index, &mut file) {
                drop(file);
                let _ = fs::remove_file(&target);
                return Err(format!("解压 RAR 条目失败（{}）：{}", name, e));
            }
        }
        return Ok(names.iter()
            .filter_map(|n| safe_target(out, n))
            .filter(|p| p != out && p.exists())
            .collect());
    }
    visit(path, matches, |name, src| {
        let target = prepare_target(out, name, false, true)?.ok_or("非法的条目路径")?;
        let mut dst = File::create(target).map_err(|e| e.to_string())?;
        io::copy(src, &mut dst).map_err(|e| e.to_string())?;
        Ok(true)
    })?;
    // 资源管理器需要按选择顺序接收顶层项目，不能把未选中的同级文件带出去。
    Ok(names.iter()
        .filter_map(|n| safe_target(out, n))
        .filter(|p| p != out && p.exists())
        .collect())
}

// 回调返回 false 时停止读取，文本预览只消费需要的前缀。
fn visit(
    path: &Path,
    matches: impl Fn(&str) -> bool,
    mut read: impl FnMut(&str, &mut dyn Read) -> Result<bool, String>,
) -> Result<(), String> {
    let fmt = detect_format(path);
    if fmt == "zip" {
        let mut zip = open_zip(path)?;
        for i in 0..zip.len() {
            let name = normalize_sep(zip.name_for_index(i).ok_or("无法读取条目名")?);
            if !matches(&name) {
                continue;
            }
            let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
            if !file.is_dir() && !read(&name, &mut file)? {
                break;
            }
        }
        return Ok(());
    }
    if fmt == "rar" {
        use rar_reader::{Archive, Limits};
        let mut archive = Archive::open_path(path, Limits::default())
            .map_err(|e| format!("无法读取 RAR：{}", e))?;
        let count = archive.entries().len();
        for index in 0..count {
            let (name, is_dir, is_file, encrypted) = {
                let e = &archive.entries()[index];
                (normalize_sep(&e.name), e.is_dir(), e.is_file(), e.encrypted)
            };
            if is_dir || !is_file || encrypted || !matches(&name) {
                continue;
            }
            let tmp = rar_temp_path();
            let outcome = (|| -> Result<bool, String> {
                let mut file = File::create(&tmp).map_err(|e| e.to_string())?;
                archive
                    .extract(index, &mut file)
                    .map_err(|e| format!("解压 RAR 条目失败（{}）：{}", name, e))?;
                drop(file);
                let mut file = File::open(&tmp).map_err(|e| e.to_string())?;
                read(&name, &mut file)
            })();
            let _ = fs::remove_file(&tmp);
            if !outcome? {
                break;
            }
        }
        return Ok(());
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    match fmt.as_str() {
        "7z" => {
            let len = file.metadata().map_err(|e| e.to_string())?.len();
            let archive = Archive::read(&mut file, len, &[]).map_err(|e| e.to_string())?;
            let mut blocks = HashSet::new();
            for (i, entry) in archive.files.iter().enumerate() {
                if entry.is_directory() {
                    continue;
                }
                let name = normalize_sep(entry.name());
                if !matches(&name) {
                    continue;
                }
                match archive.stream_map.file_folder_index[i] {
                    Some(block) => { blocks.insert(block); }
                    None if !read(&name, &mut io::empty())? => return Ok(()),
                    None => {}
                }
            }
            for i in 0..archive.folders.len() {
                if !blocks.contains(&i) {
                    continue;
                }
                let decoder = BlockDecoder::new(i, &archive, &[], &mut file);
                let more = decoder.for_each_entries(&mut |entry, src| {
                    let name = normalize_sep(entry.name());
                    if !entry.is_directory() && matches(&name) {
                        return read(&name, src).map_err(sevenz_rust::Error::other);
                    }
                    // 固实压缩块中必须读过前面的数据才能解出后面的文件。
                    io::copy(src, &mut io::sink())?;
                    Ok(true)
                }).map_err(|e| e.to_string())?;
                if !more {
                    break;
                }
            }
        }
        "tar" | "tar.gz" => {
            let stream: Box<dyn Read> = if fmt == "tar.gz" {
                Box::new(flate2::read::GzDecoder::new(file))
            } else {
                Box::new(BufReader::new(file))
            };
            let mut tar = tar::Archive::new(stream);
            for entry in tar.entries().map_err(|e| e.to_string())? {
                let mut entry = entry.map_err(|e| e.to_string())?;
                if !entry.header().entry_type().is_file() {
                    continue;
                }
                let name = normalize_sep(&entry.path().map_err(|e| e.to_string())?.to_string_lossy());
                if matches(&name) && !read(&name, &mut entry)? {
                    break;
                }
            }
        }
        "gz" => {
            let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
            if matches(name) {
                read(name, &mut flate2::read::GzDecoder::new(file))?;
            }
        }
        _ => return Err(format!("暂不支持的格式：{}", fmt)),
    }
    Ok(())
}
