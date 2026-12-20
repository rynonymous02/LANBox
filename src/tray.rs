#[cfg(windows)]
pub fn start_tray_thread(
    rt: tokio::runtime::Handle,
    coord: crate::sync::SyncCoordinator,
    url: String,
) {
    std::thread::spawn(move || {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::sync::Arc;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
            NOTIFYICONDATAW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
            DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadIconW,
            LoadImageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
            SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
            IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE, MF_SEPARATOR,
            MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_CREATE,
            WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
        };

        const WM_TRAY: u32 = WM_APP + 10;
        const ID_OPEN: usize = 2001;
        const ID_FOLDER: usize = 2002;
        const ID_TOGGLE: usize = 2003;
        const ID_EXIT: usize = 2004;
        const TRAY_UID: u32 = 1;

        fn wide(s: &str) -> Vec<u16> {
            OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }

        struct TrayCtx {
            rt: tokio::runtime::Handle,
            coord: crate::sync::SyncCoordinator,
            url: Arc<String>,
        }

        unsafe extern "system" fn tray_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let ptr = GetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */) as *mut TrayCtx;
            match msg {
                WM_CREATE => {
                    let cs = &*(lparam as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
                    SetWindowLongPtrW(hwnd, -21, cs.lpCreateParams as isize);
                    0
                }
                WM_TRAY => {
                    if ptr.is_null() {
                        return 0;
                    }
                    let ctx = &*ptr;
                    let ev = lparam as u32;
                    if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                        crate::web::launch_app_window(&ctx.url);
                        return 0;
                    }
                    if ev == WM_RBUTTONUP {
                        let menu = CreatePopupMenu();
                        let is_running = ctx.coord.is_running();
                        AppendMenuW(menu, MF_STRING, ID_OPEN, wide("Buka LANBox").as_ptr());
                        AppendMenuW(menu, MF_STRING, ID_FOLDER, wide("Buka Folder").as_ptr());
                        AppendMenuW(
                            menu,
                            MF_STRING,
                            ID_TOGGLE,
                            wide(if is_running { "Berhenti" } else { "Mulai" }).as_ptr(),
                        );
                        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                        AppendMenuW(menu, MF_STRING, ID_EXIT, wide("Keluar").as_ptr());

                        let mut pt: POINT = std::mem::zeroed();
                        GetCursorPos(&mut pt);
                        SetForegroundWindow(hwnd);
                        TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            std::ptr::null(),
                        );
                        DestroyMenu(menu);
                        return 0;
                    }
                    0
                }
                WM_COMMAND => {
                    if ptr.is_null() {
                        return 0;
                    }
                    let ctx = &*ptr;
                    let id = (wparam & 0xFFFF) as usize;
                    match id {
                        ID_OPEN => {
                            crate::web::launch_app_window(&ctx.url);
                        }
                        ID_FOLDER => {
                            let target = ctx.coord.config.sync_dir.clone();
                            let _ = crate::explorer::open_in_explorer(&target);
                        }
                        ID_TOGGLE => {
                            let c = ctx.coord.clone();
                            let running = c.is_running();
                            ctx.rt.spawn(async move {
                                if running {
                                    c.stop().await;
                                    let _ = crate::explorer::unpin_from_explorer();
                                } else {
                                    crate::explorer::ensure_network_ready();
                                    let _ = c.start().await;
                                    c.refresh_explorer_pin_target().await;
                                }
                            });
                        }
                        ID_EXIT => {
                            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                            nid.hWnd = hwnd;
                            nid.uID = TRAY_UID;
                            Shell_NotifyIconW(NIM_DELETE, &nid);

                            let c = ctx.coord.clone();
                            ctx.rt.block_on(async move {
                                c.stop().await;
                                let _ = crate::explorer::unpin_from_explorer();
                                let port_file = c.config.internal_dir().join("ui.port");
                                let _ = std::fs::remove_file(port_file);
                            });
                            PostQuitMessage(0);
                            std::process::exit(0);
                        }
                        _ => {}
                    }
                    0
                }
                WM_DESTROY => {
                    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                    nid.hWnd = hwnd;
                    nid.uID = TRAY_UID;
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }

        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let _taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            let cls = wide("LANBoxTrayClass");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(tray_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: cls.as_ptr(),
            };
            RegisterClassW(&wc);

            let sync_dir_copy = coord.config.sync_dir.clone();
            let ctx = Box::new(TrayCtx {
                rt,
                coord,
                url: Arc::new(url),
            });
            let ctx_ptr = Box::into_raw(ctx);

            let hwnd = CreateWindowExW(
                0,
                cls.as_ptr(),
                wide("LANBoxTray").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                ctx_ptr as *const _,
            );
            if hwnd.is_null() {
                drop(Box::from_raw(ctx_ptr));
                return;
            }

            // Load crisp Lime icon from extracted .lanbox/lanbox.ico first, then embedded resource, then default.
            let mut hicon = std::ptr::null_mut();
            if let Ok(ico_path) = crate::explorer::ensure_icon_file(&sync_dir_copy) {
                let ico_w = wide(&ico_path.to_string_lossy());
                hicon = LoadImageW(
                    std::ptr::null_mut(),
                    ico_w.as_ptr(),
                    IMAGE_ICON,
                    0,
                    0,
                    LR_LOADFROMFILE | LR_DEFAULTSIZE,
                );
            }
            if hicon.is_null() {
                hicon = LoadIconW(hinst, 1usize as *const u16);
            }
            if hicon.is_null() {
                hicon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
            }

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_UID;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = hicon;

            let tip = wide("LANBox");
            let len = tip.len().min(nid.szTip.len());
            nid.szTip[..len].copy_from_slice(&tip[..len]);

            Shell_NotifyIconW(NIM_ADD, &nid);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

#[cfg(not(windows))]
pub fn start_tray_thread(
    _rt: tokio::runtime::Handle,
    _coord: crate::sync::SyncCoordinator,
    _url: String,
) {
}
