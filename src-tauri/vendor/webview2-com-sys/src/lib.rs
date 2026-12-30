#[allow(
    non_snake_case,
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    clippy::all
)]
pub mod Microsoft {
    pub mod Web {
        pub mod WebView2 {
            pub mod Win32 {
                mod windows_core {
                    macro_rules! link_webview2 {
                        ($library:literal $abi:literal fn $($function:tt)*) => (
                            // 本仓库使用 GNU/gnullvm 工具链：不直接链接 WebView2Loader.dll，
                            // 这些符号由本 crate 底部的动态加载实现提供（内嵌 DLL，单文件 exe）。
                            extern $abi {
                                pub fn $($function)*;
                            }
                        )
                    }

                    pub(crate) use ::windows_core::*;
                    pub(crate) use link_webview2 as link;
                }

                include!("bindings.rs");
            }
        }
    }
}

pub mod declared_interfaces;

// ===== 内嵌 WebView2Loader（单文件 exe 支持）=====
// 运行时把内嵌的 WebView2Loader.dll 释放到临时目录并 LoadLibraryW，然后按名字取函数指针。
mod embedded_loader {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;
    use windows_core::{HRESULT, PCWSTR, PWSTR};

    const WEBVIEW2_LOADER_DLL: &[u8] = include_bytes!("../x64/WebView2Loader.dll");

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    }

    struct Api {
        compare_browser_versions: unsafe extern "system" fn(PCWSTR, PCWSTR, *mut i32) -> HRESULT,
        create_environment: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        create_environment_with_options:
            unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> HRESULT,
        get_version: unsafe extern "system" fn(PCWSTR, *mut PWSTR) -> HRESULT,
        get_version_with_options:
            unsafe extern "system" fn(PCWSTR, *mut c_void, *mut PWSTR) -> HRESULT,
    }
    unsafe impl Send for Api {}
    unsafe impl Sync for Api {}

    static API: OnceLock<Option<Api>> = OnceLock::new();
    static MODULE: OnceLock<usize> = OnceLock::new();

    fn load() -> Option<&'static Api> {
        API.get_or_init(|| unsafe {
            let module = load_module()?;
            let _ = MODULE.set(module as usize);
            let sym = |name: &[u8]| -> *mut c_void { GetProcAddress(module, name.as_ptr()) };
            let api = Api {
                compare_browser_versions: std::mem::transmute(sym(b"CompareBrowserVersions\0")),
                create_environment: std::mem::transmute(sym(b"CreateCoreWebView2Environment\0")),
                create_environment_with_options: std::mem::transmute(sym(
                    b"CreateCoreWebView2EnvironmentWithOptions\0",
                )),
                get_version: std::mem::transmute(sym(
                    b"GetAvailableCoreWebView2BrowserVersionString\0",
                )),
                get_version_with_options: std::mem::transmute(sym(
                    b"GetAvailableCoreWebView2BrowserVersionStringWithOptions\0",
                )),
            };
            Some(api)
        })
        .as_ref()
    }

    unsafe fn load_module() -> Option<*mut c_void> {
        // 1) 释放内嵌的 WebView2Loader.dll 到临时目录再加载
        let dir = std::env::temp_dir().join("DM-Basalt-Launcher");
        if std::fs::create_dir_all(&dir).is_ok() {
            let dll = dir.join("WebView2Loader.dll");
            let need_write = match std::fs::metadata(&dll) {
                Ok(m) => m.len() as usize != WEBVIEW2_LOADER_DLL.len(),
                Err(_) => true,
            };
            if need_write {
                let _ = std::fs::write(&dll, WEBVIEW2_LOADER_DLL);
            }
            if dll.is_file() {
                let wide: Vec<u16> = dll
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let m = LoadLibraryW(wide.as_ptr());
                if !m.is_null() {
                    return Some(m);
                }
            }
        }
        // 2) 回退：按系统搜索路径查找同名 DLL（如 exe 同目录）
        let fallback: Vec<u16> = "WebView2Loader.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let m = LoadLibraryW(fallback.as_ptr());
        if m.is_null() {
            None
        } else {
            Some(m)
        }
    }

    fn missing() -> HRESULT {
        // HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND)
        HRESULT(0x8007_007E_u32 as i32)
    }

    #[no_mangle]
    pub unsafe extern "system" fn CompareBrowserVersions(
        version1: PCWSTR,
        version2: PCWSTR,
        result: *mut i32,
    ) -> HRESULT {
        match load() {
            Some(api) => (api.compare_browser_versions)(version1, version2, result),
            None => missing(),
        }
    }

    #[no_mangle]
    pub unsafe extern "system" fn CreateCoreWebView2Environment(
        environmentcreatedhandler: *mut c_void,
    ) -> HRESULT {
        match load() {
            Some(api) => (api.create_environment)(environmentcreatedhandler),
            None => missing(),
        }
    }

    #[no_mangle]
    pub unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
        browserexecutablefolder: PCWSTR,
        userdatafolder: PCWSTR,
        environmentoptions: *mut c_void,
        environmentcreatedhandler: *mut c_void,
    ) -> HRESULT {
        match load() {
            Some(api) => (api.create_environment_with_options)(
                browserexecutablefolder,
                userdatafolder,
                environmentoptions,
                environmentcreatedhandler,
            ),
            None => missing(),
        }
    }

    #[no_mangle]
    pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(
        browserexecutablefolder: PCWSTR,
        versioninfo: *mut PWSTR,
    ) -> HRESULT {
        match load() {
            Some(api) => (api.get_version)(browserexecutablefolder, versioninfo),
            None => missing(),
        }
    }

    #[no_mangle]
    pub unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionStringWithOptions(
        browserexecutablefolder: PCWSTR,
        environmentoptions: *mut c_void,
        versioninfo: *mut PWSTR,
    ) -> HRESULT {
        match load() {
            Some(api) => (api.get_version_with_options)(
                browserexecutablefolder,
                environmentoptions,
                versioninfo,
            ),
            None => missing(),
        }
    }
}

#[cfg(test)]
mod test {
    use windows_core::w;

    use crate::Microsoft::Web::WebView2::Win32::*;

    #[test]
    fn compare_eq() {
        let mut result = 1;
        unsafe { CompareBrowserVersions(w!("1.0.0"), w!("1.0.0"), &mut result) }.unwrap();
        assert_eq!(0, result);
    }

    #[test]
    fn compare_lt() {
        let mut result = 0;
        unsafe { CompareBrowserVersions(w!("1.0.0"), w!("1.0.1"), &mut result) }.unwrap();
        assert_eq!(-1, result);
    }

    #[test]
    fn compare_gt() {
        let mut result = 0;
        unsafe { CompareBrowserVersions(w!("2.0.0"), w!("1.0.1"), &mut result) }.unwrap();
        assert_eq!(1, result);
    }
}
