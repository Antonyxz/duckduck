//! 读取资源管理器当前多选中的文件/文件夹路径。
//! 静态右键菜单在多选时会被系统逐项调用，通过 Shell 读取当前选中项可直接拿到整批选择，
//! 不再依赖各进程启动的先后顺序。

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;

    use windows::core::{Interface, GUID};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider,
        CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VT_I4};
    use windows::Win32::UI::Shell::{
        IFolderView2, IShellBrowser, IShellWindows, SIGDN_FILESYSPATH, SID_STopLevelBrowser,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GA_ROOT,
    };

    const CLSID_SHELL_WINDOWS: GUID = GUID::from_u128(0x9ba05972_f6a8_11cf_a442_00a0c90a8f39);

    fn variant_i32(v: i32) -> VARIANT {
        let mut inner: VARIANT_0_0 = unsafe { std::mem::zeroed() };
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v;
        let mut var: VARIANT = unsafe { std::mem::zeroed() };
        var.Anonymous.Anonymous = ManuallyDrop::new(inner);
        var
    }

    fn norm(p: &str) -> String {
        let t = p.trim().trim_matches('"');
        let t = t
            .trim_end_matches(|c| c == '\\' || c == '/');
        if t.is_empty() {
            p.to_lowercase()
        } else {
            t.to_lowercase()
        }
    }

    fn selection_paths(folder_view: &IFolderView2) -> Vec<String> {
        let mut res = Vec::new();
        let Ok(items) = (unsafe { folder_view.GetSelection(false) }) else {
            return res;
        };
        let count = unsafe { items.GetCount() }.unwrap_or(0);
        for i in 0..count {
            if let Ok(item) = unsafe { items.GetItemAt(i) } {
                if let Ok(pw) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) } {
                    if !pw.0.is_null() {
                        if let Ok(s) = unsafe { pw.to_string() } {
                            if !s.is_empty() {
                                res.push(s);
                            }
                        }
                        unsafe {
                            CoTaskMemFree(Some(pw.0 as *const c_void));
                        }
                    }
                }
            }
        }
        res
    }

    fn query_inner(invoked: &str) -> Option<Vec<String>> {
        let invoked_norm = norm(invoked);
        let fg = unsafe { GetForegroundWindow() };
        let fg_root = if fg.0.is_null() {
            fg
        } else {
            unsafe { GetAncestor(fg, GA_ROOT) }
        };
        let windows: IShellWindows =
            unsafe { CoCreateInstance(&CLSID_SHELL_WINDOWS, None, CLSCTX_LOCAL_SERVER).ok()? };
        let count = unsafe { windows.Count().ok()? };
        let mut best: Option<(usize, Vec<String>)> = None;
        for i in 0..count {
            let var = variant_i32(i);
            let Ok(disp) = (unsafe { windows.Item(&var) }) else {
                continue;
            };
            let Ok(provider) = disp.cast::<IServiceProvider>() else {
                continue;
            };
            let Ok(browser) =
                (unsafe { provider.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) })
            else {
                continue;
            };
            let Ok(view) = (unsafe { browser.QueryActiveShellView() }) else {
                continue;
            };
            let Ok(fv) = view.cast::<IFolderView2>() else {
                continue;
            };
            let paths = selection_paths(&fv);
            if paths.is_empty()
                || !paths.iter().any(|p| norm(p) == invoked_norm)
            {
                continue;
            }
            let browser_hwnd = unsafe { browser.GetWindow() }.unwrap_or_default();
            let browser_root = if browser_hwnd.0.is_null() {
                browser_hwnd
            } else {
                unsafe { GetAncestor(browser_hwnd, GA_ROOT) }
            };
            let fg_match = !fg_root.0.is_null() && browser_root.0 == fg_root.0;
            let score = (if fg_match { 1_000_000 } else { 0 }) + paths.len();
            if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                best = Some((score, paths));
            }
        }
        best.map(|(_, p)| p)
    }

    pub fn selected_paths_containing(invoked: &str) -> Option<Vec<String>> {
        let invoked = invoked.to_string();
        // 独立线程初始化 COM，避免影响主线程的 Tauri/WebView 初始化
        let handle = std::thread::spawn(move || {
            let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
            if !ok {
                return None;
            }
            let res = query_inner(&invoked);
            unsafe {
                CoUninitialize();
            }
            res
        });
        handle.join().ok().flatten()
    }
}

#[cfg(windows)]
pub fn selected_paths_containing(invoked: &str) -> Option<Vec<String>> {
    windows_impl::selected_paths_containing(invoked)
}

#[cfg(not(windows))]
pub fn selected_paths_containing(_invoked: &str) -> Option<Vec<String>> {
    None
}
