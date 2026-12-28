//! What only Windows can answer. All unsafe code is here, each call behind a safe function.
#![allow(unsafe_code)]

use crate::wire::{Monitor, Power};
use anyhow::{Result, bail, ensure};
use std::{
    ffi::OsStr,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    process::Command,
    ptr::{null, null_mut},
    sync::mpsc,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0},
    Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW},
    System::{
        Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, PowerGetActiveScheme,
            PowerReadFriendlyName, SYSTEM_POWER_STATUS, SetThreadExecutionState,
        },
        Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW},
        StationsAndDesktops::{CloseDesktop, DESKTOP_SWITCHDESKTOP, OpenInputDesktop},
        Threading::{CreateMutexW, GetExitCodeProcess, INFINITE, WaitForSingleObject},
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
            MB_YESNO, MSG, MessageBoxW, SW_HIDE, SetTimer, TranslateMessage,
        },
    },
};

const TITLE: &str = "Winbench";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Show something, and wait until it is closed.
pub fn say(text: &str) {
    let (text, title) = (wide(text), wide(TITLE));
    // SAFETY: both strings end with a zero and outlive the call.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST) };
}

/// Ask something that has yes or no for an answer.
pub fn ask(text: &str) -> bool {
    let (text, title) = (wide(text), wide(TITLE));
    // SAFETY: as in `say`.
    unsafe {
        MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST) == IDYES
    }
}

pub fn sharp_text() {
    // SAFETY: the call takes a constant. If it fails, text is a little blurred.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Be the only Winbench. This waits for one that is closing. The claim lasts as long as this thread.
pub fn only_one(wait: Duration) -> bool {
    let name = wide("Local\\Winbench");
    let wait = u32::try_from(wait.as_millis()).unwrap_or(INFINITE);
    // SAFETY: the name ends with a zero. The handle stays open on purpose, for as long as the program runs.
    let got = unsafe { WaitForSingleObject(CreateMutexW(null(), 0, name.as_ptr()), wait) };
    got == WAIT_OBJECT_0 || got == WAIT_ABANDONED
}

/// Handle what Windows sends to this thread, and call `each` after every message and at least once a second.
pub fn messages(mut each: impl FnMut() -> bool) -> Result<()> {
    // SAFETY: a timer without a window or function only sends messages to this thread.
    ensure!(unsafe { SetTimer(null_mut(), 0, 1000, None) } != 0, "could not make a timer");
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is valid for writing, and for reading once GetMessageW has filled it.
        unsafe {
            if GetMessageW(&mut message, null_mut(), 0, 0) <= 0 {
                return Ok(());
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if !each() {
            return Ok(());
        }
    }
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

pub fn starts_at_login() -> bool {
    let (key, name) = (wide(RUN), wide(TITLE));
    // SAFETY: the strings end with a zero, and a null buffer asks only whether the value is there.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == 0 }
}

/// Start `program` whenever this user logs in, or no longer.
pub fn start_at_login(program: Option<&OsStr>) -> Result<()> {
    let (key, name) = (wide(RUN), wide(TITLE));
    let Some(program) = program else {
        // SAFETY: the strings end with a zero.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        return Ok(());
    };
    let mut quoted = std::ffi::OsString::from("\"");
    quoted.push(program);
    quoted.push("\"");
    let value = wide(quoted);
    let size = u32::try_from(value.len() * 2)?;
    // SAFETY: the strings end with a zero, and `size` is that of `value` in bytes.
    let error = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), size) };
    ensure!(error == 0, "Windows did not keep the setting (error {error})");
    Ok(())
}

fn netsh(arguments: &[&str]) -> bool {
    const NO_WINDOW: u32 = 0x0800_0000;
    Command::new("netsh").args(arguments).creation_flags(NO_WINDOW).output().is_ok_and(|o| o.status.success())
}

/// Whether the firewall has a rule for Winbench.
pub fn let_through() -> bool {
    netsh(&["advfirewall", "firewall", "show", "rule", "name=Winbench"])
}

/// Add that rule, for computers on the same network only. Windows asks the user.
pub fn let_me_through(program: &str) -> Result<()> {
    elevated(&format!(
        "advfirewall firewall add rule name=\"{TITLE}\" dir=in action=allow program=\"{program}\" protocol=udp \
         localport={},{} remoteip=localsubnet profile=any",
        crate::wire::PORT,
        crate::find::PORT,
    ))
}

pub fn no_longer_through() -> Result<()> {
    elevated(&format!("advfirewall firewall delete rule name=\"{TITLE}\""))
}

fn elevated(arguments: &str) -> Result<()> {
    let (verb, file, arguments) = (wide("runas"), wide("netsh.exe"), wide(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>())?,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: arguments.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: the strings end with a zero and outlive the call, and `info` has its size.
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        bail!("Windows did not allow it");
    }
    let mut code = 1;
    // SAFETY: the handle is open until it is closed here, once.
    unsafe {
        WaitForSingleObject(info.hProcess, 30_000);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    ensure!(code == 0, "netsh failed ({code})");
    Ok(())
}

/// The main monitor, where Chrome opens.
pub fn monitor() -> Option<Monitor> {
    let mut mode = DEVMODEW { dmSize: u16::try_from(size_of::<DEVMODEW>()).ok()?, ..Default::default() };
    // SAFETY: `mode` has its size, and no name means the main monitor.
    let found = unsafe { EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut mode) } != 0;
    found.then_some(Monitor { width: mode.dmPelsWidth, height: mode.dmPelsHeight, hz: mode.dmDisplayFrequency })
}

pub fn power() -> Option<Power> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is valid for writing.
    let known = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    let plugged_in = match status.ACLineStatus {
        0 if known => Some(false),
        1 if known => Some(true),
        _ => None,
    };
    Some(Power { plugged_in, plan: plan() })
}

/// The name of the power plan, such as Balanced.
fn plan() -> Option<String> {
    let mut scheme = null_mut();
    let mut name = [0u16; 256];
    let mut size = u32::try_from(size_of_val(&name)).ok()?;
    // SAFETY: Windows gives a scheme that is freed here, once, and `size` is that of `name` in bytes.
    let read = unsafe {
        if PowerGetActiveScheme(null_mut(), &mut scheme) != 0 {
            return None;
        }
        let error = PowerReadFriendlyName(null_mut(), scheme, null(), null(), name.as_mut_ptr().cast(), &mut size);
        LocalFree(scheme.cast());
        error == 0
    };
    read.then(|| String::from_utf16_lossy(&name).trim_end_matches('\0').to_owned())
}

/// Whether the lock screen, or a question of Windows itself, is in front.
pub fn locked() -> bool {
    // SAFETY: the handle is closed here, once, if there is one.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_SWITCHDESKTOP);
        if desktop.is_null() {
            return true;
        }
        CloseDesktop(desktop);
    }
    false
}

/// Keeps the screen on for as long as it is held.
pub struct Awake(#[allow(dead_code)] mpsc::Sender<()>);

pub fn awake() -> Awake {
    let (hold, held) = mpsc::channel::<()>();
    // Windows remembers this for a thread, so one waits here until the other end is dropped.
    std::thread::spawn(move || {
        // SAFETY: the calls take constants.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        let _ = held.recv();
        // SAFETY: as above.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    });
    Awake(hold)
}
