//! Windows 资源管理器右键菜单集成（写入当前用户 HKCU，无需管理员权限）。
//! 统一收敛为一个级联菜单「使用 DuckDuck」，鼠标悬停后再展开二级菜单：
//! - 压缩包（zip / 7z / rar / tar / gz / tgz）：打开、智能解压、压缩为 zip / 7z、分别压缩为 zip / 7z
//! - 其他任意文件：合并压缩为 zip / 7z、分别压缩为 zip / 7z
//! - 文件夹：合并压缩为 zip / 7z、分别压缩为 zip / 7z
//! 多选时静态动词仍会被资源管理器逐项启动，由 batch_gather 在进程侧汇总成单个任务窗口。

/// 安装和显式注册始终重写菜单；普通启动只抽查各类代表项，缺失或路径变化时才重新注册。
pub fn ensure_shell_integration() {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

        fn matches(subkey: &str, value_name: &str, expected: &str) -> bool {
            let sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
            let name: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
            let want: Vec<u16> = expected.encode_utf16().collect();
            let mut buf = vec![0u16; want.len() + 1];
            let mut size = (buf.len() * 2) as u32;
            let name_ptr = if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(name.as_ptr())
            };
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(sub.as_ptr()),
                    name_ptr,
                    RRF_RT_REG_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut size),
                )
            };
            if status.0 != 0 {
                return false;
            }
            let n = (size as usize / 2).min(buf.len());
            let mut actual = &buf[..n];
            if actual.last() == Some(&0) {
                actual = &actual[..actual.len() - 1];
            }
            actual == want.as_slice()
        }

        let Ok(exe) = std::env::current_exe() else { return };
        let exe_str = exe.to_string_lossy().to_string();
        let open_cmd = format!("\"{}\" \"%1\"", exe_str);
        let smart_cmd = format!("\"{}\" --smart-extract \"%1\"", exe_str);
        let zip_cmd = format!("\"{}\" --compress-zip \"%1\"", exe_str);
        let seven_cmd = format!("\"{}\" --compress-7z \"%1\"", exe_str);
        let zip_each_cmd = format!("\"{}\" --compress-zip-each \"%1\"", exe_str);
        let ok = matches(
            r"Software\Classes\SystemFileAssociations\.zip\shell\DuckDuck\shell\01Open\command",
            "",
            &open_cmd,
        ) && matches(
            r"Software\Classes\SystemFileAssociations\.7z\shell\DuckDuck\shell\02SmartExtract\command",
            "",
            &smart_cmd,
        ) && matches(
            r"Software\Classes\SystemFileAssociations\.rar\shell\DuckDuck\shell\02SmartExtract\command",
            "",
            &smart_cmd,
        ) && matches(
            r"Software\Classes\*\shell\DuckDuck\shell\01CompressZip\command",
            "",
            &zip_cmd,
        ) && matches(
            r"Software\Classes\*\shell\DuckDuck\shell\02Compress7z\command",
            "",
            &seven_cmd,
        ) && matches(
            r"Software\Classes\*\shell\DuckDuck\shell\03CompressZipEach\command",
            "",
            &zip_each_cmd,
        ) && matches(
            r"Software\Classes\Directory\shell\DuckDuck\shell\02Compress7z\command",
            "",
            &seven_cmd,
        ) && matches(
            r"Software\Classes\DuckDuck.zip\shell\open\command",
            "",
            &open_cmd,
        ) && matches(
            r"Software\RegisteredApplications",
            crate::associations::APP_REG_NAME,
            r"Software\DuckDuck\Capabilities",
        );
        if !ok {
            let _ = register_context_menu();
            let _ = crate::associations::register_associations();
        }
    }
}

#[cfg(windows)]
pub fn register_context_menu() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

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

    fn delete_key(path: &str) {
        let w = wide(path);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }
    }

    fn set_values(key: HKEY, values: &[(&str, &str)]) -> Result<(), String> {
        for (name, value) in values {
            set_value(key, name, value)?;
        }
        Ok(())
    }

    /// 写一个静态子动词（标签放默认值，命令在 command 子键）
    fn write_verb(
        shell_base: &str,
        verb_key: &str,
        label: &str,
        icon: &str,
        command: &str,
        model: &str,
    ) -> Result<(), String> {
        let root = format!("{}\\{}", shell_base, verb_key);
        let key = create_key(&root)?;
        let res = set_values(
            key,
            &[("", label), ("Icon", icon), ("MultiSelectModel", model)],
        );
        unsafe {
            let _ = RegCloseKey(key);
        }
        res?;
        let cmd_key = create_key(&format!("{}\\command", root))?;
        let res = set_value(cmd_key, "", command);
        unsafe {
            let _ = RegCloseKey(cmd_key);
        }
        res
    }

    /// 写一个级联菜单：顶层用 MUIVerb + SubCommands=""，二级动词放在 `<base>\shell\...`
    fn write_cascade(
        base: &str,
        label: &str,
        icon: &str,
        applies_to: Option<&str>,
        children: &[(&str, &str, &str, &str)],
    ) -> Result<(), String> {
        // 先清掉旧结构，避免残留过期的二级项
        delete_key(base);
        let root = create_key(base)?;
        let mut vals: Vec<(&str, &str)> = vec![
            ("MUIVerb", label),
            ("Icon", icon),
            ("SubCommands", ""),
            ("MultiSelectModel", "Player"),
        ];
        if let Some(filter) = applies_to {
            vals.push(("AppliesTo", filter));
        }
        let res = set_values(root, &vals);
        unsafe {
            let _ = RegCloseKey(root);
        }
        res?;
        let sub_shell = format!("{}\\shell", base);
        for (verb_key, child_label, command, model) in children {
            write_verb(&sub_shell, verb_key, child_label, icon, command, model)?;
        }
        Ok(())
    }

    let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径：{}", e))?;
    let exe_str = exe.to_string_lossy().to_string();
    let icon = format!("\"{}\",0", exe_str);
    let open_cmd = format!("\"{}\" \"%1\"", exe_str);
    let smart_cmd = format!("\"{}\" --smart-extract \"%1\"", exe_str);
    let compress_zip_cmd = format!("\"{}\" --compress-zip \"%1\"", exe_str);
    let compress_7z_cmd = format!("\"{}\" --compress-7z \"%1\"", exe_str);
    let compress_zip_each_cmd = format!("\"{}\" --compress-zip-each \"%1\"", exe_str);
    let compress_7z_each_cmd = format!("\"{}\" --compress-7z-each \"%1\"", exe_str);

    let menu_label = "使用 DuckDuck";
    let zip_label = "压缩为 zip 文件";
    let seven_label = "压缩为 7z 文件";
    let zip_each_label = "分别压缩为 zip 文件";
    let seven_each_label = "分别压缩为 7z 文件";

    // 清理旧版（平铺在顶层的独立菜单项）
    let archive_exts = [".zip", ".7z", ".rar", ".tar", ".gz", ".tgz"];
    for ext in archive_exts {
        let shell = format!("Software\\Classes\\SystemFileAssociations\\{}\\shell", ext);
        delete_key(&format!("{}\\DuckDuckOpen", shell));
        delete_key(&format!("{}\\DuckDuckSmartExtract", shell));
    }
    for shell in [
        "Software\\Classes\\*\\shell",
        "Software\\Classes\\Directory\\shell",
    ] {
        delete_key(&format!("{}\\DuckDuckCompressZip", shell));
        delete_key(&format!("{}\\DuckDuckCompress7z", shell));
    }

    // 压缩包：一个级联菜单（多选时同样显示）
    for ext in archive_exts {
        let base = format!(
            "Software\\Classes\\SystemFileAssociations\\{}\\shell\\DuckDuck",
            ext
        );
        write_cascade(
            &base,
            menu_label,
            &icon,
            None,
            &[
                ("01Open", "打开", &open_cmd, "Single"),
                ("02SmartExtract", "智能解压", &smart_cmd, "Player"),
                ("03CompressZip", zip_label, &compress_zip_cmd, "Player"),
                ("04Compress7z", seven_label, &compress_7z_cmd, "Player"),
                ("05CompressZipEach", zip_each_label, &compress_zip_each_cmd, "Player"),
                ("06Compress7zEach", seven_each_label, &compress_7z_each_cmd, "Player"),
            ],
        )?;
    }

    // 其他任意文件：排除已注册的压缩包扩展名，避免和上面的级联菜单重复
    let not_archive = "NOT System.FileExtension:=.zip AND NOT System.FileExtension:=.7z \
        AND NOT System.FileExtension:=.rar AND NOT System.FileExtension:=.tar \
        AND NOT System.FileExtension:=.gz AND NOT System.FileExtension:=.tgz";
    write_cascade(
        "Software\\Classes\\*\\shell\\DuckDuck",
        menu_label,
        &icon,
        Some(not_archive),
        &[
            ("01CompressZip", zip_label, &compress_zip_cmd, "Player"),
            ("02Compress7z", seven_label, &compress_7z_cmd, "Player"),
            ("03CompressZipEach", zip_each_label, &compress_zip_each_cmd, "Player"),
            ("04Compress7zEach", seven_each_label, &compress_7z_each_cmd, "Player"),
        ],
    )?;

    // 文件夹：合并压缩与分别压缩
    write_cascade(
        "Software\\Classes\\Directory\\shell\\DuckDuck",
        menu_label,
        &icon,
        None,
        &[
            ("01CompressZip", zip_label, &compress_zip_cmd, "Player"),
            ("02Compress7z", seven_label, &compress_7z_cmd, "Player"),
            ("03CompressZipEach", zip_each_label, &compress_zip_each_cmd, "Player"),
            ("04Compress7zEach", seven_each_label, &compress_7z_each_cmd, "Player"),
        ],
    )?;
    Ok(())
}

#[cfg(windows)]
pub fn unregister_context_menu() -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn delete_key(path: &str) {
        let w = wide(path);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }
    }

    for ext in [".zip", ".7z", ".rar", ".tar", ".gz", ".tgz"] {
        let shell = format!("Software\\Classes\\SystemFileAssociations\\{}\\shell", ext);
        delete_key(&format!("{}\\DuckDuck", shell));
        delete_key(&format!("{}\\DuckDuckOpen", shell));
        delete_key(&format!("{}\\DuckDuckSmartExtract", shell));
    }
    for shell in [
        "Software\\Classes\\*\\shell",
        "Software\\Classes\\Directory\\shell",
    ] {
        delete_key(&format!("{}\\DuckDuck", shell));
        delete_key(&format!("{}\\DuckDuckCompressZip", shell));
        delete_key(&format!("{}\\DuckDuckCompress7z", shell));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister_context_menu() -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn register_context_menu() -> Result<(), String> {
    Ok(())
}
