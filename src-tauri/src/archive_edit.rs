//! 直接修改压缩包内容：追加文件/文件夹、移除条目。
//! 通过写临时文件再替换原文件，避免中途失败损坏原压缩包。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sevenz_rust::{Password, SevenZArchiveEntry, SevenZReader, SevenZWriter};

/// 读取时累计进度，用于压缩/打包过程上报已完成字节数
struct ProgressReader<R> {
    inner: R,
    progress: Arc<Mutex<crate::ProgressInfo>>,
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            if let Ok(mut p) = self.progress.lock() {
                p.done_bytes += n as u64;
            }
        }
        Ok(n)
    }
}

fn set_current(progress: &Arc<Mutex<crate::ProgressInfo>>, name: &str) {
    if let Ok(mut p) = progress.lock() {
        p.current = name.to_string();
    }
}

fn set_item(progress: &Arc<Mutex<crate::ProgressInfo>>, name: &str) {
    if let Ok(mut p) = progress.lock() {
        p.item = name.to_string();
    }
}

/// 原子占位输出文件名：create_new 成功即保留空文件，避免并发压缩抢到同一个名字。
fn reserve_output(parent: &Path, base: &str, ext: &str) -> Result<PathBuf, String> {
    let first = parent.join(format!("{}.{}", base, ext));
    let mut candidates = vec![first];
    for i in 2..10000 {
        candidates.push(parent.join(format!("{} ({}).{}", base, i, ext)));
    }
    candidates.push(parent.join(format!("{}-{}.{}", base, std::process::id(), ext)));
    for p in candidates {
        match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("无法创建压缩包 {}：{}", p.display(), e)),
        }
    }
    Err(format!("无法为 {} 生成不重复的压缩包名", base))
}

fn compress_adds(
    adds: &[AddEntry],
    dst: &Path,
    ext: &str,
    progress: &Arc<Mutex<crate::ProgressInfo>>,
) -> Result<(), String> {
    if ext == "zip" {
        compress_zip(adds, dst, progress)
    } else {
        compress_7z(adds, dst, progress)
    }
}

struct SourcePlan {
    adds: Vec<AddEntry>,
    parent: PathBuf,
    base: String,
    display_name: String,
}

fn plan_source(src: &Path) -> Result<SourcePlan, String> {
    let meta = fs::metadata(src).map_err(|e| format!("无法读取 {}：{}", src.display(), e))?;
    let name = src
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("非法文件名：{}", src.display()))?
        .to_string();
    let parent = src
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // 文件夹：foo/ -> foo.zip；文件：foo.txt -> foo.zip（去掉扩展名）
    let base = if meta.is_dir() {
        name.clone()
    } else {
        src.file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&name)
            .to_string()
    };
    // 压缩包内的顶层条目名：保留源文件/文件夹的真实名字
    let mut adds: Vec<AddEntry> = Vec::new();
    collect_path(src, &name, &mut adds)?;
    if adds.is_empty() {
        return Err("没有可压缩的内容".into());
    }
    Ok(SourcePlan {
        adds,
        parent,
        base,
        display_name: name,
    })
}

fn unique_top_name(name: &str, is_dir: bool, used: &mut HashSet<String>) -> String {
    let mut candidate = name.to_string();
    let mut n = 2;
    loop {
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
        candidate = if is_dir {
            format!("{} ({})", name, n)
        } else {
            let path = Path::new(name);
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
            match path.extension().and_then(|s| s.to_str()) {
                Some(ext) => format!("{} ({}).{}", stem, n, ext),
                None => format!("{} ({})", name, n),
            }
        };
        n += 1;
    }
}

fn batch_error(failed: &[(String, String)], total_inputs: usize) -> String {
    if total_inputs <= 1 {
        return failed
            .first()
            .map(|(_, e)| e.clone())
            .unwrap_or_else(|| "压缩失败".into());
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

fn total_bytes(adds: &[AddEntry]) -> u64 {
    adds.iter()
        .filter(|a| !a.is_dir)
        .map(|a| a.size)
        .fold(0u64, |sum, n| sum.saturating_add(n))
}

/// 把外部文件或文件夹压缩成 zip / 7z。
/// `together=true`：所有源合并进一个压缩包（单源行为与旧版一致）。
/// `together=false`：每个源各自生成一个压缩包。
/// 输出到源所在目录（同名，已存在则加序号），返回实际生成的压缩包路径。
pub fn compress_many(
    sources: &[PathBuf],
    format: &str,
    together: bool,
    progress: &Arc<Mutex<crate::ProgressInfo>>,
) -> Result<Vec<PathBuf>, String> {
    let ext = match format {
        "zip" => "zip",
        "7z" => "7z",
        other => return Err(format!("不支持的压缩格式：{}", other)),
    };
    if sources.is_empty() {
        return Err("没有要压缩的文件或文件夹".into());
    }

    let mut plans: Vec<SourcePlan> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for src in sources {
        let display = src
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| src.to_string_lossy().to_string());
        match plan_source(src) {
            Ok(p) => plans.push(p),
            Err(e) => failed.push((display, e)),
        }
    }

    if together {
        if let Some((name, err)) = failed.first() {
            return Err(if sources.len() > 1 {
                format!("{}：{}", name, err)
            } else {
                err.clone()
            });
        }
        let (parent, base) = if plans.len() == 1 {
            (plans[0].parent.clone(), plans[0].base.clone())
        } else {
            let parent = plans[0].parent.clone();
            let base = parent
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "DuckDuck压缩包".to_string());
            (parent, base)
        };
        // 多选同名文件/文件夹（来自不同目录）合并时自动改名，避免包内重名
        let mut used = HashSet::new();
        let mut adds: Vec<AddEntry> = Vec::new();
        for mut plan in plans {
            if plan.adds.is_empty() {
                continue;
            }
            let is_dir = plan.adds[0].is_dir;
            let new_top = unique_top_name(&plan.display_name, is_dir, &mut used);
            if new_top != plan.display_name {
                for a in &mut plan.adds {
                    if let Some(suffix) = a.name.strip_prefix(&plan.display_name) {
                        if suffix.is_empty() || suffix.starts_with('/') {
                            a.name = format!("{}{}", new_top, suffix);
                        }
                    }
                }
            }
            adds.extend(plan.adds);
        }
        if adds.is_empty() {
            return Err("没有可压缩的内容".into());
        }
        {
            let mut g = progress.lock().map_err(|e| e.to_string())?;
            g.total_bytes = total_bytes(&adds);
            g.done_bytes = 0;
            g.total_items = 1;
            g.done_items = 0;
            g.item = format!("{}.{}", base, ext);
        }
        let dst = reserve_output(&parent, &base, ext)?;
        if let Err(e) = compress_adds(&adds, &dst, ext, progress) {
            let _ = fs::remove_file(&dst);
            return Err(e);
        }
        if let Ok(mut g) = progress.lock() {
            g.done_items = 1;
            g.target = dst.to_string_lossy().to_string();
        }
        return Ok(vec![dst]);
    }

    if plans.is_empty() {
        return Err(batch_error(&failed, sources.len()));
    }
    let total: u64 = plans.iter().map(|p| total_bytes(&p.adds)).sum();
    {
        let mut g = progress.lock().map_err(|e| e.to_string())?;
        g.total_bytes = total;
        g.done_bytes = 0;
        g.total_items = sources.len() as u32;
        g.done_items = failed.len() as u32;
    }
    let mut outputs: Vec<PathBuf> = Vec::new();
    for plan in plans {
        set_item(progress, &plan.display_name);
        let dst = match reserve_output(&plan.parent, &plan.base, ext) {
            Ok(p) => p,
            Err(e) => {
                failed.push((plan.display_name.clone(), e));
                if let Ok(mut g) = progress.lock() {
                    g.done_items += 1;
                }
                continue;
            }
        };
        let res = compress_adds(&plan.adds, &dst, ext, progress);
        if let Err(e) = res {
            let _ = fs::remove_file(&dst);
            failed.push((plan.display_name.clone(), e));
        } else {
            outputs.push(dst);
        }
        if let Ok(mut g) = progress.lock() {
            g.done_items += 1;
        }
    }
    if !failed.is_empty() {
        return Err(batch_error(&failed, sources.len()));
    }
    if outputs.len() == 1 {
        if let Ok(mut g) = progress.lock() {
            g.target = outputs[0].to_string_lossy().to_string();
        }
    }
    Ok(outputs)
}

/// 单源压缩（保留原有接口）
#[cfg(test)]
pub fn compress_run(
    src: &Path,
    format: &str,
    progress: &Arc<Mutex<crate::ProgressInfo>>,
) -> Result<PathBuf, String> {
    let mut out = compress_many(&[src.to_path_buf()], format, true, progress)?;
    out.pop().ok_or_else(|| "压缩未生成文件".into())
}

fn compress_zip(
    adds: &[AddEntry],
    dst: &Path,
    progress: &Arc<Mutex<crate::ProgressInfo>>,
) -> Result<(), String> {
    use zip::write::SimpleFileOptions;

    let file = File::create(dst).map_err(|e| format!("无法创建压缩包：{}", e))?;
    let mut w = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for a in adds {
        let name = norm(&a.name);
        set_current(progress, &name);
        if a.is_dir {
            w.add_directory(format!("{}/", name.trim_end_matches('/')), opts)
                .map_err(|e| format!("写入 zip 失败：{}", e))?;
        } else {
            w.start_file(name, opts)
                .map_err(|e| format!("写入 zip 失败：{}", e))?;
            let f = File::open(&a.path)
                .map_err(|e| format!("无法打开文件 {}：{}", a.path.display(), e))?;
            let mut r = ProgressReader {
                inner: f,
                progress: progress.clone(),
            };
            std::io::copy(&mut r, &mut w).map_err(|e| format!("写入 zip 失败：{}", e))?;
        }
    }
    w.finish().map_err(|e| format!("完成 zip 失败：{}", e))?;
    Ok(())
}

fn compress_7z(
    adds: &[AddEntry],
    dst: &Path,
    progress: &Arc<Mutex<crate::ProgressInfo>>,
) -> Result<(), String> {
    let mut w = SevenZWriter::create(dst).map_err(|e| format!("无法创建 7z：{}", e))?;
    for a in adds {
        let name = norm(&a.name);
        set_current(progress, &name);
        let entry = SevenZArchiveEntry::from_path(&a.path, name.trim_end_matches('/').to_string());
        if a.is_dir {
            w.push_archive_entry(entry, None::<ProgressReader<File>>)
                .map_err(|e| format!("写入 7z 失败：{}", e))?;
        } else {
            let f = File::open(&a.path)
                .map_err(|e| format!("无法打开文件 {}：{}", a.path.display(), e))?;
            let r = ProgressReader {
                inner: f,
                progress: progress.clone(),
            };
            w.push_archive_entry(entry, Some(r))
                .map_err(|e| format!("写入 7z 失败：{}", e))?;
        }
    }
    w.finish().map_err(|e| format!("完成 7z 失败：{}", e))?;
    Ok(())
}

pub struct AddEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    size: u64,
}

fn norm(name: &str) -> String {
    name.replace('\\', "/")
}

fn is_removed(name: &str, removes: &[String]) -> bool {
    let n = norm(name);
    let n = n.trim_end_matches('/').to_lowercase();
    for r in removes {
        let r = r.trim_end_matches('/').to_lowercase();
        if r.is_empty() {
            continue;
        }
        if n == r || n.starts_with(&format!("{}/", r)) {
            return true;
        }
    }
    false
}

fn collect_path(src: &Path, entry_name: &str, out: &mut Vec<AddEntry>) -> Result<(), String> {
    let meta = fs::metadata(src).map_err(|e| format!("无法读取 {}：{}", src.display(), e))?;
    if meta.is_dir() {
        out.push(AddEntry {
            name: entry_name.to_string(),
            path: src.to_path_buf(),
            is_dir: true,
            size: 0,
        });
        let mut children: Vec<_> = fs::read_dir(src)
            .map_err(|e| format!("无法读取目录 {}：{}", src.display(), e))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let child_name = match child.file_name().to_str() {
                Some(s) => s.to_string(),
                None => continue,
            };
            let sub = format!("{}/{}", entry_name.trim_end_matches('/'), child_name);
            collect_path(&child.path(), &sub, out)?;
        }
    } else {
        out.push(AddEntry {
            name: entry_name.to_string(),
            path: src.to_path_buf(),
            is_dir: false,
            size: meta.len(),
        });
    }
    Ok(())
}

/// 把外部文件/文件夹加入压缩包的 dir 目录下
pub fn add_to_archive(path: &Path, dir: &str, sources: &[PathBuf]) -> Result<(), String> {
    let dir = norm(dir).trim_matches('/').to_string();
    let mut adds: Vec<AddEntry> = Vec::new();
    for src in sources {
        if !src.exists() {
            return Err(format!("文件不存在：{}", src.display()));
        }
        let base = src
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("非法文件名：{}", src.display()))?
            .to_string();
        let entry_name = if dir.is_empty() {
            base
        } else {
            format!("{}/{}", dir, base)
        };
        collect_path(src, &entry_name, &mut adds)?;
    }
    if adds.is_empty() {
        return Err("没有可添加的文件".into());
    }
    rewrite(path, &[], &adds)
}

/// 从压缩包移除指定条目（文件夹会连同内部内容一起移除）
pub fn remove_from_archive(path: &Path, names: &[String]) -> Result<(), String> {
    let removes: Vec<String> = names
        .iter()
        .map(|n| norm(n).trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if removes.is_empty() {
        return Err("没有选中要移除的项目".into());
    }
    rewrite(path, &removes, &[])
}

fn rewrite(path: &Path, removes: &[String], adds: &[AddEntry]) -> Result<(), String> {
    let fmt = crate::detect_format(path);
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let tmp = path.with_file_name(format!("{}.ddtmp", filename));
    let _ = fs::remove_file(&tmp);

    let res = match fmt.as_str() {
        "zip" => rewrite_zip(path, &tmp, removes, adds),
        "tar" => rewrite_tar(path, &tmp, false, removes, adds),
        "tar.gz" => rewrite_tar(path, &tmp, true, removes, adds),
        "7z" => rewrite_7z(path, &tmp, removes, adds),
        other => Err(format!(
            "当前格式（{}）暂不支持修改，仅支持 zip / 7z / tar / tar.gz",
            other
        )),
    };
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("无法替换原压缩包：{}", e));
    }
    Ok(())
}

fn rewrite_zip(
    src_path: &Path,
    dst_path: &Path,
    removes: &[String],
    adds: &[AddEntry],
) -> Result<(), String> {
    use zip::write::SimpleFileOptions;

    // 复用带 64 KiB 缓冲的顺序读取器，重写大量小条目时减少 seek/系统调用
    let mut src = crate::entry_reader::open_zip(src_path)?;
    let dst_file = File::create(dst_path).map_err(|e| format!("无法创建临时文件：{}", e))?;
    let mut dst = zip::ZipWriter::new(dst_file);
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let add_lower: HashSet<String> = adds
        .iter()
        .map(|a| a.name.trim_end_matches('/').to_lowercase())
        .collect();

    for i in 0..src.len() {
        let f = src.by_index(i).map_err(|e| format!("读取条目失败：{}", e))?;
        let name = norm(f.name());
        let n = name.trim_end_matches('/').to_lowercase();
        if is_removed(&name, removes) || add_lower.contains(&n) {
            continue;
        }
        dst.raw_copy_file(f)
            .map_err(|e| format!("写入 zip 失败：{}", e))?;
    }

    let mut seen = HashSet::new();
    for a in adds {
        let key = a.name.trim_end_matches('/').to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if a.is_dir {
            dst.add_directory(format!("{}/", a.name.trim_end_matches('/')), opts)
                .map_err(|e| format!("写入 zip 失败：{}", e))?;
        } else {
            dst.start_file(a.name.clone(), opts)
                .map_err(|e| format!("写入 zip 失败：{}", e))?;
            let mut f = File::open(&a.path)
                .map_err(|e| format!("无法打开文件 {}：{}", a.path.display(), e))?;
            std::io::copy(&mut f, &mut dst).map_err(|e| format!("写入 zip 失败：{}", e))?;
        }
    }
    dst.finish().map_err(|e| format!("完成 zip 失败：{}", e))?;
    Ok(())
}

fn rewrite_tar(
    src_path: &Path,
    dst_path: &Path,
    gz: bool,
    removes: &[String],
    adds: &[AddEntry],
) -> Result<(), String> {
    let src_file = File::open(src_path).map_err(|e| format!("无法打开压缩包：{}", e))?;
    let dst_file = File::create(dst_path).map_err(|e| format!("无法创建临时文件：{}", e))?;
    if gz {
        let dec = flate2::read::GzDecoder::new(src_file);
        let enc = flate2::write::GzEncoder::new(dst_file, flate2::Compression::default());
        let enc = rebuild_tar(dec, enc, removes, adds)?;
        enc.finish().map_err(|e| format!("完成 gzip 失败：{}", e))?;
    } else {
        rebuild_tar(src_file, dst_file, removes, adds)?;
    }
    Ok(())
}

fn rebuild_tar<R: Read, W: Write>(
    src: R,
    dst: W,
    removes: &[String],
    adds: &[AddEntry],
) -> Result<W, String> {
    let mut ar = tar::Archive::new(src);
    let mut builder = tar::Builder::new(dst);
    let add_lower: HashSet<String> = adds
        .iter()
        .map(|a| a.name.trim_end_matches('/').to_lowercase())
        .collect();

    for entry in ar.entries().map_err(|e| format!("无法读取 tar：{}", e))? {
        let mut entry = entry.map_err(|e| format!("无法读取 tar：{}", e))?;
        let path = entry
            .path()
            .map_err(|e| format!("无法读取 tar 条目：{}", e))?
            .into_owned();
        let name = norm(&path.to_string_lossy());
        let n = name.trim_end_matches('/').to_lowercase();
        if is_removed(&name, removes) || add_lower.contains(&n) {
            continue;
        }
        let mut header = entry.header().clone();
        builder
            .append_data(&mut header, &path, &mut entry)
            .map_err(|e| format!("写入 tar 失败：{}", e))?;
    }

    let mut seen = HashSet::new();
    for a in adds {
        let key = a.name.trim_end_matches('/').to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        builder
            .append_path_with_name(&a.path, a.name.trim_end_matches('/'))
            .map_err(|e| format!("写入 tar 失败：{}", e))?;
    }
    builder
        .into_inner()
        .map_err(|e| format!("完成 tar 失败：{}", e))
}

fn rewrite_7z(
    src_path: &Path,
    dst_path: &Path,
    removes: &[String],
    adds: &[AddEntry],
) -> Result<(), String> {
    let mut reader =
        SevenZReader::open(src_path, Password::empty()).map_err(|e| format!("无法读取 7z：{}", e))?;
    let mut writer =
        SevenZWriter::create(dst_path).map_err(|e| format!("无法创建 7z：{}", e))?;
    let add_lower: HashSet<String> = adds
        .iter()
        .map(|a| a.name.trim_end_matches('/').to_lowercase())
        .collect();

    reader
        .for_each_entries(|entry, content| {
            let name = norm(entry.name());
            let n = name.trim_end_matches('/').to_lowercase();
            if is_removed(&name, removes) || add_lower.contains(&n) {
                return Ok(true);
            }
            let e = entry.clone();
            writer
                .push_archive_entry(e, Some(content))
                .map(|_| true)
        })
        .map_err(|e| format!("写入 7z 失败：{}", e))?;

    let mut seen = HashSet::new();
    for a in adds {
        let key = a.name.trim_end_matches('/').to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let entry = SevenZArchiveEntry::from_path(&a.path, a.name.trim_end_matches('/').to_string());
        if a.is_dir {
            writer
                .push_archive_entry(entry, None::<File>)
                .map_err(|e| format!("写入 7z 失败：{}", e))?;
        } else {
            let f = File::open(&a.path)
                .map_err(|e| format!("无法打开文件 {}：{}", a.path.display(), e))?;
            writer
                .push_archive_entry(entry, Some(f))
                .map_err(|e| format!("写入 7z 失败：{}", e))?;
        }
    }
    writer.finish().map_err(|e| format!("完成 7z 失败：{}", e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::ZipArchive;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use zip::write::SimpleFileOptions;
        let f = File::create(path).unwrap();
        let mut w = zip::ZipWriter::new(f);
        for (name, data) in entries {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    fn read_zip(path: &Path) -> Vec<(String, Vec<u8>)> {
        let f = File::open(path).unwrap();
        let mut a = ZipArchive::new(f).unwrap();
        let mut res = Vec::new();
        for i in 0..a.len() {
            let mut f = a.by_index(i).unwrap();
            let name = f.name().to_string();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            res.push((name, data));
        }
        res
    }

    #[test]
    fn add_and_remove_zip() {
        let work = std::env::temp_dir().join("dd_edit_test");
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let zip_path = work.join("t.zip");
        make_zip(&zip_path, &[("a.txt", b"aaa"), ("dir/b.txt", b"bbb")]);

        let src = work.join("new.txt");
        fs::write(&src, b"new content").unwrap();
        add_to_archive(&zip_path, "dir", &[src.clone()]).unwrap();

        let entries = read_zip(&zip_path);
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        assert!(names.iter().any(|n| n == "a.txt"));
        assert!(names.iter().any(|n| n == "dir/b.txt"));
        assert!(names.iter().any(|n| n == "dir/new.txt"));
        let added = entries.iter().find(|(n, _)| n == "dir/new.txt").unwrap();
        assert_eq!(added.1, b"new content");

        remove_from_archive(&zip_path, &["dir".to_string()]).unwrap();
        let entries = read_zip(&zip_path);
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(names, vec!["a.txt".to_string()]);
    }

    #[test]
    fn compress_folder_to_zip_and_7z() {
        let work = std::env::temp_dir().join("dd_compress_test");
        let _ = fs::remove_dir_all(&work);
        let root = work.join("proj");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"hello duck").unwrap();
        fs::write(root.join("sub").join("b.txt"), b"nested").unwrap();

        let progress = Arc::new(Mutex::new(crate::ProgressInfo::default()));
        let out = compress_run(&root, "zip", &progress).unwrap();
        assert_eq!(out.file_name().unwrap().to_string_lossy(), "proj.zip");
        let entries = read_zip(&out);
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        assert!(names.iter().any(|n| n == "proj/a.txt"));
        assert!(names.iter().any(|n| n == "proj/sub/b.txt"));
        let a = entries.iter().find(|(n, _)| n == "proj/a.txt").unwrap();
        assert_eq!(a.1, b"hello duck");
        {
            let p = progress.lock().unwrap();
            assert!(p.total_bytes > 0);
            assert_eq!(p.done_bytes, p.total_bytes);
        }

        // 同目录再次压缩不会覆盖已有压缩包
        let out2 = compress_run(&root, "zip", &progress).unwrap();
        assert_eq!(out2.file_name().unwrap().to_string_lossy(), "proj (2).zip");

        // 单个文件：foo.txt -> foo.zip，包内保留原文件名
        let single = work.join("foo.txt");
        fs::write(&single, b"single").unwrap();
        let out_single = compress_run(&single, "zip", &progress).unwrap();
        assert_eq!(out_single.file_name().unwrap().to_string_lossy(), "foo.zip");
        let entries = read_zip(&out_single);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "foo.txt");
        assert_eq!(entries[0].1, b"single");

        // 7z 压缩
        let out7 = compress_run(&root, "7z", &progress).unwrap();
        assert_eq!(out7.file_name().unwrap().to_string_lossy(), "proj.7z");
        let mut reader = SevenZReader::open(&out7, Password::empty()).unwrap();
        let mut seven_names: Vec<String> = Vec::new();
        reader
            .for_each_entries(|entry, _| {
                seven_names.push(entry.name().to_string());
                Ok(true)
            })
            .unwrap();
        assert!(seven_names.iter().any(|n| n == "proj/a.txt"));
        assert!(seven_names.iter().any(|n| n == "proj/sub/b.txt"));
    }

    #[test]
    fn compress_many_together_and_separately() {
        let work = std::env::temp_dir().join("dd_compress_batch_test");
        let _ = fs::remove_dir_all(&work);
        let alpha = work.join("alpha");
        let beta = work.join("beta");
        fs::create_dir_all(alpha.join("sub")).unwrap();
        fs::create_dir_all(&beta).unwrap();
        fs::write(alpha.join("a.txt"), b"aaa").unwrap();
        fs::write(alpha.join("sub/c.txt"), b"ccc").unwrap();
        fs::write(beta.join("b.txt"), b"bbb").unwrap();

        let progress = Arc::new(Mutex::new(crate::ProgressInfo::default()));

        // 合并压缩：所有文件夹进入同一个压缩包，包名取公共父目录名
        let together = compress_many(&[alpha.clone(), beta.clone()], "zip", true, &progress).unwrap();
        assert_eq!(together.len(), 1);
        assert_eq!(
            together[0].file_name().unwrap().to_string_lossy(),
            "dd_compress_batch_test.zip"
        );
        let entries = read_zip(&together[0]);
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        assert!(names.iter().any(|n| n == "alpha/a.txt"));
        assert!(names.iter().any(|n| n == "alpha/sub/c.txt"));
        assert!(names.iter().any(|n| n == "beta/b.txt"));
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.total_items, 1);
            assert_eq!(p.done_items, 1);
            assert_eq!(p.done_bytes, p.total_bytes);
        }

        // 分别压缩：每个文件夹各自一个压缩包，放在各自目录
        let separate =
            compress_many(&[alpha.clone(), beta.clone()], "zip", false, &progress).unwrap();
        let sep_names: Vec<String> = separate
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(sep_names, vec!["alpha.zip".to_string(), "beta.zip".to_string()]);
        let alpha_entries = read_zip(&separate[0]);
        let alpha_names: Vec<String> = alpha_entries.iter().map(|(n, _)| n.clone()).collect();
        assert!(alpha_names.iter().any(|n| n == "alpha/a.txt"));
        assert!(!alpha_names.iter().any(|n| n.starts_with("beta/")));
        let alpha_file = alpha_entries
            .iter()
            .find(|(n, _)| n == "alpha/a.txt")
            .unwrap();
        assert_eq!(alpha_file.1, b"aaa");
        {
            let p = progress.lock().unwrap();
            assert_eq!(p.total_items, 2);
            assert_eq!(p.done_items, 2);
            assert_eq!(p.done_bytes, p.total_bytes);
        }

        // 分别压缩 7z 也应正常写出（验证占位文件名可被覆盖写入）
        let sep7 = compress_many(&[beta.clone()], "7z", false, &progress).unwrap();
        assert_eq!(sep7[0].file_name().unwrap().to_string_lossy(), "beta.7z");
        let mut reader = SevenZReader::open(&sep7[0], Password::empty()).unwrap();
        let mut seven_names: Vec<String> = Vec::new();
        reader
            .for_each_entries(|entry, _| {
                seven_names.push(entry.name().to_string());
                Ok(true)
            })
            .unwrap();
        assert!(seven_names.iter().any(|n| n == "beta/b.txt"));

        // 不同目录的同名文件合并压缩时自动去重，避免包内重名
        let d1 = work.join("d1");
        let d2 = work.join("d2");
        fs::create_dir_all(&d1).unwrap();
        fs::create_dir_all(&d2).unwrap();
        fs::write(d1.join("same.txt"), b"one").unwrap();
        fs::write(d2.join("same.txt"), b"two").unwrap();
        let dup = compress_many(
            &[d1.join("same.txt"), d2.join("same.txt")],
            "zip",
            true,
            &progress,
        )
        .unwrap();
        assert_eq!(
            dup[0].file_name().unwrap().to_string_lossy(),
            "d1.zip"
        );
        let dup_entries = read_zip(&dup[0]);
        let dup_names: Vec<String> = dup_entries.iter().map(|(n, _)| n.clone()).collect();
        assert!(dup_names.contains(&"same.txt".to_string()));
        assert!(dup_names.contains(&"same (2).txt".to_string()));
        let _ = fs::remove_dir_all(&work);
    }
}
