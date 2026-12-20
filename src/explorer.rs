use crate::config::{APP_NAME, INTERNAL_DIR};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
const CLSID_GUID: &str = "{B7E4A210-6C91-4D8E-9A3B-7F2D1C8E4051}";
#[cfg(windows)]
const DELEGATE_CLSID: &str = "{0E5AAE11-A475-4c5b-AB00-C66DE400274E}";
#[cfg(windows)]
const ICON_BYTES: &[u8] = include_bytes!("assets/lanbox.ico");

#[cfg(windows)]
pub fn ensure_icon_file(sync_dir: &Path) -> io::Result<PathBuf> {
    let internal = sync_dir.join(INTERNAL_DIR);
    std::fs::create_dir_all(&internal)?;
    let icon_path = internal.join("lanbox.ico");
    std::fs::write(&icon_path, ICON_BYTES)?;
    Ok(icon_path)
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn create_hkcu_key(subkey: &str) -> io::Result<windows_sys::Win32::System::Registry::HKEY> {
    use windows_sys::Win32::System::Registry::{
        RegCreateKeyExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    };
    let mut hkey: HKEY = std::ptr::null_mut();
    let wide = to_wide(subkey);
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide.as_ptr(),
            0,
            std::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(hkey)
}

#[cfg(windows)]
fn set_reg_sz(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: Option<&str>,
    value: &str,
    value_type: u32,
) -> io::Result<()> {
    use windows_sys::Win32::System::Registry::RegSetValueExW;
    let name_w = name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map(|v| v.as_ptr())
        .unwrap_or(std::ptr::null());
    let val_w = to_wide(value);
    let status = unsafe {
        RegSetValueExW(
            hkey,
            name_ptr,
            0,
            value_type,
            val_w.as_ptr() as *const u8,
            (val_w.len() * 2) as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

#[cfg(windows)]
fn set_reg_dword(
    hkey: windows_sys::Win32::System::Registry::HKEY,
    name: &str,
    value: u32,
) -> io::Result<()> {
    use windows_sys::Win32::System::Registry::{RegSetValueExW, REG_DWORD};
    let name_w = to_wide(name);
    let bytes = value.to_le_bytes();
    let status = unsafe {
        RegSetValueExW(
            hkey,
            name_w.as_ptr(),
            0,
            REG_DWORD,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

#[cfg(windows)]
fn notify_shell() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

#[cfg(windows)]
fn apply_drive_branding(letter: char, sync_dir: &Path) {
    use windows_sys::Win32::System::Registry::{RegCloseKey, REG_SZ};

    let letter = letter.to_ascii_uppercase();
    let icon_val = ensure_icon_file(sync_dir)
        .map(|p| format!("{},0", p.to_string_lossy()))
        .unwrap_or_else(|_| r"%SystemRoot%\system32\imageres.dll,-1043".to_string());

    // 1) HKCU\Software\Classes\Applications\Explorer.exe\Drives\<X> (Windows 10/11 reliable per-user)
    let app_icon_key = format!(
        r"Software\Classes\Applications\Explorer.exe\Drives\{}\DefaultIcon",
        letter
    );
    if let Ok(hk) = create_hkcu_key(&app_icon_key) {
        let _ = set_reg_sz(hk, None, &icon_val, REG_SZ);
        unsafe { RegCloseKey(hk) };
    }
    let app_label_key = format!(
        r"Software\Classes\Applications\Explorer.exe\Drives\{}\DefaultLabel",
        letter
    );
    if let Ok(hk) = create_hkcu_key(&app_label_key) {
        let _ = set_reg_sz(hk, None, APP_NAME, REG_SZ);
        unsafe { RegCloseKey(hk) };
    }

    // 2) HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\<X> (Windows 7/10/11)
    let icon_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{}\DefaultIcon",
        letter
    );
    if let Ok(hk) = create_hkcu_key(&icon_key) {
        let _ = set_reg_sz(hk, None, &icon_val, REG_SZ);
        unsafe { RegCloseKey(hk) };
    }
    let label_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{}\DefaultLabel",
        letter
    );
    if let Ok(hk) = create_hkcu_key(&label_key) {
        let _ = set_reg_sz(hk, None, APP_NAME, REG_SZ);
        unsafe { RegCloseKey(hk) };
    }

    // 3) MountPoints2 label override
    let mp_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\{}",
        letter
    );
    if let Ok(hk) = create_hkcu_key(&mp_key) {
        let _ = set_reg_sz(hk, Some("_LabelFromReg"), APP_NAME, REG_SZ);
        unsafe { RegCloseKey(hk) };
    }

    notify_shell();
}

#[cfg(windows)]
fn remove_drive_branding(letter: char) {
    use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
    let letter = letter.to_ascii_uppercase();
    let paths = [
        format!(
            r"Software\Classes\Applications\Explorer.exe\Drives\{}",
            letter
        ),
        format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{}",
            letter
        ),
        format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\{}",
            letter
        ),
    ];
    for p in paths {
        let wide = to_wide(&p);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, wide.as_ptr());
        }
    }
    notify_shell();
}

pub fn pin_to_explorer(sync_dir: &Path) -> io::Result<()> {
    pin_to_explorer_target(sync_dir, sync_dir)
}

pub fn pin_to_explorer_target(icon_base_dir: &Path, target_dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{RegCloseKey, REG_EXPAND_SZ, REG_SZ};

        let target_path = target_dir.to_string_lossy().to_string();
        let icon_val = ensure_icon_file(icon_base_dir)
            .map(|p| format!("{},0", p.to_string_lossy()))
            .unwrap_or_else(|_| r"%SystemRoot%\system32\imageres.dll,-1043".to_string());
        let clsid_root = format!(r"Software\Classes\CLSID\{}", CLSID_GUID);

        let hk = create_hkcu_key(&clsid_root)?;
        set_reg_sz(hk, None, APP_NAME, REG_SZ)?;
        set_reg_dword(hk, "System.IsPinnedToNameSpaceTree", 1)?;
        set_reg_dword(hk, "SortOrderIndex", 0x42)?;
        unsafe { RegCloseKey(hk) };

        let hk_icon = create_hkcu_key(&format!(r"{}\DefaultIcon", clsid_root))?;
        set_reg_sz(hk_icon, None, &icon_val, REG_SZ)?;
        unsafe { RegCloseKey(hk_icon) };

        let hk_inproc = create_hkcu_key(&format!(r"{}\InProcServer32", clsid_root))?;
        set_reg_sz(hk_inproc, None, r"%SystemRoot%\system32\shell32.dll", REG_EXPAND_SZ)?;
        set_reg_sz(hk_inproc, Some("ThreadingModel"), "Apartment", REG_SZ)?;
        unsafe { RegCloseKey(hk_inproc) };

        let hk_instance = create_hkcu_key(&format!(r"{}\Instance", clsid_root))?;
        set_reg_sz(hk_instance, Some("CLSID"), DELEGATE_CLSID, REG_SZ)?;
        unsafe { RegCloseKey(hk_instance) };

        let hk_bag = create_hkcu_key(&format!(r"{}\Instance\InitPropertyBag", clsid_root))?;
        set_reg_dword(hk_bag, "Attributes", 0x11)?;
        set_reg_sz(hk_bag, Some("TargetFolderPath"), &target_path, REG_EXPAND_SZ)?;
        unsafe { RegCloseKey(hk_bag) };

        let hk_sf = create_hkcu_key(&format!(r"{}\ShellFolder", clsid_root))?;
        set_reg_dword(hk_sf, "FolderValueFlags", 0x28)?;
        set_reg_dword(hk_sf, "Attributes", 0xF080_004D)?;
        unsafe { RegCloseKey(hk_sf) };

        let ns_key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{}",
            CLSID_GUID
        );
        let hk_ns = create_hkcu_key(&ns_key)?;
        set_reg_sz(hk_ns, None, APP_NAME, REG_SZ)?;
        unsafe { RegCloseKey(hk_ns) };

        let hk_hide = create_hkcu_key(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel",
        )?;
        set_reg_dword(hk_hide, CLSID_GUID, 1)?;
        unsafe { RegCloseKey(hk_hide) };

        notify_shell();
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = sync_dir;
        Ok(())
    }
}

pub fn unpin_from_explorer() -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
            KEY_WRITE,
        };

        unsafe {
            let ns_path = to_wide(&format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{}",
                CLSID_GUID
            ));
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, ns_path.as_ptr());

            let clsid_path = to_wide(&format!(r"Software\Classes\CLSID\{}", CLSID_GUID));
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, clsid_path.as_ptr());

            let mut hk_hide: HKEY = std::ptr::null_mut();
            let hide_path = to_wide(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel",
            );
            if RegOpenKeyExW(HKEY_CURRENT_USER, hide_path.as_ptr(), 0, KEY_WRITE, &mut hk_hide) == 0 {
                let val_name = to_wide(CLSID_GUID);
                let _ = RegDeleteValueW(hk_hide, val_name.as_ptr());
                RegCloseKey(hk_hide);
            }
        }
        notify_shell();
        Ok(())
    }

    #[cfg(not(windows))]
    {
        Ok(())
    }
}

pub fn ensure_drive_branding_if_mounted(sync_dir: &Path, letter: Option<char>) {
    #[cfg(windows)]
    {
        if let Some(ch) = letter {
            apply_drive_branding(ch, sync_dir);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (sync_dir, letter);
    }
}

pub fn pick_available_drive_letter() -> Option<char> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let mask = unsafe { GetLogicalDrives() };
        let preferred = ['L', 'X', 'Z', 'Y', 'W', 'V', 'U', 'T', 'S', 'R', 'Q', 'P', 'O', 'N', 'M'];
        for letter in preferred {
            let idx = (letter as u8 - b'A') as u32;
            if (mask & (1 << idx)) == 0 {
                return Some(letter);
            }
        }
        None
    }

    #[cfg(not(windows))]
    {
        None
    }
}

pub fn mount_virtual_drive(sync_dir: &Path, preferred: Option<char>) -> io::Result<char> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::DefineDosDeviceW;

        let letter = preferred
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase())
            .or_else(pick_available_drive_letter)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "Tidak ada huruf drive tersedia"))?;

        let device_name = to_wide(&format!("{}:", letter));
        let target_path = to_wide(&sync_dir.to_string_lossy());

        let ok = unsafe { DefineDosDeviceW(0, device_name.as_ptr(), target_path.as_ptr()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        apply_drive_branding(letter, sync_dir);
        Ok(letter)
    }

    #[cfg(not(windows))]
    {
        let _ = (sync_dir, preferred);
        Ok('L')
    }
}

pub fn unmount_virtual_drive(letter: char) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{DefineDosDeviceW, DDD_REMOVE_DEFINITION};

        let letter = letter.to_ascii_uppercase();
        let status = std::process::Command::new("subst")
            .args([format!("{}:", letter), "/D".to_string()])
            .status();
        remove_drive_branding(letter);
        if matches!(status, Ok(s) if s.success()) {
            return Ok(());
        }

        let device_name = to_wide(&format!("{}:", letter));
        let ok = unsafe {
            DefineDosDeviceW(DDD_REMOVE_DEFINITION, device_name.as_ptr(), std::ptr::null())
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = letter;
        Ok(())
    }
}

pub fn pick_available_host_drive_letter() -> Option<char> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
        let mask = unsafe { GetLogicalDrives() };
        let preferred = ['H', 'K', 'J', 'I', 'Y', 'Z', 'X', 'W', 'V', 'U'];
        for letter in preferred {
            let idx = (letter as u8 - b'A') as u32;
            if (mask & (1 << idx)) == 0 {
                return Some(letter);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn mount_host_webdav_drive(host_ip: &str, port: u16, sync_dir: &Path) -> io::Result<char> {
    #[cfg(windows)]
    {
        let letter = pick_available_host_drive_letter()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "Tidak ada huruf drive tersedia"))?;
        let url = format!("http://{}:{}/", host_ip, port);
        let status = std::process::Command::new("net")
            .args(["use", &format!("{}:", letter), &url, "/persistent:no"])
            .status()?;
        if !status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "Gagal memasang drive jaringan Host",
            ));
        }
        apply_drive_branding(letter, sync_dir);
        Ok(letter)
    }
    #[cfg(not(windows))]
    {
        let _ = (host_ip, port, sync_dir);
        Ok('H')
    }
}

pub fn unmount_host_webdav_drive(letter: char) -> io::Result<()> {
    #[cfg(windows)]
    {
        let letter = letter.to_ascii_uppercase();
        let _ = std::process::Command::new("net")
            .args(["use", &format!("{}:", letter), "/delete", "/y"])
            .status();
        remove_drive_branding(letter);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = letter;
        Ok(())
    }
}

pub fn ensure_network_ready() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        if let Ok(exe) = std::env::current_exe() {
            let exe_str = exe.to_string_lossy().to_string();
            // Remove old rule with same name first to avoid duplicates when exe path changes, then add allow rule.
            let _ = std::process::Command::new("netsh")
                .args(["advfirewall", "firewall", "delete", "rule", "name=LANBox"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = std::process::Command::new("netsh")
                .args([
                    "advfirewall",
                    "firewall",
                    "add",
                    "rule",
                    "name=LANBox",
                    "dir=in",
                    "action=allow",
                    &format!("program={}", exe_str),
                    "profile=any",
                    "enable=yes",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }

        // Explicit port rules (independent of exe path/rename) for LAN discovery, transfer, and WebDAV.
        for (name, proto, port) in [
            ("LANBox-UDP-47830", "UDP", "47830"),
            ("LANBox-TCP-47831", "TCP", "47831"),
            ("LANBox-DAV-47832", "TCP", "47832"),
        ] {
            let _ = std::process::Command::new("netsh")
                .args(["advfirewall", "firewall", "delete", "rule", &format!("name={}", name)])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = std::process::Command::new("netsh")
                .args([
                    "advfirewall",
                    "firewall",
                    "add",
                    "rule",
                    &format!("name={}", name),
                    "dir=in",
                    "action=allow",
                    &format!("protocol={}", proto),
                    &format!("localport={}", port),
                    "profile=any",
                    "enable=yes",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }

        // Enable and start Windows WebClient service for Explorer WebDAV Host browsing (Win 7/10/11).
        let _ = std::process::Command::new("sc")
            .args(["config", "WebClient", "start=", "auto"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = std::process::Command::new("sc")
            .args(["start", "WebClient"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

pub fn set_auto_startup(enabled: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ,
        };
        let run_subkey = r"Software\Microsoft\Windows\CurrentVersion\Run";
        if enabled {
            let exe = std::env::current_exe()?;
            let cmd = format!("\"{}\" --headless", exe.to_string_lossy());
            let hk = create_hkcu_key(run_subkey)?;
            let res = set_reg_sz(hk, Some(APP_NAME), &cmd, REG_SZ);
            unsafe { RegCloseKey(hk) };
            res
        } else {
            let mut hk: HKEY = std::ptr::null_mut();
            let wide_key = to_wide(run_subkey);
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide_key.as_ptr(), 0, KEY_WRITE, &mut hk) } == 0 {
                let wide_val = to_wide(APP_NAME);
                unsafe {
                    let _ = RegDeleteValueW(hk, wide_val.as_ptr());
                    RegCloseKey(hk);
                }
            }
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

pub fn open_in_explorer(target: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(target)
            .spawn()?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = target;
        Ok(())
    }
}
