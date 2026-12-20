#[cfg(windows)]
pub fn run_gui(
    rt: tokio::runtime::Handle,
    coordinator: crate::sync::SyncCoordinator,
) -> std::io::Result<()> {
    use crate::config::APP_NAME;
    use crate::explorer;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateFontW, GetSysColorBrush, COLOR_WINDOW, DEFAULT_CHARSET, DEFAULT_PITCH,
        DEFAULT_QUALITY, FF_DONTCARE, OUT_DEFAULT_PRECIS,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadCursorW,
        PostQuitMessage, RegisterClassW, SendMessageW, SetTimer, SetWindowTextW, ShowWindow,
        TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON,
        GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, MSG, SetWindowLongPtrW, SW_SHOW,
        WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT, WM_TIMER, WNDCLASSW, WS_CAPTION,
        WS_CHILD, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
    };

    const ID_BTN_TOGGLE: usize = 1001;
    const ID_BTN_OPEN: usize = 1002;
    const ID_CHK_DRIVE: usize = 1003;
    const TIMER_ID: usize = 1;
    const BST_CHECKED: usize = 1;

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    struct GuiState {
        rt: tokio::runtime::Handle,
        coord: crate::sync::SyncCoordinator,
        config: Arc<Mutex<crate::config::AppConfig>>,
        hwnd_status: HWND,
        hwnd_peers: HWND,
        hwnd_activity: HWND,
        hwnd_btn_toggle: HWND,
        hwnd_chk_drive: HWND,
        drive_letter: Option<char>,
    }

    unsafe fn set_text(hwnd: HWND, text: &str) {
        let w = wide(text);
        SetWindowTextW(hwnd, w.as_ptr());
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut GuiState;

        match msg {
            WM_CREATE => {
                let cs = &*(lparam as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
                let ptr = cs.lpCreateParams as *mut GuiState;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                let state = &mut *ptr;

                let font_normal = CreateFontW(
                    -13,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    0,
                    DEFAULT_QUALITY as u32,
                    DEFAULT_PITCH as u32 | FF_DONTCARE as u32,
                    wide("Segoe UI").as_ptr(),
                );
                let font_title = CreateFontW(
                    -20,
                    0,
                    0,
                    0,
                    600,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    0,
                    DEFAULT_QUALITY as u32,
                    DEFAULT_PITCH as u32 | FF_DONTCARE as u32,
                    wide("Segoe UI").as_ptr(),
                );

                let cls_static = wide("STATIC");
                let cls_btn = wide("BUTTON");

                let h_title = CreateWindowExW(
                    0,
                    cls_static.as_ptr(),
                    wide(APP_NAME).as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    20,
                    16,
                    280,
                    28,
                    hwnd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(h_title, WM_SETFONT, font_title as usize, 1);

                state.hwnd_status = CreateWindowExW(
                    0,
                    cls_static.as_ptr(),
                    wide("Status: Siap.").as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    20,
                    52,
                    290,
                    20,
                    hwnd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(state.hwnd_status, WM_SETFONT, font_normal as usize, 1);

                state.hwnd_peers = CreateWindowExW(
                    0,
                    cls_static.as_ptr(),
                    wide("Perangkat LAN: 0").as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    20,
                    74,
                    290,
                    20,
                    hwnd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(state.hwnd_peers, WM_SETFONT, font_normal as usize, 1);

                state.hwnd_activity = CreateWindowExW(
                    0,
                    cls_static.as_ptr(),
                    wide("Aktivitas: -").as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    20,
                    96,
                    290,
                    20,
                    hwnd,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(state.hwnd_activity, WM_SETFONT, font_normal as usize, 1);

                state.hwnd_btn_toggle = CreateWindowExW(
                    0,
                    cls_btn.as_ptr(),
                    wide("Mulai").as_ptr(),
                    WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
                    20,
                    128,
                    140,
                    34,
                    hwnd,
                    ID_BTN_TOGGLE as *mut _,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(state.hwnd_btn_toggle, WM_SETFONT, font_normal as usize, 1);

                let h_open = CreateWindowExW(
                    0,
                    cls_btn.as_ptr(),
                    wide("Buka Folder").as_ptr(),
                    WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
                    172,
                    128,
                    140,
                    34,
                    hwnd,
                    ID_BTN_OPEN as *mut _,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(h_open, WM_SETFONT, font_normal as usize, 1);

                state.hwnd_chk_drive = CreateWindowExW(
                    0,
                    cls_btn.as_ptr(),
                    wide("Drive virtual").as_ptr(),
                    WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX as u32,
                    20,
                    174,
                    160,
                    22,
                    hwnd,
                    ID_CHK_DRIVE as *mut _,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                SendMessageW(state.hwnd_chk_drive, WM_SETFONT, font_normal as usize, 1);

                if let Some(letter) = state.drive_letter {
                    SendMessageW(state.hwnd_chk_drive, BM_SETCHECK, BST_CHECKED, 0);
                    set_text(state.hwnd_chk_drive, &format!("Drive virtual ({}:)", letter));
                }

                SetTimer(hwnd, TIMER_ID, 500, None);
                0
            }
            WM_COMMAND => {
                if state_ptr.is_null() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let state = &mut *state_ptr;
                let id = (wparam & 0xFFFF) as usize;
                match id {
                    ID_BTN_TOGGLE => {
                        if state.coord.is_running() {
                            let c = state.coord.clone();
                            state.rt.spawn(async move {
                                c.stop().await;
                            });
                            set_text(state.hwnd_btn_toggle, "Mulai");
                        } else {
                            let sync_dir = state.coord.config.sync_dir.clone();
                            let _ = explorer::pin_to_explorer(&sync_dir);
                            if let Ok(mut cfg) = state.config.lock() {
                                cfg.explorer_pinned = true;
                                let _ = cfg.save();
                            }
                            let c = state.coord.clone();
                            state.rt.spawn(async move {
                                let _ = c.start().await;
                            });
                            set_text(state.hwnd_btn_toggle, "Berhenti");
                        }
                        0
                    }
                    ID_BTN_OPEN => {
                        let target = if let Some(letter) = state.drive_letter {
                            std::path::PathBuf::from(format!("{}:\\", letter))
                        } else {
                            state.coord.config.sync_dir.clone()
                        };
                        let _ = explorer::open_in_explorer(&target);
                        0
                    }
                    ID_CHK_DRIVE => {
                        let checked = SendMessageW(state.hwnd_chk_drive, BM_GETCHECK, 0, 0) as usize == BST_CHECKED;
                        if checked {
                            match explorer::mount_virtual_drive(&state.coord.config.sync_dir, state.drive_letter) {
                                Ok(letter) => {
                                    state.drive_letter = Some(letter);
                                    if let Ok(mut cfg) = state.config.lock() {
                                        cfg.drive_letter = Some(letter);
                                        let _ = cfg.save();
                                    }
                                    let c = state.coord.clone();
                                    state.rt.spawn(async move {
                                        c.set_drive_letter(Some(letter)).await;
                                        c.set_activity(format!("Drive {}: aktif.", letter)).await;
                                    });
                                    set_text(state.hwnd_chk_drive, &format!("Drive virtual ({}:)", letter));
                                }
                                Err(_) => {
                                    SendMessageW(state.hwnd_chk_drive, BM_SETCHECK, 0, 0);
                                    set_text(state.hwnd_activity, "Aktivitas: Drive gagal dipasang.");
                                }
                            }
                        } else {
                            if let Some(letter) = state.drive_letter.take() {
                                let _ = explorer::unmount_virtual_drive(letter);
                            }
                            if let Ok(mut cfg) = state.config.lock() {
                                cfg.drive_letter = None;
                                let _ = cfg.save();
                            }
                            let c = state.coord.clone();
                            state.rt.spawn(async move {
                                c.set_drive_letter(None).await;
                                c.set_activity("Drive dilepas.".to_string()).await;
                            });
                            set_text(state.hwnd_chk_drive, "Drive virtual");
                        }
                        0
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_TIMER => {
                if !state_ptr.is_null() {
                    let state = &mut *state_ptr;
                    let c = state.coord.clone();
                    let snap = state.rt.block_on(c.snapshot());
                    set_text(state.hwnd_status, &format!("Status: {}", snap.status));
                    set_text(state.hwnd_peers, &format!("Perangkat LAN: {}", snap.peer_count));
                    set_text(state.hwnd_activity, &format!("Aktivitas: {}", snap.activity));
                    set_text(
                        state.hwnd_btn_toggle,
                        if snap.running { "Berhenti" } else { "Mulai" },
                    );
                }
                0
            }
            WM_DESTROY => {
                if !state_ptr.is_null() {
                    let boxed = Box::from_raw(state_ptr);
                    let c = boxed.coord.clone();
                    boxed.rt.block_on(c.stop());
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class_name = wide("LANBoxWindowClass");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };

    unsafe {
        RegisterClassW(&wc);
    }

    let init_drive = coordinator.config.drive_letter;
    if let Some(letter) = init_drive {
        let _ = explorer::mount_virtual_drive(&coordinator.config.sync_dir, Some(letter));
    }

    let cfg_arc = Arc::new(Mutex::new(coordinator.config.clone()));
    let state = Box::new(GuiState {
        rt,
        coord: coordinator,
        config: cfg_arc,
        hwnd_status: std::ptr::null_mut(),
        hwnd_peers: std::ptr::null_mut(),
        hwnd_activity: std::ptr::null_mut(),
        hwnd_btn_toggle: std::ptr::null_mut(),
        hwnd_chk_drive: std::ptr::null_mut(),
        drive_letter: init_drive,
    });
    let state_ptr = Box::into_raw(state);

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide(APP_NAME).as_ptr(),
            style,
            200,
            200,
            348,
            242,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            state_ptr as *const _,
        )
    };

    if hwnd.is_null() {
        unsafe { drop(Box::from_raw(state_ptr)) };
        return Err(std::io::Error::last_os_error());
    }

    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

#[cfg(not(windows))]
pub fn run_gui(
    _rt: tokio::runtime::Handle,
    _coordinator: crate::sync::SyncCoordinator,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "GUI hanya tersedia di Windows",
    ))
}
