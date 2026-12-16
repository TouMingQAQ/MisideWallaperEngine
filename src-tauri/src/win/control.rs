//! Windows 控制面：系统状态（全屏 / 电池 / 前台）、进程音量与静音、进程挂起、
//! 内存占用、开机自启。
//!
//! 这里的每件事都是「宿主能对外部 exe 做的事」：Unity 程序本身没有控制接口，
//! 所以音量走 WASAPI 会话音量、暂停走 `NtSuspendProcess`、尺寸走启动参数。

use std::ffi::c_void;
use std::sync::Mutex;

use serde::Serialize;
use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, MAX_PATH, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

use super::desktop;
use crate::prefs::Settings;

/// 开机自启在注册表 `Run` 键下的值名。
pub const AUTOSTART_VALUE: &str = "miside-wallpaper-engine";
const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 一次系统状态采样（`wp://monitor` 事件的负载）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemState {
    /// 按当前算法判定：有可见应用盖住了参与暂停检测的显示器。
    pub covered: bool,
    /// 参与暂停检测的显示器上有普通应用处于前台。
    pub foreground_app: bool,
    /// 正在用电池。
    pub on_battery: bool,
    /// 电池已进入节能模式（Battery Saver）。
    pub on_battery_saver: bool,
    /// 桌面当前是前台（输入转发只在这时候开闸）。
    pub desktop_foreground: bool,
}

/// 采样一次系统状态。
pub fn system_state(settings: &Settings) -> SystemState {
    let desktop_foreground = desktop::is_desktop_foreground();
    let foreground = unsafe { GetForegroundWindow() };
    let targets = pause_targets(settings, &desktop::monitors());
    let foreground_on_target = !desktop_foreground
        && desktop::monitor_of_window(foreground)
            .is_some_and(|monitor| targets.contains(&monitor.rect()));
    SystemState {
        covered: monitor_covered(
            settings,
            &targets,
            foreground,
            desktop_foreground,
            foreground_on_target,
        ),
        foreground_app: foreground_on_target && foreground_is_app(foreground),
        on_battery: is_on_battery(),
        on_battery_saver: is_battery_saver_on(),
        desktop_foreground,
    }
}

fn pause_targets(settings: &Settings, monitors: &[desktop::MonitorInfo]) -> Vec<RECT> {
    match settings.pause_monitor_scope.as_str() {
        "selected" => monitors
            .iter()
            .filter(|monitor| settings.pause_monitor_names.contains(&monitor.name))
            .map(desktop::MonitorInfo::rect)
            .collect(),
        "all" => monitors.iter().map(desktop::MonitorInfo::rect).collect(),
        _ => {
            if let Some(monitor) = monitors
                .iter()
                .find(|monitor| monitor.index == settings.monitor_index)
            {
                vec![monitor.rect()]
            } else {
                // 全屏铺设，或者目标显示器已断开时，壁纸铺在整个虚拟桌面。
                monitors.iter().map(desktop::MonitorInfo::rect).collect()
            }
        }
    }
}

/// 在参与检测的显示器中，任意一块被遮挡就算命中。
///
/// 对齐 Lively 的 `ProcessMonitorAlgorithm`：
/// * `gamemode` —— 用系统独占全屏状态识别游戏，用前台窗口定位显示器；
/// * `foreground` —— 只看前台窗口，它最大化或盖满 ≥95% 目标屏才算；
/// * `all` —— 任一可见窗口最大化或盖满 ≥95% 目标屏就算；
/// * `grid`（默认）—— 多个窗口**拼起来**盖满 ≥95% 才算（把两个半屏窗口也认定为遮挡）。
///   单窗口、或任意窗口最大化时同样直接算覆盖。
///
/// 桌面已经是前台时永远不算被遮挡。无边框全屏游戏在 Alt+Tab / Win+D 回到桌面后，
/// 它的窗口通常仍然满足 `IsWindowVisible`，只是被桌面盖在了下面；如果继续把它算进
/// 覆盖面积，壁纸就会一直保持暂停，直到游戏进程退出。这正是“切回桌面后壁纸卡死、
/// 重启壁纸也没用，关掉游戏才恢复”的根因。
fn monitor_covered(
    settings: &Settings,
    targets: &[RECT],
    foreground: HWND,
    desktop_foreground: bool,
    foreground_on_target: bool,
) -> bool {
    if desktop_foreground || targets.is_empty() {
        return false;
    }
    match settings.pause_algorithm.as_str() {
        "gamemode" => foreground_on_target && gamemode_fullscreen(),
        "foreground" => {
            window_is_app_candidate(foreground)
                && window_bounds(foreground).is_some_and(|window| {
                    targets
                        .iter()
                        .any(|&target| window_covers_target(window, target))
                })
        }
        "all" => visible_app_windows().iter().any(|&window| {
            targets
                .iter()
                .any(|&target| window_covers_target(window, target))
        }),
        // grid 与任何未知值都走网格拼接
        _ => {
            let windows = visible_app_windows();
            targets
                .iter()
                .any(|&target| windows_covered_by_grid(&windows, target))
        }
    }
}

/// 覆盖阈值：窗口（或其拼合）盖住目标显示器的这个比例，就算「挡住了」。
const COVER_THRESHOLD: f32 = 0.95;
/// 网格边长（像素），与 Lively 默认一致。
const GRID_TILE: i32 = 50;

/// 枚举所有「可见的普通应用窗口」——排除桌面层、壁纸自己、宿主自己、工具窗、被 DWM cloak 的窗口。
fn visible_app_windows() -> Vec<WindowBounds> {
    unsafe extern "system" fn callback(window: HWND, data: LPARAM) -> windows::core::BOOL {
        let out = &mut *(data.0 as *mut Vec<WindowBounds>);
        if window_is_app_candidate(window) {
            out.extend(window_bounds(window));
        }
        windows::core::BOOL(1)
    }

    let mut out: Vec<WindowBounds> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(callback),
            LPARAM(&mut out as *mut Vec<WindowBounds> as isize),
        );
    }
    out
}

/// 这个窗口是不是值得参与「遮挡判定」的普通应用窗口。
fn window_is_app_candidate(window: HWND) -> bool {
    unsafe {
        if window.is_invalid() {
            return false;
        }
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return false;
        }
        // 无标题的窗口多是隐藏/辅助窗口，不算
        if GetWindowTextLengthW(window) == 0 {
            return false;
        }
        let ex_style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        // 被 DWM cloak 的窗口（虚拟桌面切走、被系统隐藏）实际不可见
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
        // 桌面层 / 壁纸自己 / 宿主自己都不算
        if desktop::is_desktop_window(window) || desktop::is_wallpaper_window(window) {
            return false;
        }
        // 任务栏 / 开始菜单 / 任务视图等外壳窗口也不算「盖住屏幕的应用」
        if desktop::is_shell_window(window) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        pid != 0 && pid != std::process::id()
    }
}

#[derive(Clone, Copy)]
struct WindowBounds {
    rect: RECT,
    maximized: bool,
}

fn window_bounds(window: HWND) -> Option<WindowBounds> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(window, &mut rect) }.ok()?;
    Some(WindowBounds {
        rect,
        maximized: unsafe { IsZoomed(window) }.as_bool(),
    })
}

/// 单个窗口是否「盖住了目标显示器」：最大化且覆盖目标主要区域，或与目标的重叠 ≥95%。
fn window_covers_target(window: WindowBounds, target: RECT) -> bool {
    let threshold = if window.maximized { 0.5 } else { COVER_THRESHOLD };
    intersects_ratio(window.rect, target) >= threshold
}

/// 多个窗口「拼起来」盖住目标显示器的比例是否达到阈值（网格并集法）。
fn windows_covered_by_grid(windows: &[WindowBounds], target: RECT) -> bool {
    let width = target.right - target.left;
    let height = target.bottom - target.top;
    if width <= 0 || height <= 0 {
        return false;
    }
    let cols = ((width + GRID_TILE - 1) / GRID_TILE).max(1);
    let rows = ((height + GRID_TILE - 1) / GRID_TILE).max(1);
    let total = cols * rows;
    let mut covered = vec![false; total as usize];
    let mut covered_count: i32 = 0;

    for &window in windows {
        // 单窗口就盖满、或最大化窗口落在目标屏上：直接算覆盖
        if window_covers_target(window, target) {
            return true;
        }
        // 先裁到目标屏，避免相邻屏上的窗口因负数整除被计入边缘格子。
        let rect = window.rect;
        let left = rect.left.max(target.left);
        let top = rect.top.max(target.top);
        let right = rect.right.min(target.right);
        let bottom = rect.bottom.min(target.bottom);
        if left >= right || top >= bottom {
            continue;
        }
        let x0 = (left - target.left) / GRID_TILE;
        let x1 = (right - target.left - 1) / GRID_TILE;
        let y0 = (top - target.top) / GRID_TILE;
        let y1 = (bottom - target.top - 1) / GRID_TILE;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let index = (y * cols + x) as usize;
                if !covered[index] {
                    covered[index] = true;
                    covered_count += 1;
                    if (total - covered_count) as f32 / total as f32 <= 1.0 - COVER_THRESHOLD {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 窗口矩形与目标矩形重叠面积占目标面积的比例（0..=1）。
fn intersects_ratio(window: RECT, target: RECT) -> f32 {
    let overlap_w = (window.right.min(target.right) - window.left.max(target.left)).max(0) as f32;
    let overlap_h = (window.bottom.min(target.bottom) - window.top.max(target.top)).max(0) as f32;
    let target_area = (target.right - target.left) as f32 * (target.bottom - target.top) as f32;
    if target_area <= 0.0 {
        return 0.0;
    }
    (overlap_w * overlap_h) / target_area
}

/// 独占全屏游戏（`gamemode` 算法）：只信任系统的 D3D 全屏通知状态。
fn gamemode_fullscreen() -> bool {
    unsafe {
        matches!(
            SHQueryUserNotificationState(),
            Ok(QUNS_RUNNING_D3D_FULL_SCREEN)
        )
    }
}

/// 前台是不是一个普通应用（非桌面、非壁纸、非宿主、非任务栏/开始菜单等外壳 UI）。
fn foreground_is_app(foreground: HWND) -> bool {
    unsafe {
        if foreground.is_invalid() {
            return false;
        }
        if desktop::is_wallpaper_window(foreground) {
            return false;
        }
        // 关键：任务栏 / 开始菜单 / 任务视图 / 桌面图标等外壳窗口出现在前台，
        // 不代表「有应用在运行」。否则点桌面/任务栏就会误触发 pauseWhenForeground。
        if desktop::is_shell_window(foreground) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(foreground, Some(&mut pid));
        pid != 0 && pid != std::process::id()
    }
}

/// 是否正在用电池（台式机 / 查不到时为 false）。
pub fn is_on_battery() -> bool {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_err() {
            return false;
        }
        // ACLineStatus: 0 = 电池供电，1 = 接市电，255 = 未知
        status.ACLineStatus == 0
    }
}

/// 电池是否进入节能模式（Battery Saver）。
pub fn is_battery_saver_on() -> bool {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_err() {
            return false;
        }
        // SystemStatusFlag: 1 = 节能模式开启（Windows 10+）
        status.SystemStatusFlag == 1
    }
}

/// 进程占用的物理内存（MB，取不到返回 0）。
pub fn process_memory_mb(pid: u32) -> f32 {
    if pid == 0 {
        return 0.0;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return 0.0;
        };
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let ok = GetProcessMemoryInfo(
            handle,
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if ok.is_ok() {
            counters.WorkingSetSize as f32 / 1024.0 / 1024.0
        } else {
            0.0
        }
    }
}

/* -------------------------------------------------------- 进程挂起 / 恢复 */

type NtProcessFn = unsafe extern "system" fn(*mut c_void) -> i32;

/// 记住已经查过的 ntdll 函数指针，避免每次挂起都重新找一遍。
static NT_SUSPEND: Mutex<Option<usize>> = Mutex::new(None);
static NT_RESUME: Mutex<Option<usize>> = Mutex::new(None);

fn nt_process_function(name: &str, cache: &Mutex<Option<usize>>) -> Option<NtProcessFn> {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(address) = *guard {
        return Some(unsafe { std::mem::transmute::<usize, NtProcessFn>(address) });
    }
    unsafe {
        let module = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let name = std::ffi::CString::new(name).ok()?;
        let proc = GetProcAddress(module, windows::core::PCSTR(name.as_ptr() as *const u8))?;
        let address = proc as usize;
        *guard = Some(address);
        Some(std::mem::transmute::<usize, NtProcessFn>(address))
    }
}

/// 挂起整个进程（壁纸的「暂停」）。
pub fn suspend_process(pid: u32) -> Result<(), String> {
    let Some(function) = nt_process_function("NtSuspendProcess", &NT_SUSPEND) else {
        return Err("这个系统上找不到 NtSuspendProcess，无法暂停壁纸".to_string());
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SUSPEND_RESUME, false, pid)
            .map_err(|e| format!("打开进程 {pid} 失败：{e}"))?;
        let status = function(handle.0);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if status >= 0 {
            Ok(())
        } else {
            Err(format!("挂起进程 {pid} 失败：NTSTATUS {status:#x}"))
        }
    }
}

/// 恢复整个进程。
pub fn resume_process(pid: u32) -> Result<(), String> {
    let Some(function) = nt_process_function("NtResumeProcess", &NT_RESUME) else {
        return Err("这个系统上找不到 NtResumeProcess，无法恢复壁纸".to_string());
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SUSPEND_RESUME, false, pid)
            .map_err(|e| format!("打开进程 {pid} 失败：{e}"))?;
        let status = function(handle.0);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if status >= 0 {
            Ok(())
        } else {
            Err(format!("恢复进程 {pid} 失败：NTSTATUS {status:#x}"))
        }
    }
}

/* ------------------------------------------------------------ 会话音量 */

/// 在默认播放设备的所有音频会话里找这个进程，设置音量 / 静音。
///
/// 返回 `Ok(false)` 表示进程当前没有音频会话（还没出声），调用方可以稍后重试 ——
/// 这不是错误，Unity 壁纸在播放第一段音频之前确实没有会话。
pub fn set_process_volume(
    pid: u32,
    volume: Option<f32>,
    muted: Option<bool>,
) -> Result<bool, String> {
    if pid == 0 {
        return Ok(false);
    }
    unsafe {
        // 采集线程与命令线程都可能进来，用 MTA：重复初始化返回 S_FALSE / RPC_E_CHANGED_MODE 都无害
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("创建音频设备枚举器失败：{e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("获取默认播放设备失败：{e}"))?;
        let manager: IAudioSessionManager2 = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("打开音频会话管理器失败：{e}"))?;
        let sessions = manager
            .GetSessionEnumerator()
            .map_err(|e| format!("枚举音频会话失败：{e}"))?;
        let count = sessions
            .GetCount()
            .map_err(|e| format!("读取会话数失败：{e}"))?;

        let mut touched = false;
        for index in 0..count {
            let Ok(control) = sessions.GetSession(index) else {
                continue;
            };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            if control2.GetProcessId().unwrap_or(0) != pid {
                continue;
            }
            let Ok(volume_control) = control.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            if let Some(level) = volume {
                volume_control
                    .SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null())
                    .map_err(|e| format!("设置音量失败：{e}"))?;
            }
            if let Some(flag) = muted {
                volume_control
                    .SetMute(flag, std::ptr::null())
                    .map_err(|e| format!("设置静音失败：{e}"))?;
            }
            touched = true;
        }
        Ok(touched)
    }
}

/* -------------------------------------------------------------- 开机自启 */

fn exe_path() -> Option<String> {
    let mut buffer = vec![0u16; MAX_PATH as usize];
    let length =
        unsafe { windows::Win32::System::LibraryLoader::GetModuleFileNameW(None, &mut buffer) };
    if length == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..length as usize]))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 打开（必要时创建）自启键。
unsafe fn open_run_key(create: bool) -> Result<HKEY, String> {
    let mut key = HKEY::default();
    let path = wide(AUTOSTART_KEY);
    if create {
        let result = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            None,
            &mut key,
            None,
        );
        if result.is_err() {
            return Err(format!("打开注册表自启键失败：{result:?}"));
        }
    } else {
        let result = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        );
        if result.is_err() {
            return Err("读取注册表自启键失败".to_string());
        }
    }
    Ok(key)
}

/// 打开 / 关闭开机自启，返回设置后的状态。
pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    let Some(exe) = exe_path() else {
        return Err("取不到自身程序路径，无法设置开机自启".to_string());
    };
    unsafe {
        let key = open_run_key(true)?;
        let name = wide(AUTOSTART_VALUE);
        if enabled {
            // 带引号，路径里有空格也不会被当成参数分隔
            let command = format!("\"{exe}\"");
            let value = wide(&command);
            let bytes = std::slice::from_raw_parts(
                value.as_ptr() as *const u8,
                value.len() * std::mem::size_of::<u16>(),
            );
            let result = RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes));
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
            if result.is_err() {
                return Err(format!("写入开机自启失败：{result:?}"));
            }
        } else {
            let result = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
            // 值本来就不在，按「已经关掉」处理
            if result.is_err() {
                return Ok(false);
            }
        }
    }
    Ok(enabled)
}

/// 当前是否已经开启开机自启（比对注册表里的路径是不是自己）。
pub fn autostart_enabled() -> bool {
    let Some(exe) = exe_path() else {
        return false;
    };
    unsafe {
        let Ok(key) = open_run_key(false) else {
            return false;
        };
        let name = wide(AUTOSTART_VALUE);
        let mut kind = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
        let mut size: u32 = 0;
        let probe = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if probe.is_err() || size == 0 {
            let _ = windows::Win32::System::Registry::RegCloseKey(key);
            return false;
        }
        let mut buffer = vec![0u8; size as usize];
        let read = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = windows::Win32::System::Registry::RegCloseKey(key);
        if read.is_err() {
            return false;
        }
        let text = String::from_utf16_lossy(
            &buffer[..size as usize]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|code| *code != 0)
                .collect::<Vec<u16>>(),
        );
        text.trim_matches('"').eq_ignore_ascii_case(&exe)
    }
}

/// 当前前台窗口（给日志 / 调试用）。
pub fn foreground_window() -> HWND {
    unsafe { GetForegroundWindow() }
}

/// 进程访问权限的辅助函数：确认某个 PID 还活着。
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        match OpenProcess(
            PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0),
            false,
            pid,
        ) {
            Ok(handle) => {
                let mut code = 0u32;
                let ok = windows::Win32::System::Threading::GetExitCodeProcess(handle, &mut code)
                    .is_ok();
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                ok && code == 259 // STILL_ACTIVE
            }
            Err(_) => false,
        }
    }
}

/// 取某个进程的可执行文件全路径（拿不到返回 `None`）。
///
/// 用来判断"记录在案的那个 PID 现在还是不是当初我们启动的那个壁纸" —— PID 会被系统复用，
/// 只凭 PID 就去杀进程是有风险的。
pub fn process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    use windows::core::PWSTR;
    use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_FORMAT};
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; 1024];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if ok {
            Some(String::from_utf16_lossy(&buffer[..size as usize]))
        } else {
            None
        }
    }
}

/// 按 PID 结束一个进程（没有 `Child` 句柄时用，比如清理上次运行留下的壁纸）。
pub fn terminate_process(pid: u32) -> Result<(), String> {
    if pid == 0 {
        return Ok(());
    }
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, pid)
            .map_err(|e| format!("打开进程 {pid} 失败：{e}"))?;
        let result = windows::Win32::System::Threading::TerminateProcess(handle, 1);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        match result {
            Ok(()) => Ok(()),
            Err(err) => Err(format!("结束进程 {pid} 失败：{err}")),
        }
    }
}

/// 两个路径是不是同一个可执行文件（大小写不敏感，忽略路径分隔符差异）。
pub fn same_executable(left: &str, right: &str) -> bool {
    let clean = |value: &str| value.replace('/', "\\").to_lowercase();
    !left.is_empty() && clean(left) == clean(right)
}

/* ------------------------------------------------------- 进程守卫（Job） */

/// 「宿主没了，壁纸也得跟着走」——把子进程放进一个设了
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object。
///
/// 这是治「取消挂载后壁纸不消失」的正解：宿主无论以什么方式结束
/// （正常退出、崩溃、被任务管理器强杀），内核都会在 Job 句柄关闭时把子进程一起结束，
/// 不会留下一个还挂在桌面层上、用户点「停止」也摘不掉的孤儿窗口。
pub struct KillOnCloseJob(windows::Win32::Foundation::HANDLE);

// 句柄由本结构体独占，仅用于 AssignProcessToJobObject。
unsafe impl Send for KillOnCloseJob {}

impl KillOnCloseJob {
    /// 创建一个「句柄关闭即杀子进程」的 Job。
    pub fn create() -> Option<Self> {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_ok();
            if ok {
                Some(Self(job))
            } else {
                let _ = windows::Win32::Foundation::CloseHandle(job);
                None
            }
        }
    }

    /// 把已经启动的进程塞进这个 Job。
    ///
    /// 失败不算致命：老系统上可能不允许嵌套 Job，那就退回"退出时主动杀 + 启动时清理孤儿"。
    pub fn assign(&self, pid: u32) -> Result<(), String> {
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };
        unsafe {
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
                .map_err(|e| format!("打开进程 {pid} 失败：{e}"))?;
            let result = AssignProcessToJobObject(self.0, process);
            let _ = windows::Win32::Foundation::CloseHandle(process);
            result.map_err(|e| format!("把进程 {pid} 加入 Job 失败：{e}"))
        }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// 让 `s!` 宏在非 Windows 分支也不至于被判定为未使用。
#[allow(dead_code)]
fn _unused() {
    let _ = s!("miside-wallpaper-engine");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_a_can_pause_wallpaper_on_screen_b_when_in_scope() {
        let screen_a = desktop::MonitorInfo {
            index: 0,
            name: "A".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            primary: true,
            scale_factor: 1.0,
        };
        let screen_b = desktop::MonitorInfo {
            index: 1,
            name: "B".into(),
            x: -1920,
            y: 200,
            primary: false,
            ..screen_a.clone()
        };
        let windows = [WindowBounds {
            rect: screen_a.rect(),
            maximized: true,
        }];
        let monitors = [screen_a, screen_b];
        let mut settings = Settings {
            monitor_index: 1,
            ..Settings::default()
        };
        let check = |settings: &Settings, monitors: &[desktop::MonitorInfo], expected| {
            let targets = pause_targets(settings, monitors);
            // 前台判定按窗口所在屏，遮挡判定按各屏的覆盖率。
            assert_eq!(targets.contains(&windows[0].rect), expected);
            assert_eq!(
                targets
                    .iter()
                    .any(|&target| windows_covered_by_grid(&windows, target)),
                expected
            );
        };
        check(&settings, &monitors, false);

        settings.monitor_index = -1;
        check(&settings, &monitors, true);

        settings.monitor_index = 1;
        settings.pause_monitor_scope = "all".into();
        check(&settings, &monitors, true);

        settings.pause_monitor_scope = "selected".into();
        settings.pause_monitor_names = vec!["B".into()];
        check(&settings, &monitors, false);
        settings.pause_monitor_names = vec!["A".into()];
        check(&settings, &monitors, true);
        assert!(pause_targets(&settings, &monitors[1..]).is_empty());
    }

    #[test]
    fn desktop_foreground_never_counts_as_screen_coverage() {
        for algorithm in ["grid", "foreground", "all", "gamemode"] {
            let settings = Settings {
                pause_algorithm: algorithm.to_string(),
                ..Settings::default()
            };
            assert!(
                !monitor_covered(
                    &settings,
                    &[RECT {
                        right: 1920,
                        bottom: 1080,
                        ..RECT::default()
                    }],
                    HWND::default(),
                    true,
                    true,
                ),
                "{algorithm} 不应在桌面已经回到前台时继续判定为被遮挡"
            );
        }
    }
}
