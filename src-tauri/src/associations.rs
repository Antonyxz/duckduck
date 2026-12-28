//! 把 DuckDuck 注册为压缩包（zip / 7z / rar / tar / gz / tgz）的候选与默认打开应用。
//! Windows 10/11 不允许安装程序静默改写 UserChoice，因此流程是：
//! 1. 注册 ProgID、OpenWithProgids 和 RegisteredApplications/Capabilities；
//! 2. 尝试调用官方 IApplicationAssociationRegistration 设为默认，无 UserChoice 时写入扩展名默认值兜底；
//! 3. 仍未能生效时（已有 UserChoice），打开系统「默认应用」确认界面让用户一键确认。

pub const APP_REG_NAME: &str = "DuckDuck";
const EXTS: [&str; 6] = [".zip", ".7z", ".rar", ".tar", ".gz", ".tgz"];

fn progid(ext: &str) -> String {
    format!("{}{}", APP_REG_NAME, ext)
}

fn type_name(ext: &str) -> &'static str {
    match ext {
        ".zip" => "DuckDuck ZIP 压缩包",
        ".7z" => "DuckDuck 7z 压缩包",
        ".rar" => "DuckDuck RAR 压缩包",
        ".tar" => "DuckDuck TAR 归档",
        ".gz" => "DuckDuck GZip 压缩文件",
        _ => "DuckDuck TAR.GZ 压缩包",
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn register_associations() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_WRITE, REG_NONE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn create_key(path: &str) -> Result<HKEY, String> {
        let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
        let mut cur = HKEY_CURRENT_USER;
        for (i, part) in parts.iter().enumerate() {
            let w = wide(part);
            let mut next = HKEY::default();
            let err = unsafe {
                RegCreateKeyExW(
                    cur,
                    PCWSTR(w.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut next,
                    None,
                )
            };
            if i > 0 {
                unsafe {
                    let _ = RegCloseKey(cur);
                }
            }
            if err.0 != 0 {
                return Err(format!("注册表创建失败（{}）：{}", path, err.0));
            }
            cur = next;
        }
        Ok(cur)
    }

    fn set_value(key: HKEY, name: &str, value: &str) -> Result<(), String> {
        let wname = wide(name);
        let data = wide(value);
        let bytes =
            unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
        let name_ptr = if name.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(wname.as_ptr())
        };
        let err = unsafe { RegSetValueExW(key, name_ptr, None, REG_SZ, Some(bytes)) };
        if err.0 != 0 {
            return Err(format!("注册表写入失败（{}）：{}", name, err.0));
        }
        Ok(())
    }

    /// OpenWithProgids 的值按惯例为空 REG_NONE
    fn set_none_value(key: HKEY, name: &str) -> Result<(), String> {
        let wname = wide(name);
        let err = unsafe {
            RegSetValueExW(key, PCWSTR(wname.as_ptr()), None, REG_NONE, None)
        };
        if err.0 != 0 {
            return Err(format!("注册表写入失败（{}）：{}", name, err.0));
        }
        Ok(())
    }

    fn delete_key(path: &str) {
        let w = wide(path);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }
    }

    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径：{}", e))?;
    let exe_str = exe.to_string_lossy().to_string();
    let icon = format!("\"{}\",0", exe_str);
    let open_cmd = format!("\"{}\" \"%1\"", exe_str);

    // 应用能力注册：让 Windows「默认应用」和「打开方式」识别 DuckDuck
    delete_key("Software\\DuckDuck\\Capabilities");
    let cap = create_key("Software\\DuckDuck\\Capabilities")?;
    let common = (|| -> Result<(), String> {
        set_value(cap, "ApplicationName", "DuckDuck")?;
        set_value(cap, "ApplicationDescription", "DuckDuck 压缩包管理与解压工具")?;
        set_value(cap, "ApplicationIcon", &icon)
    })();
    unsafe {
        let _ = RegCloseKey(cap);
    }
    common?;
    let file_assoc = create_key("Software\\DuckDuck\\Capabilities\\FileAssociations")?;
    let reg_apps = create_key("Software\\RegisteredApplications")?;
    let res = (|| -> Result<(), String> {
        set_value(reg_apps, APP_REG_NAME, "Software\\DuckDuck\\Capabilities")?;
        for ext in EXTS {
            set_value(file_assoc, ext, &progid(ext))?;
        }
        Ok(())
    })();
    unsafe {
        let _ = RegCloseKey(file_assoc);
        let _ = RegCloseKey(reg_apps);
    }
    res?;

    for ext in EXTS {
        let id = progid(ext);
        let base = format!("Software\\Classes\\{}", id);
        delete_key(&base);

        // ProgID：默认使用 DuckDuck 打开该压缩包
        let key = create_key(&base)?;
        let res = (|| -> Result<(), String> {
            set_value(key, "", type_name(ext))?;
            set_value(key, "DefaultIcon", &icon)
        })();
        unsafe {
            let _ = RegCloseKey(key);
        }
        res?;
        let open = create_key(&format!("{}\\shell\\open", base))?;
        let res = set_value(open, "", "使用 DuckDuck 打开");
        unsafe {
            let _ = RegCloseKey(open);
        }
        res?;
        let cmd = create_key(&format!("{}\\shell\\open\\command", base))?;
        let res = set_value(cmd, "", &open_cmd);
        unsafe {
            let _ = RegCloseKey(cmd);
        }
        res?;

        // 加入「打开方式」候选
        let owp = create_key(&format!("Software\\Classes\\{}\\OpenWithProgids", ext))?;
        let res = set_none_value(owp, &id);
        unsafe {
            let _ = RegCloseKey(owp);
        }
        res?;
        let ext_owp = create_key(&format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{}\\OpenWithProgids",
            ext
        ))?;
        let res = set_none_value(ext_owp, &id);
        unsafe {
            let _ = RegCloseKey(ext_owp);
        }
        res?;
    }
    notify_assoc_changed();
    Ok(())
}

#[cfg(windows)]
fn get_reg_string(subkey: &str, name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let wpath = wide(subkey);
    let wname = wide(name);
    let name_ptr = if name.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(wname.as_ptr())
    };
    let mut size = 0u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wpath.as_ptr()),
            name_ptr,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if err.0 != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wpath.as_ptr()),
            name_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if err.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

#[cfg(windows)]
fn delete_reg_value(key_path: &str, value_name: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    };

    let wpath = wide(key_path);
    let mut key = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wpath.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if err.0 != 0 {
        return;
    }
    let wname = wide(value_name);
    let name_ptr = if value_name.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(wname.as_ptr())
    };
    unsafe {
        let _ = RegDeleteValueW(key, name_ptr);
        let _ = RegCloseKey(key);
    }
}

#[cfg(windows)]
fn has_user_choice(ext: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };

    let path = format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{}\\UserChoice",
        ext
    );
    let wpath = wide(&path);
    let mut key = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wpath.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if err.0 != 0 {
        return false;
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    true
}

#[cfg(windows)]
fn set_ext_fallback(ext: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    let path = wide(&format!("Software\\Classes\\{}", ext));
    let mut key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if err.0 != 0 {
        return;
    }
    let data = wide(&progid(ext));
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR::null(), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(key);
    }
}

#[cfg(windows)]
unsafe fn launch_association_ui() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        ApplicationAssociationRegistrationUI, IApplicationAssociationRegistrationUI,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let should_uninit = hr.is_ok();

    let app = wide(APP_REG_NAME);
    let mut launched = false;
    // 优先使用系统官方的“为程序设置关联”界面
    if let Ok(ui) = CoCreateInstance::<_, IApplicationAssociationRegistrationUI>(
        &ApplicationAssociationRegistrationUI,
        None,
        CLSCTX_INPROC_SERVER,
    ) {
        if ui
            .LaunchAdvancedAssociationUI(PCWSTR(app.as_ptr()))
            .is_ok()
        {
            launched = true;
        }
    }
    if !launched {
        // 回退到 Windows 11 的默认应用设置页（按应用筛选）
        let uri = wide("ms-settings:defaultapps?registeredAppUser=DuckDuck");
        let _ = windows::Win32::UI::Shell::ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(uri.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
    if should_uninit {
        CoUninitialize();
    }
}

#[cfg(windows)]
fn effective_progid(ext: &str) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NONE, ASSOCSTR_PROGID};

    for query in [ext.to_string(), format!("file{}", ext)] {
        let wq = wide(&query);
        let mut len = 0u32;
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_PROGID,
                PCWSTR(wq.as_ptr()),
                PCWSTR::null(),
                None,
                &mut len,
            )
        };
        if hr.0 < 0 || len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len as usize];
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_PROGID,
                PCWSTR(wq.as_ptr()),
                PCWSTR::null(),
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        if hr.0 < 0 {
            continue;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if end > 0 {
            return Some(String::from_utf16_lossy(&buf[..end]));
        }
    }
    None
}

/// 通知资源管理器文件关联/图标已变化，立即刷新图标缓存与右键菜单
#[cfg(windows)]
pub fn notify_assoc_changed() {
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST};
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED,
            SHCNF_IDLIST | SHCNF_FLUSH,
            None,
            None,
        );
    }
}

#[cfg(not(windows))]
pub fn notify_assoc_changed() {}

/// 某扩展名当前的实际默认处理程序是否已经是 DuckDuck
#[cfg(windows)]
fn is_default_handler(ext: &str) -> bool {
    let id = progid(ext);
    if let Some(cur) = effective_progid(ext) {
        if cur.eq_ignore_ascii_case(&id) {
            return true;
        }
        // 系统已解析到别的程序：明确不是 DuckDuck
        if !has_user_choice(ext) {
            return false;
        }
    }
    if has_user_choice(ext) {
        let path = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{}\\UserChoice",
            ext
        );
        return get_reg_string(&path, "ProgId")
            .map(|p| p.starts_with("DuckDuck."))
            .unwrap_or(false);
    }
    get_reg_string(&format!("Software\\Classes\\{}", ext), "").as_deref() == Some(id.as_str())
}

/// 注册为候选应用并尝试把 DuckDuck 设为压缩包默认应用。
/// 没有 UserChoice 的格式直接写入扩展名默认 ProgID；已有 UserChoice（Windows 10/11
/// 受保护，不能静默改写）的格式留给 `open_ui` 打开系统界面由用户确认。
#[cfg(windows)]
pub fn register_and_set_defaults(open_ui: bool) -> Result<bool, String> {
    register_associations()?;
    for ext in EXTS {
        if !has_user_choice(ext) {
            set_ext_fallback(ext);
        }
    }
    let all_default = EXTS.iter().all(|ext| is_default_handler(ext));
    if !all_default && open_ui {
        unsafe {
            launch_association_ui();
        }
    }
    notify_assoc_changed();
    Ok(all_default)
}

#[cfg(windows)]
pub fn unregister_associations() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

    fn delete_key(path: &str) {
        let w = wide(path);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }
    }

    for ext in EXTS {
        let id = progid(ext);
        // 在删除 ProgID/默认值前，用系统解析结果判断当前默认程序是否还指向 DuckDuck
        let effective_ours = effective_progid(ext)
            .map(|p| p.eq_ignore_ascii_case(&id))
            .unwrap_or(false);

        // 只清理还是我们写入的扩展名默认值，不动用户后来改成的其他默认应用
        let class_key = format!("Software\\Classes\\{}", ext);
        if get_reg_string(&class_key, "").as_deref() == Some(id.as_str()) {
            delete_reg_value(&class_key, "");
        }
        delete_reg_value(&format!("{}\\OpenWithProgids", class_key), &id);
        delete_reg_value(
            &format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{}\\OpenWithProgids",
                ext
            ),
            &id,
        );
        // UserChoice 可能因 ACL 读不到值，结合有效 ProgID 判断；若仍是 DuckDuck 就清理，
        // 避免卸载后还残留指向已删除 ProgID 的失效关联
        let user_choice = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{}\\UserChoice",
            ext
        );
        let user_choice_ours = effective_ours
            || get_reg_string(&user_choice, "ProgId")
                .map(|cur| cur.starts_with("DuckDuck."))
                .unwrap_or(false);
        if user_choice_ours {
            delete_key(&user_choice);
        }
        delete_key(&format!("Software\\Classes\\{}", id));
    }
    delete_reg_value("Software\\RegisteredApplications", APP_REG_NAME);
    delete_key("Software\\DuckDuck\\Capabilities");
    // 让资源管理器立即丢弃缓存的鸭子图标，恢复系统默认图标
    notify_assoc_changed();
    Ok(())
}

#[cfg(not(windows))]
pub fn register_associations() -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn register_and_set_defaults(_open_ui: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn unregister_associations() -> Result<(), String> {
    Ok(())
}
