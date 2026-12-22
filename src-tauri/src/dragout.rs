//! 从应用窗口向外拖出文件（OLE DoDragDrop + CF_HDROP）。
//! 路径指向磁盘上的真实文件（调用方已把所有内容解压到临时目录）。

use std::path::PathBuf;

#[cfg(windows)]
pub fn start_drag(paths: Vec<PathBuf>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{implement, ComObject, Error, HRESULT, Result as WinResult, BOOL};
    use windows::Win32::Foundation::{
        DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_TYMED, E_NOTIMPL, OLE_E_ADVISENOTSUPPORTED,
    };
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET,
        DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::{
        DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, CF_HDROP,
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    };
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::Shell::{SHCreateStdEnumFmtEtc, DROPFILES};

    const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100u32 as i32);
    const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101u32 as i32);
    const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102u32 as i32);
    const MK_LBUTTON: u32 = 0x0001;

    /// DROPFILES 头 + 双 NUL 结尾的 UTF-16 路径列表（CF_HDROP 内存布局）
    fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
        let header = std::mem::size_of::<DROPFILES>();
        let mut wide: Vec<u16> = Vec::new();
        for path in paths {
            wide.extend(path.as_os_str().encode_wide());
            wide.push(0);
        }
        wide.push(0);
        let mut buf = vec![0u8; header + wide.len() * 2];
        let df = DROPFILES {
            pFiles: header as u32,
            pt: Default::default(),
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        unsafe {
            std::ptr::copy_nonoverlapping(
                &df as *const DROPFILES as *const u8,
                buf.as_mut_ptr(),
                header,
            );
        }
        for (i, w) in wide.iter().enumerate() {
            buf[header + i * 2..header + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        buf
    }

    unsafe fn to_hglobal(bytes: &[u8]) -> WinResult<windows::Win32::Foundation::HGLOBAL> {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h);
        if p.is_null() {
            return Err(Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }

    fn hdrop_format() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    #[implement(IDataObject)]
    struct FileDataObject {
        bytes: Vec<u8>,
    }

    impl IDataObject_Impl for FileDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let hr = self.QueryGetData(pformatetcin);
            if hr.is_err() {
                return Err(hr.into());
            }
            let hglobal = unsafe { to_hglobal(&self.bytes)? };
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(
            &self,
            _pformatetc: *const FORMATETC,
            _pmedium: *mut STGMEDIUM,
        ) -> WinResult<()> {
            Err(Error::from(E_NOTIMPL))
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            if pformatetc.is_null() {
                return DV_E_FORMATETC;
            }
            let f = unsafe { &*pformatetc };
            if f.cfFormat != CF_HDROP.0 || f.dwAspect != DVASPECT_CONTENT.0 {
                return DV_E_FORMATETC;
            }
            if f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
                return DV_E_TYMED;
            }
            HRESULT(0)
        }

        fn GetCanonicalFormatEtc(
            &self,
            _pformatectin: *const FORMATETC,
            pformatetcout: *mut FORMATETC,
        ) -> HRESULT {
            if !pformatetcout.is_null() {
                unsafe {
                    (*pformatetcout).ptd = std::ptr::null_mut();
                }
            }
            DATA_S_SAMEFORMATETC
        }

        fn SetData(
            &self,
            _pformatetc: *const FORMATETC,
            _pmedium: *const STGMEDIUM,
            _frelease: BOOL,
        ) -> WinResult<()> {
            Err(Error::from(E_NOTIMPL))
        }

        fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
            if dwdirection != DATADIR_GET.0 as u32 {
                return Err(Error::from(E_NOTIMPL));
            }
            unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
        }

        fn DAdvise(
            &self,
            _pformatetc: *const FORMATETC,
            _advf: u32,
            _padvsink: windows::core::Ref<IAdviseSink>,
        ) -> WinResult<u32> {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        }

        fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        }

        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
        }
    }

    #[implement(IDropSource)]
    struct FileDropSource;

    impl IDropSource_Impl for FileDropSource_Impl {
        fn QueryContinueDrag(
            &self,
            fescapepressed: BOOL,
            grfkeystate: MODIFIERKEYS_FLAGS,
        ) -> HRESULT {
            if fescapepressed.0 != 0 {
                return DRAGDROP_S_CANCEL;
            }
            if (grfkeystate.0 & MK_LBUTTON) == 0 {
                return DRAGDROP_S_DROP;
            }
            HRESULT(0)
        }

        fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    // 必须在拥有窗口/消息循环的 UI 线程上调用（由 main.rs 通过 run_on_main_thread 调度）。
    // DoDragDrop 会阻塞到用户松手，期间自带消息循环。
    unsafe {
        let _ = OleInitialize(None);
        let data: IDataObject = ComObject::new(FileDataObject {
            bytes: hdrop_bytes(&paths),
        })
        .into_interface();
        let src: IDropSource = ComObject::new(FileDropSource).into_interface();
        let mut effect = DROPEFFECT_NONE;
        let allowed = DROPEFFECT_COPY | DROPEFFECT_LINK | DROPEFFECT_MOVE;
        let _ = DoDragDrop(&data, &src, allowed, &mut effect);
        OleUninitialize();
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn start_drag(_paths: Vec<PathBuf>) -> Result<(), String> {
    Err("仅支持 Windows".into())
}
