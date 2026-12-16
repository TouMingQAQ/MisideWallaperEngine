//! WorkerW 桌面层：发现壁纸层、把外部 exe 的窗口挂上去、算几何、列显示器。
//!
//! 关键点（都是踩过的坑）：
//! * WorkerW 不是一直都在，先给 Progman 发 `0x052C` 让它把图层生出来；
//! * Windows 11 24H2 起 WorkerW 变成 Progman 的**子窗口**，不再与 `SHELLDLL_DefView` 平级，
//!   两条路都要试；
//! * `SetParent` 之后窗口坐标变成相对**父窗口客户区**，必须换算，否则壁纸会跑到屏幕外；
//! * 挂上去的窗口要去掉标题栏 / 边框 / `WS_EX_APPWINDOW`，否则任务栏和 Alt-Tab 里会多一个条目。

use std::ffi::c_void;
use std::sync::Mutex;

use serde::Serialize;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, MonitorFromWindow, ReleaseDC,
    ScreenToClient, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HDC, HGDIOBJ, HMONITOR, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor, GetDpiForSystem,
    GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetAncestor, GetClassNameW, GetClientRect,
    GetForegroundWindow, GetGUIThreadInfo, GetParent, GetShellWindow, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsChild,
    IsHungAppWindow, IsIconic, IsWindow,
    IsWindowVisible, SendMessageTimeoutW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GA_ROOT, GUITHREADINFO, GWL_EXSTYLE, GWL_STYLE, HWND_TOP, SMTO_ABORTIFHUNG, SMTO_NORMAL,
    SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_SHOW, SW_SHOWNOACTIVATE, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};

// `windows` crate 把 `PrintWindow` 的元数据归到了 `Win32::Storage::Xps` 下（元数据归类如此），
// 为了一个符号去打开整个 Xps feature 不划算 —— 它本来就是 user32 的导出，自己声明即可。
#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: HWND, hdc: HDC, nflags: u32) -> BOOL;
}

/// `PRINT_WINDOW_FLAGS` 的取值：让 DirectComposition 的内容也参与绘制。
const PW_RENDERFULLCONTENT: u32 = 2;

/// 让 Progman 生成 WorkerW 的私有消息。
const WM_SPAWN_WORKER: u32 = 0x052C;

/// 一个显示器的信息（契约 2.5）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub index: i32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    pub scale_factor: f32,
}

impl MonitorInfo {
    pub fn rect(&self) -> RECT {
        RECT {
            left: self.x,
            top: self.y,
            right: self.x + self.width,
            bottom: self.y + self.height,
        }
    }
}

/// 记录上一次挂载的窗口，供重挂时判断。
static ATTACHED: Mutex<Option<isize>> = Mutex::new(None);

/// 挂载时最终选定的那个 WorkerW。**挂上之后就以它为准**，不再每帧重新 `find_worker_w()`。
///
/// 这是修复「点显示桌面/回主界面后壁纸在多个 WorkerW 之间反复重挂、缩成左上角」的关键：
/// 机器上可能存在多个 WorkerW，每次解析都可能挑到不同的那个，于是窗口被反复 SetParent。
/// 存住一次性选定的句柄后，只有它被销毁（explorer 重启等）才会重新解析。
static ATTACHED_WORKER: Mutex<Option<isize>> = Mutex::new(None);

fn last_error(context: &str) -> String {
    let code = unsafe { GetLastError() };
    format!("{context} 失败（Win32 错误 {}）", code.0)
}

/// `FindWindowExW` 的薄包装：窗口名一律传空，只按类名找。
fn find_ex(parent: Option<HWND>, after: Option<HWND>, class: PCWSTR) -> HWND {
    unsafe { FindWindowExW(parent, after, class, PCWSTR::null()).unwrap_or_default() }
}

/* ------------------------------------------------------------- WorkerW */

/// 找到桌面壁纸层（WorkerW）。找不到时返回 `None`，调用方可以过一会儿再试。
///
/// 注意：Win10/11 上可能同时存在**多个** WorkerW（桌面图标层那个、壁纸层那个，以及 Win11
/// raised desktop 里挂在 `Progman` 下的那个）。如果每次都随便挑一个，壁纸会被在几个 WorkerW
/// 之间来回 `SetParent`，导致闪烁甚至画面重排。实测（2560×1440 机器）就出现过：点"显示桌面/
/// 回主界面"时，壁纸窗口的父窗口在一个可见 WorkerW（0x10f15ec）和一个隐藏 WorkerW
/// （0x20a19b0）之间来回横跳，Unity 每次重排后把画面缩成一小块贴在左上角。
///
/// 所以这里收集全部候选，**优先选可见、面积最大（覆盖屏幕）的那个**；真正挂载后由
/// `ATTACHED_WORKER` 记住它，之后不再每帧重新解析。
pub fn find_worker_w() -> Option<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;

        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }

            // 让 Progman 把 WorkerW 生成出来（已存在时是空操作）
            let _ = SendMessageTimeoutW(
                progman,
                WM_SPAWN_WORKER,
                WPARAM(0xD),
                LPARAM(0x1),
                SMTO_NORMAL,
                1000,
                None,
            );

            let mut candidates: Vec<HWND> = Vec::new();
            let _ = EnumWindows(
                Some(enum_collect_workers),
                LPARAM(&mut candidates as *mut Vec<HWND> as isize),
            );
            // Windows 11 24H2+：WorkerW 成了 Progman 的子窗口（可能不止一个）
            let mut child = find_ex(Some(progman), Some(HWND::default()), w!("WorkerW"));
            while !child.is_invalid() {
                candidates.push(child);
                child = find_ex(Some(progman), Some(child), w!("WorkerW"));
            }

            if let Some(best) = pick_best_worker(&candidates) {
                return Some(best);
            }
        }
        None
    }
}

/// 收集「顶层窗口里、紧跟在挂着 SHELLDLL_DefView 的那个窗口之后的 WorkerW」。
unsafe extern "system" fn enum_collect_workers(window: HWND, reference: LPARAM) -> BOOL {
    let candidates = &mut *(reference.0 as *mut Vec<HWND>);
    let view = find_ex(Some(window), Some(HWND::default()), w!("SHELLDLL_DefView"));
    if !view.is_invalid() {
        let worker = find_ex(Some(HWND::default()), Some(window), w!("WorkerW"));
        if !worker.is_invalid() {
            candidates.push(worker);
        }
    }
    TRUE
}

/// 从候选里挑壁纸层：优先**可见**的、面积最大的那个（壁纸层基本铺满虚拟屏幕）；
/// 都不可见时退回面积最大的。避免挑到被显示桌面藏起来的那个 WorkerW。
fn pick_best_worker(candidates: &[HWND]) -> Option<HWND> {
    fn area(hwnd: HWND) -> i64 {
        if hwnd.is_invalid() {
            return 0;
        }
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return 0;
            }
            ((rect.right - rect.left) as i64) * ((rect.bottom - rect.top) as i64)
        }
    }
    fn visible(hwnd: HWND) -> bool {
        !hwnd.is_invalid() && unsafe { IsWindowVisible(hwnd).as_bool() }
    }

    let mut best: Option<HWND> = None;
    let mut best_score: i64 = -1;
    for &candidate in candidates {
        // 可见给一个极大的加成，其次比面积
        let score = area(candidate) + if visible(candidate) { 1_000_000_000_000 } else { 0 };
        if score > best_score {
            best_score = score;
            best = Some(candidate);
        }
    }
    best.filter(|h| !h.is_invalid())
}

/* --------------------------------------------------------------- 挂载 */

/// 窗口是否「无响应」（超过约 5 秒没处理窗口消息，或用 WM_NULL 探测超时）。
///
/// 对无响应窗口做 `SetParent` / `SetWindowPos` / `ShowWindow` 这类**跨进程同步调用**时，
/// Windows 会一直等对方回消息，把调用线程（严重时连 explorer）一起拖成「无响应」，
/// 也就是事件日志里的 `AppHangXProcB1`。所有跨进程窗口操作前都先问一句，能绕就绕。
pub fn is_window_hung(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    if unsafe { IsHungAppWindow(hwnd).as_bool() } {
        return true;
    }
    // `IsHungAppWindow` 要连续 5 秒没响应才置位；刚被挂起 / 刚卡住的窗口还没到时间，
    // 用 `WM_NULL` 带超时地探一下，能更早发现「现在发消息会等到天荒地老」。
    !responds_within(hwnd, 500)
}

/// 给窗口发一个 `WM_NULL`，看它能否在 `timeout_ms` 内回消息。
fn responds_within(hwnd: HWND, timeout_ms: u32) -> bool {
    unsafe {
        let mut result: usize = 0;
        let lr = SendMessageTimeoutW(
            hwnd,
            0, // WM_NULL：只探测消息循环是否还活着，不产生副作用
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            timeout_ms,
            Some(&mut result),
        );
        lr.0 != 0
    }
}

/// 把外部进程的窗口挂到桌面壁纸层，并铺满指定显示器（`-1` = 整个虚拟桌面）。
pub fn attach(hwnd: HWND, monitor_index: i32) -> Result<(), String> {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("壁纸窗口还没出现，稍后再试".to_string());
    }
    if is_window_hung(hwnd) {
        return Err("壁纸窗口暂时无响应，稍后再挂载".to_string());
    }
    let worker = find_worker_w().ok_or_else(|| "找不到桌面壁纸层 WorkerW".to_string())?;

    unsafe {
        // 1. 变成无边框子窗口，并从任务栏 / Alt-Tab 里藏起来
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let stripped = (style
            & !((WS_CAPTION.0
                | WS_THICKFRAME.0
                | WS_SYSMENU.0
                | WS_POPUP.0
                | WS_MINIMIZEBOX.0
                | WS_MAXIMIZEBOX.0) as isize))
            | WS_CHILD.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, stripped);

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        // `WS_EX_NOACTIVATE`：壁纸窗口永远不许被激活。
        //
        // 这是「桌面图标点不动」这类问题的根：壁纸窗口一旦成了前台窗口，桌面图标层
        // （`SHELLDLL_DefView`）就不是激活窗口了 —— 单击选不中、拖不动、右键不出菜单，
        // 而且焦点会一直赖在壁纸窗口上。挂载时就把它标成不可激活，
        // 就算壁纸进程自己（或别的什么）想抢前台也抢不走。
        let ex_new = (ex_style & !(WS_EX_APPWINDOW.0 as isize))
            | WS_EX_TOOLWINDOW.0 as isize
            | WS_EX_NOACTIVATE.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_new);

        // 2. 挂到壁纸层
        SetParent(hwnd, Some(worker)).map_err(|e| format!("SetParent 失败：{e}"))?;

        // 3. Windows 11 的圆角会在壁纸层边缘留缝
        let preference = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const c_void,
            std::mem::size_of_val(&preference) as u32,
        );
        // 3.1 让「显示桌面 / Aero Peek」不要把壁纸窗口淡出成玻璃。
        //
        // 官方定义（DWMWA_EXCLUDED_FROM_PEEK）：TRUE 时，别的窗口触发 peek 预览时本窗口
        // **不**淡出（fade to a glass sheet）。Win11 的桌面是「分层 + 提升」的（raised desktop），
        // 挂在上面的壁纸会被显示桌面 / 鼠标悬停「显示桌面」按钮一起藏掉；Win10 的老 WorkerW
        // 模型不参与这套，所以这个问题只在 Win11 上出现。设了这个属性后，显示桌面时壁纸保持可见。
        let exclude_peek = TRUE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &exclude_peek as *const _ as *const c_void,
            std::mem::size_of_val(&exclude_peek) as u32,
        );

        // 4. 铺满目标区域（坐标要换算成父窗口客户区）
        let rect = target_rect(monitor_index);
        let (x, y) = parent_client_offset(worker, rect.left, rect.top);
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            x,
            y,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
        .map_err(|e| format!("SetWindowPos 失败：{e}"))?;

        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    *ATTACHED.lock().unwrap_or_else(|e| e.into_inner()) = Some(hwnd.0 as isize);
    *ATTACHED_WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker.0 as isize);
    Ok(())
}

/// WorkerW 子窗口销毁后，Win10 在上下排列的多屏上可能沿用错误的背景分块。
/// 仅重绘窗口无效。传 NULL 让系统重新加载当前背景，空字符串会清空壁纸。
/// 不写入用户配置，也不广播设置变更。
pub fn refresh_system_wallpaper() -> windows::core::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_SETDESKWALLPAPER};

    unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, None, Default::default()) }
}

/// 清掉「当前挂在壁纸层的窗口」记录。
///
/// 窗口被销毁（进程结束）后必须调用，否则 `is_wallpaper_window` / `last_attached`
/// 还会拿着一个已失效的旧句柄做判断，甚至误把复用了同一句柄值的新窗口当成壁纸窗口。
pub fn forget_attachment() {
    *ATTACHED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *ATTACHED_WORKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 从壁纸层摘下来，恢复成普通的顶层窗口。
///
/// 两个安全前提：
/// * 窗口已经不存在（进程被结束后很常见）→ 直接当作成功，**绝不**对失效句柄做 `SetParent`；
/// * 窗口无响应 → 跳过 `SetParent`，返回错误让调用方记日志。宁可少摘一次，
///   也不要把宿主卡死在跨进程消息上（删除 / 停止正在运行且被挂起的壁纸时最容易踩到）。
///
/// 无论成功失败都会清掉挂载记录，避免句柄残留。
pub fn detach(hwnd: HWND) -> Result<(), String> {
    forget_attachment();
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Ok(());
    }
    if is_window_hung(hwnd) {
        return Err("壁纸窗口无响应，跳过 detach（进程会被结束，窗口随后由系统销毁）".to_string());
    }
    unsafe {
        SetParent(hwnd, None).map_err(|e| format!("SetParent(恢复) 失败：{e}"))?;

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let restored = (style & !(WS_CHILD.0 as isize))
            | WS_CAPTION.0 as isize
            | WS_THICKFRAME.0 as isize
            | WS_SYSMENU.0 as isize
            | WS_MINIMIZEBOX.0 as isize
            | WS_MAXIMIZEBOX.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, restored);

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        // 摘下来就恢复成普通窗口：`WS_EX_NOACTIVATE` 一起清掉，否则点它不进前台
        let ex_new = (ex_style & !(WS_EX_TOOLWINDOW.0 as isize | WS_EX_NOACTIVATE.0 as isize))
            | WS_EX_APPWINDOW.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_new);

        // 从 WorkerW 的子窗口变回顶层窗口后，位置要重新放回可见区域
        let rect = target_rect(-1);
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            rect.left + 40,
            rect.top + 40,
            1280,
            720,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
        .ok();
    }
    Ok(())
}

/// 确保壁纸窗口带着「不可激活」标记。
///
/// 为什么要单独有个补救函数：`attach()` 只在**挂载那一刻**设过一次扩展样式。
/// 用户从旧版本升上来、或窗口是别的路径挂上去的，可能已经挂在 WorkerW 上了却没有这个标记，
/// 于是它照样能当前台窗口，桌面图标还是会被顶成非激活。每轮扫描补一次，成本是一次
/// `GetWindowLongPtr` / `SetWindowLongPtr`，可以忽略。
///
/// 返回是否**改动**了样式。
pub fn enforce_no_activate(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || is_window_hung(hwnd) {
        return false;
    }
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex_style & WS_EX_NOACTIVATE.0 as isize != 0 {
            return false;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | WS_EX_NOACTIVATE.0 as isize);
    }
    true
}

/// 记在案的目标窗口是否还挂在壁纸层上、并且**还看得见**。
///
/// 只比父窗口是不够的：Win11 的「显示桌面」（右下角按钮 / `Win+D`）会把桌面层一起藏起来，
/// 窗口虽然还挂在 WorkerW 下，却已经 `IsWindowVisible == false` / 被最小化。
/// 这种「挂在上面但看不见」必须当作脱层处理，否则调用方会以为一切正常、不去把它显示回来。
pub fn is_attached(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    unsafe {
        // 被显示桌面藏起来 / 最小化：不算「挂着」，让调用方重新显示
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let parent = GetParent(hwnd).unwrap_or_default();
        if parent.is_invalid() {
            return false;
        }
        // 以**挂载时记下的** WorkerW 为准（不再每帧重新解析，避免在多个 WorkerW 间抖动）；
        // 它若已被销毁（explorer 重启），才算掉下来，让调用方重新挂载。
        match pinned_worker() {
            Some(worker) => parent == worker,
            None => false,
        }
    }
}

/// 取挂载时记下的 WorkerW；句柄已失效（窗口没了）时返回 `None`。
fn pinned_worker() -> Option<HWND> {
    let stored = { *ATTACHED_WORKER.lock().unwrap_or_else(|e| e.into_inner()) };
    let stored = stored?;
    let hwnd = HWND(stored as *mut c_void);
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return None;
    }
    Some(hwnd)
}

/// 壁纸窗口是否仍在壁纸层（父窗口是 WorkerW），但已经被隐藏 / 最小化。
///
/// 这专门用来识别「显示桌面 / Win+D 把壁纸藏起来了」。它和 `is_attached` 互斥：
/// 前者只关心「还挂在层上但看不见」，用来在去抖稳定后把窗口**不抢前台**地显示回来。
pub fn hidden_on_desktop(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            return false;
        }
        let parent = GetParent(hwnd).unwrap_or_default();
        if parent.is_invalid() {
            return false;
        }
        // 只认挂载时记下的那个 WorkerW（同 `is_attached`，避免多 WorkerW 抖动）
        matches!(pinned_worker(), Some(worker) if parent == worker)
    }
}

/// 把窗口显示回来，但**不抢前台**（`SW_SHOWNA`）。
///
/// 显示桌面结束后用它恢复壁纸：用 `SW_SHOW` 会激活窗口，可能把焦点从桌面图标层抢走；
/// `SW_SHOWNA` 只在当前位置显示、不改激活状态，正好符合壁纸「只显示、不响应」的定位。
pub fn show_no_activate(hwnd: HWND) {
    if hwnd.is_invalid() || is_window_hung(hwnd) {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// 「显示桌面 / Win+D」把壁纸藏起来之后恢复它：先无激活地显示，再按目标显示器重新铺满。
///
/// 只 `ShowWindow` 而不重设尺寸是不够的 —— 显示桌面很可能把窗口**最小化**了，
/// 恢复时 Windows 用的是它「还原尺寸/默认尺寸」，于是壁纸会缩成一小块贴在左上角
/// （高 DPI 屏、比如 2560×1600@200% 上尤其明显：会缩成 1280×800）。所以这里顺手把
/// 几何按 `target_rect(monitor_index)` 重新摆一遍。
pub fn restore_on_desktop(hwnd: HWND, monitor_index: i32) {
    if hwnd.is_invalid() || is_window_hung(hwnd) {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let rect = target_rect(monitor_index);
    let _ = move_window(hwnd, rect);
}

/// 用一行文本描述某个窗口的几何与状态，供日志排查（几何变化、显示桌面恢复等）。
///
/// `hwnd` 传 isize，避免调用方（commands）为了构造 `HWND` 去引入 windows crate。
pub fn window_geometry_summary(hwnd: isize) -> String {
    let hwnd = HWND(hwnd as *mut c_void);
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return "窗口无效".to_string();
    }
    unsafe {
        let mut class_buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class_buf);
        let class = if n > 0 {
            String::from_utf16_lossy(&class_buf[..n as usize])
        } else {
            String::new()
        };
        let parent = GetParent(hwnd).unwrap_or_default();
        let parent_class = {
            let mut pb = [0u16; 64];
            let pn = if parent.is_invalid() {
                0
            } else {
                GetClassNameW(parent, &mut pb)
            };
            if pn > 0 {
                String::from_utf16_lossy(&pb[..pn as usize])
            } else {
                String::new()
            }
        };
        let mut wr = RECT::default();
        let has_rect = GetWindowRect(hwnd, &mut wr).is_ok();
        let (cw, ch) = client_size(hwnd);
        let monitor = monitor_of_window(hwnd)
            .map(|m| format!("{}x{}@{}x", m.width, m.height, m.scale_factor))
            .unwrap_or_else(|| "?".to_string());
        format!(
            "class={class} hwnd=0x{:x} parent=0x{:x}({parent_class}) rect={} client={}x{} visible={} iconic={} monitor={}",
            hwnd.0 as isize,
            parent.0 as isize,
            if has_rect {
                format!("({},{},{},{})", wr.left, wr.top, wr.right, wr.bottom)
            } else {
                "?".to_string()
            },
            cw,
            ch,
            IsWindowVisible(hwnd).as_bool(),
            IsIconic(hwnd).as_bool(),
            monitor,
        )
    }
}

/// 桌面层（WorkerW / Progman）的句柄与几何，供日志排查。
pub fn desktop_layer_summary() -> String {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).unwrap_or_default();
        let worker = find_worker_w().unwrap_or_default();
        let rect = |h: HWND| {
            let mut r = RECT::default();
            if !h.is_invalid() && GetWindowRect(h, &mut r).is_ok() {
                format!("({},{},{},{})", r.left, r.top, r.right, r.bottom)
            } else {
                "?".to_string()
            }
        };
        format!(
            "Progman=0x{:x}{} WorkerW=0x{:x}{}",
            progman.0 as isize,
            rect(progman),
            worker.0 as isize,
            rect(worker),
        )
    }
}

/// 整个虚拟桌面（所有显示器并集）的屏幕矩形 `(x, y, width, height)`。
pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// 用 ntdll 的 `RtlGetVersion` 取真实系统版本（`GetVersionExW` 会因清单问题谎报）。
/// 返回是否成功。
fn rtl_get_version(info: &mut OSVERSIONINFOW) -> Option<bool> {
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    unsafe {
        let module = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(module, windows::core::s!("RtlGetVersion"))?;
        let address = proc as usize;
        let function: RtlGetVersionFn = std::mem::transmute(address);
        Some(function(info) == 0)
    }
}

/// 一份给排查用的系统环境摘要（Windows 版本、进程 DPI 感知、系统 DPI、虚拟屏幕、显示器、桌面层）。
///
/// 这些正是「壁纸缩小到左上角」这类 DPI / 几何问题的关键证据：如果进程 DPI 感知是
/// 0（unaware）/1（system）而不是 2（per-monitor），那么 `monitors()` 拿到的可能是被
/// 系统虚拟化后的逻辑分辨率（如 2560×1600@200% 被当成 1280×800），铺满自然就错了。
pub fn system_diagnostics() -> String {
    let mut out = String::new();
    unsafe {
        // 用 RtlGetVersion 取真实版本：GetVersionExW 在清单没声明 supportedOS 时
        // 会谎报成 6.2 build 9200（Windows 8），会让诊断报告失真。
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        let version_ok = rtl_get_version(&mut info).unwrap_or(false);
        if version_ok {
            out.push_str(&format!(
                "Windows: {}.{} build {}\n",
                info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
            ));
        } else {
            out.push_str("Windows: 未知\n");
        }
        let awareness = GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext());
        out.push_str(&format!(
            "进程 DPI 感知: {}（0=unaware,1=system,2=per-monitor）  系统 DPI: {}\n",
            awareness.0,
            GetDpiForSystem()
        ));
        let (vl, vt, vw, vh) = virtual_screen_rect();
        out.push_str(&format!("虚拟屏幕: x={vl} y={vt} {vw}x{vh}\n"));
    }
    out.push_str("--- 显示器 ---\n");
    for m in monitors() {
        out.push_str(&format!(
            "[{}] {} {} {}x{} @{}x pos=({},{})\n",
            m.index,
            if m.name.is_empty() { "?" } else { &m.name },
            if m.primary { "primary" } else { "secondary" },
            m.width,
            m.height,
            m.scale_factor,
            m.x,
            m.y
        ));
    }
    out.push_str(&format!("--- 桌面层 ---\n{}\n", desktop_layer_summary()));
    out
}

/// 每轮扫描补一次「Peek 排除」标记。
///
/// 理由同 `enforce_no_activate`：属性可能因为重挂、explorer 重建等被重置。
/// 成本只是一次 `DwmSetWindowAttribute`，可以忽略。
pub fn enforce_peek_excluded(hwnd: HWND) {
    if hwnd.is_invalid() || is_window_hung(hwnd) {
        return;
    }
    let exclude_peek = TRUE;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &exclude_peek as *const _ as *const c_void,
            std::mem::size_of_val(&exclude_peek) as u32,
        );
    }
}

/// 上一次挂载的窗口（供扫描线程检查是否需要重挂）。
pub fn last_attached() -> Option<isize> {
    *ATTACHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 这个窗口是不是我们挂进桌面壁纸层的那个壁纸窗口（含它的子窗口）。
///
/// 「前台窗口铺满显示器」这种判定必须排掉壁纸自己：壁纸窗口本来就铺满整块屏，
/// 一旦焦点落到桌面/壁纸层，它会被算成"有个全屏应用"，
/// 于是壁纸被自己的画面暂停掉。
pub fn is_wallpaper_window(hwnd: HWND) -> bool {
    unsafe {
        if hwnd.is_invalid() {
            return false;
        }
        let Some(attached) = last_attached() else {
            return false;
        };
        let root = HWND(attached as *mut std::ffi::c_void);
        if hwnd == root {
            return true;
        }
        if IsChild(root, hwnd).as_bool() {
            return true;
        }
        // 前台可能是壁纸的子窗口：往上找到顶层再比一次
        let ancestor = GetAncestor(hwnd, GA_ROOT);
        !ancestor.is_invalid() && ancestor == root
    }
}

/* --------------------------------------------------------------- 几何 */

/// 目标区域的屏幕坐标：`index < 0` 表示整个虚拟桌面。
pub fn target_rect(index: i32) -> RECT {
    let monitors = monitors();
    if index >= 0 {
        if let Some(monitor) = monitors.iter().find(|item| item.index == index) {
            return monitor.rect();
        }
    }
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + width.max(1),
            bottom: top + height.max(1),
        }
    }
}

/// 屏幕坐标 → 父窗口客户区坐标。
///
/// `SetParent` 之后子窗口用的是父窗口客户区坐标系；WorkerW 一般铺满整个虚拟屏幕，
/// 但也会有偏移（多屏、负坐标），所以老老实实算一次客户区原点。
fn parent_client_offset(parent: HWND, screen_x: i32, screen_y: i32) -> (i32, i32) {
    unsafe {
        let mut origin = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(parent, &mut origin);
        (screen_x - origin.x, screen_y - origin.y)
    }
}

/// 屏幕坐标 → 某个窗口的客户区坐标（输入转发要用）。
pub fn screen_to_client(hwnd: HWND, x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let mut point = POINT { x, y };
        let _ = ScreenToClient(hwnd, &mut point);
        (point.x, point.y)
    }
}

/// 窗口客户区尺寸。
pub fn client_size(hwnd: HWND) -> (i32, i32) {
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_ok() {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (0, 0)
        }
    }
}

/// 把窗口挪到指定屏幕矩形（挂在壁纸层时坐标会自动换算成父窗口客户区）。
pub fn move_window(hwnd: HWND, rect: RECT) -> Result<(), String> {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("窗口无效".to_string());
    }
    if is_window_hung(hwnd) {
        return Err("窗口无响应，跳过移动".to_string());
    }
    let (x, y) = unsafe {
        match GetParent(hwnd) {
            Ok(parent) if !parent.is_invalid() => parent_client_offset(parent, rect.left, rect.top),
            _ => (rect.left, rect.top),
        }
    };
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            x,
            y,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE,
        )
        .map_err(|e| format!("SetWindowPos 失败：{e}"))
    }
}

/* ----------------------------------------------------------- 显示器 */

/// 枚举显示器（顺序稳定：主屏排第一，其余按坐标排序）。
pub fn monitors() -> Vec<MonitorInfo> {
    let mut collected: Vec<MonitorInfo> = Vec::new();

    unsafe extern "system" fn callback(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            let device = String::from_utf16_lossy(
                &info
                    .szDevice
                    .iter()
                    .take_while(|c| **c != 0)
                    .copied()
                    .collect::<Vec<u16>>(),
            );
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let rect = info.monitorInfo.rcMonitor;
            out.push(MonitorInfo {
                index: 0,
                name: device,
                x: rect.left,
                y: rect.top,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
                primary: info.monitorInfo.dwFlags & 1 == 1,
                scale_factor: dpi_x as f32 / 96.0,
            });
        }
        TRUE
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut collected as *mut _ as isize),
        );
    }

    collected.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then_with(|| a.x.cmp(&b.x))
            .then_with(|| a.y.cmp(&b.y))
    });
    for (index, monitor) in collected.iter_mut().enumerate() {
        monitor.index = index as i32;
    }
    collected
}

/// 某个窗口当前所在（最近的）显示器。
pub fn monitor_of_window(hwnd: HWND) -> Option<MonitorInfo> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let rect = info.monitorInfo.rcMonitor;
        Some(MonitorInfo {
            index: -1,
            name: String::new(),
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            primary: info.monitorInfo.dwFlags & 1 == 1,
            scale_factor: 1.0,
        })
    }
}

/* --------------------------------------------------- 窗口查找 / 桌面态 */

/// 按 PID 找它的主窗口：可见、有尺寸、不是工具窗口，取面积最大的那个。
pub fn find_main_window(pid: u32) -> Option<HWND> {
    if pid == 0 {
        return None;
    }
    let mut best: Option<(HWND, i64)> = None;
    let mut context = FindContext {
        pid,
        best: &mut best,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_main_window),
            LPARAM(&mut context as *mut _ as isize),
        );
    }
    best.map(|(hwnd, _)| hwnd)
}

struct FindContext<'a> {
    pid: u32,
    best: &'a mut Option<(HWND, i64)>,
}

unsafe extern "system" fn enum_main_window(window: HWND, data: LPARAM) -> BOOL {
    let context = &mut *(data.0 as *mut FindContext);
    let mut pid = 0u32;
    GetWindowThreadProcessId(window, Some(&mut pid));
    if pid != context.pid {
        return TRUE;
    }
    if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
        return TRUE;
    }
    let ex_style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
    if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return TRUE;
    }

    let mut rect = RECT::default();
    if GetWindowRect(window, &mut rect).is_err() {
        return TRUE;
    }
    let area = ((rect.right - rect.left) as i64) * ((rect.bottom - rect.top) as i64);
    if area <= 0 {
        return TRUE;
    }
    let replace = match context.best {
        Some((_, best_area)) => area > *best_area,
        None => true,
    };
    if replace {
        *context.best = Some((window, area));
    }
    TRUE
}

/// 进程的主窗口出现了没有（Unity 启动要几秒，这里轮询等）。
pub fn wait_for_main_window(pid: u32, timeout: std::time::Duration) -> Option<HWND> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(hwnd) = find_main_window(pid) {
            return Some(hwnd);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
}

/// 桌面（Progman / WorkerW / 桌面图标层）现在是不是前台窗口。
///
/// 输入转发只在这个时候开闸：否则用户在任何程序里动鼠标，都会有一堆合成消息发给壁纸。
pub fn is_desktop_foreground() -> bool {
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_invalid() {
            return false;
        }
        // 前台可能直接就是 WorkerW / SHELLDLL_DefView / SysListView32，
        // 也可能只是这些桌面窗口的子窗口。三者都要认，否则 Win+D 回到桌面时
        // 会被误判成“仍在应用里”，后台的无边框全屏游戏就会一直把壁纸按在暂停状态。
        if is_desktop_window(foreground) {
            return true;
        }

        let view = find_ex(
            Some(foreground),
            Some(HWND::default()),
            w!("SHELLDLL_DefView"),
        );
        if !view.is_invalid() {
            return true;
        }

        let root = GetAncestor(foreground, GA_ROOT);
        !root.is_invalid() && root != foreground && is_desktop_window(root)
    }
}

/// 取窗口类名（空串表示取不到）。
fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        }
    }
}

/// 这些窗口类属于 Windows 外壳 / 任务栏 / 开始菜单 / 桌面本身等「非应用」UI。
///
/// 它们出现在前台**不代表有应用在运行**：点任务栏、点桌面、开开始菜单、开任务视图都会让
/// 此类窗口成为前台 —— 若把它们当成"应用"，`pauseWhenForeground`（前台有应用就暂停）就会
/// 误暂停壁纸。实测：点桌面/任务栏时前台是 `Shell_TrayWnd`，壁纸被误暂停。
///
/// 清单参考 Lively 的 class 白名单（它同样把这些排除在全屏判定之外）。
pub fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "SHELLDLL_DefView"
            | "SysListView32"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Windows.UI.Core.CoreWindow"
            | "XamlExplorerHostIslandWindow"
            | "WindowsDashboard"
            | "MultitaskingViewFrame"
            | "RainmeterMeterWindow"
            | "_cls_desk_"
    )
}

/// 这个窗口（或它的根祖先）是不是外壳窗口（见 [`is_shell_class`]）。
pub fn is_shell_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    if is_shell_class(&window_class(hwnd)) {
        return true;
    }
    unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        if !root.is_invalid() && root != hwnd {
            return is_shell_class(&window_class(root));
        }
    }
    false
}

/// 取窗口标题（截断、去控制字符，避免日志里出现换行）。
fn window_title(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        let text = String::from_utf16_lossy(&buf[..n as usize]);
        text.replace(['\r', '\n', '\t'], " ").trim().to_string()
    }
}

/// 描述当前前台窗口（类名、类名链、PID、标题，以及我们的两个判定），用于排查
/// 「点桌面却被判成前台有应用，于是自动暂停壁纸」这类问题。
pub fn foreground_window_summary() -> String {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return "前台窗口: <无>".to_string();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        // 往上爬几层类名，能看出前台是 SysListView32 还是 SHELLDLL_DefView / WorkerW 等
        let mut chain: Vec<String> = Vec::new();
        let mut cur = fg;
        for _ in 0..6 {
            if cur.is_invalid() {
                break;
            }
            chain.push(window_class(cur));
            let parent = GetParent(cur).unwrap_or_default();
            if parent.is_invalid() || parent == cur {
                break;
            }
            cur = parent;
        }
        format!(
            "前台窗口: hwnd=0x{:x} pid={pid} class={} chain=[{}] title={:?} 判定桌面={} 判定壁纸={}",
            fg.0 as isize,
            window_class(fg),
            chain.join(" < "),
            window_title(fg),
            is_desktop_foreground(),
            is_wallpaper_window(fg),
        )
    }
}

/// 这个窗口本身是不是桌面外壳（Progman / WorkerW / 桌面图标层 `SHELLDLL_DefView`）。
///
/// 与 `is_desktop_foreground` 的区别：那个判断的是「**前台**是不是桌面」，这里只判断
/// 「传来的这个窗口句柄是不是桌面层」，用于遍历窗口时把桌面层排除出「覆盖了屏幕的应用」。
pub fn is_desktop_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    is_desktop_class(&window_class(hwnd))
}

/// 桌面层本身的窗口类（含桌面图标列表）。前台命中这些类时，不应该再去看
/// 后面那些仍然可见、但已经被桌面盖住的无边框全屏窗口。
fn is_desktop_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32" | "_cls_desk_"
    )
}

/* ------------------------------------------------- 输入队列 / 鼠标捕获 */

/// 桌面图标列表（`SHELLDLL_DefView` 下的 `SysListView32`）。
///
/// 它是桌面鼠标输入的合法持有者：被壁纸窗口抢走的捕获要还，就该还给它 ——
/// 还给它等于「拖到一半的图标接着拖」，而单纯 `ReleaseCapture` 会把拖动打断。
pub fn icon_listview() -> Option<HWND> {
    unsafe {
        let mut defview: HWND = HWND::default();
        let _ = EnumWindows(
            Some(enum_for_defview),
            LPARAM(&mut defview as *mut HWND as isize),
        );
        if defview.is_invalid() {
            return None;
        }
        let list = find_ex(Some(defview), Some(HWND::default()), w!("SysListView32"));
        (!list.is_invalid()).then_some(list)
    }
}

/// 找「有 `SHELLDLL_DefView` 子窗口」的那个顶层窗口，记下那个子窗口。
unsafe extern "system" fn enum_for_defview(window: HWND, reference: LPARAM) -> BOOL {
    let view = find_ex(Some(window), Some(HWND::default()), w!("SHELLDLL_DefView"));
    if !view.is_invalid() {
        *(reference.0 as *mut HWND) = view;
        return BOOL(0);
    }
    TRUE
}

/// 桌面外壳窗口（Progman 或挂图标层的 WorkerW）。
///
/// 它的线程就是 explorer 的桌面线程 —— 桌面图标列表、`SetCapture` 都归这条输入队列管。
/// 拿不到 `Progman` 时依次退回图标层 WorkerW 与 `GetShellWindow()`。
pub fn desktop_window() -> Option<HWND> {
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !progman.is_invalid() {
                return Some(progman);
            }
        }
        // Progman 找不到就退到「挂着 SHELLDLL_DefView 的那个窗口」——
        // Win11 24H2 起桌面图标层在 WorkerW 上，它和 Progman 同属一条桌面线程。
        let mut defview: HWND = HWND::default();
        let _ = EnumWindows(
            Some(enum_for_defview),
            LPARAM(&mut defview as *mut HWND as isize),
        );
        if !defview.is_invalid() {
            if let Ok(parent) = GetParent(defview) {
                if !parent.is_invalid() {
                    return Some(parent);
                }
            }
        }
        let shell = GetShellWindow();
        (!shell.is_invalid()).then_some(shell)
    }
}

/// 窗口所在线程 id（0 = 无效窗口）。
pub fn window_thread(hwnd: HWND) -> u32 {
    if hwnd.is_invalid() {
        return 0;
    }
    unsafe { GetWindowThreadProcessId(hwnd, None) }
}

/// 某条输入队列当前拿着的鼠标捕获窗口。
pub fn capture_of_thread(thread: u32) -> HWND {
    if thread == 0 {
        return HWND::default();
    }
    unsafe {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(thread, &mut info).is_ok() {
            info.hwndCapture
        } else {
            HWND::default()
        }
    }
}

/// 桌面线程当前拿着的鼠标捕获窗口。
pub fn capture_of_desktop() -> HWND {
    match desktop_window() {
        Some(window) => capture_of_thread(window_thread(window)),
        None => HWND::default(),
    }
}

/// 窗口是否还在。
pub fn is_alive(hwnd: isize) -> bool {
    let hwnd = HWND(hwnd as *mut c_void);
    !hwnd.is_invalid() && unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// `last_error` 只在调试时用得上，单独留个引用避免死代码告警淹没真正的警告。
#[allow(dead_code)]
pub fn last_win32_error(context: &str) -> String {
    last_error(context)
}

/* ------------------------------------------------------- 壁纸实时缩略图 */

/// 一张窗口缩略图（RGBA，行序自上而下）。
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 抓图结果：区分「没抓到」和「超时」——超时往往意味着目标窗口卡死了，值得记日志。
pub enum ThumbnailOutcome {
    Got(Thumbnail),
    Miss,
    /// 目标窗口在超时时间内没有响应（`PrintWindow` 卡住）。
    Timeout,
    /// 上一次抓图还卡着，本次直接跳过。
    Busy,
}

/// 同时只允许一个抓图线程；卡住时不再堆线程。
static THUMB_INFLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 带超时的抓图。
///
/// `PrintWindow` 是同步跨进程调用：只要壁纸窗口的消息循环不转（Unity 卡死、进程被
/// `NtSuspendProcess` 挂起、D3D 设备丢失…），它就会无限期等下去，把调用线程一起带走，
/// 表现出来就是「宿主/桌面忽然无响应」（Windows 事件日志里的 AppHangXProcB1）。
/// 放到独立线程里 + 超时返回，界面和 IPC 线程池就永远不会被拖死；卡住的那条线程会在
/// 窗口恢复响应后自己退出并清掉 in-flight 标记。
pub fn capture_thumbnail_guarded(
    hwnd: isize,
    max_width: i32,
    timeout: std::time::Duration,
) -> ThumbnailOutcome {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    if hwnd == 0 {
        return ThumbnailOutcome::Miss;
    }
    if THUMB_INFLIGHT.swap(true, Ordering::SeqCst) {
        return ThumbnailOutcome::Busy;
    }
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("wp-thumbnail".to_string())
        .spawn(move || {
            let thumb = capture_thumbnail(HWND(hwnd as *mut c_void), max_width);
            THUMB_INFLIGHT.store(false, Ordering::SeqCst);
            let _ = tx.send(thumb);
        });
    if spawned.is_err() {
        THUMB_INFLIGHT.store(false, Ordering::SeqCst);
        return ThumbnailOutcome::Miss;
    }
    match rx.recv_timeout(timeout) {
        Ok(Some(thumb)) => ThumbnailOutcome::Got(thumb),
        Ok(None) => ThumbnailOutcome::Miss,
        Err(_) => ThumbnailOutcome::Timeout,
    }
}

/// 把窗口画面抓成一张缩略图，给主界面做「当前壁纸预览」。
///
/// 用 `PrintWindow(PW_RENDERFULLCONTENT)` + `StretchBlt` 缩到 `max_width` 以内，
/// 再 `GetDIBits` 取像素。返回 `None` 的三种情况：窗口无效、抓不到、抓到的是**全黑**帧
/// （DirectX 独占渲染的窗口经常如此）—— 界面据此显示「此壁纸无法实时预览」而不是一块黑。
///
/// 注意：**不要在壁纸进程被挂起时调用**，`PrintWindow` 会等目标进程响应而卡住；
/// 调用方（命令层）已经用 `paused` 挡在前面。
pub fn capture_thumbnail(hwnd: HWND, max_width: i32) -> Option<Thumbnail> {
    if hwnd.is_invalid() || max_width <= 0 {
        return None;
    }
    unsafe {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() {
            return None;
        }
        let width = client.right - client.left;
        let height = client.bottom - client.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let scale = (max_width as f32 / width as f32).min(1.0);
        let thumb_width = ((width as f32 * scale).round() as i32).max(1);
        let thumb_height = ((height as f32 * scale).round() as i32).max(1);

        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let full_dc = CreateCompatibleDC(Some(screen));
        let thumb_dc = CreateCompatibleDC(Some(screen));
        let full_bitmap = CreateCompatibleBitmap(screen, width, height);
        let thumb_bitmap = CreateCompatibleBitmap(screen, thumb_width, thumb_height);
        if full_dc.is_invalid()
            || thumb_dc.is_invalid()
            || full_bitmap.is_invalid()
            || thumb_bitmap.is_invalid()
        {
            let _ = ReleaseDC(None, screen);
            return None;
        }

        let old_full = SelectObject(full_dc, HGDIOBJ(full_bitmap.0));
        let printed = PrintWindow(hwnd, full_dc, PW_RENDERFULLCONTENT).as_bool();

        let old_thumb = SelectObject(thumb_dc, HGDIOBJ(thumb_bitmap.0));
        let _ = SetStretchBltMode(thumb_dc, HALFTONE);
        let stretched = if printed {
            StretchBlt(
                thumb_dc,
                0,
                0,
                thumb_width,
                thumb_height,
                Some(full_dc),
                0,
                0,
                width,
                height,
                SRCCOPY,
            )
            .as_bool()
        } else {
            false
        };

        let mut result = None;
        if stretched {
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = thumb_width;
            // 负高度 = 自上而下，省得再翻一次行
            info.bmiHeader.biHeight = -thumb_height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB.0;

            let mut buffer = vec![0u8; (thumb_width * thumb_height * 4) as usize];
            let lines = GetDIBits(
                thumb_dc,
                thumb_bitmap,
                0,
                thumb_height as u32,
                Some(buffer.as_mut_ptr() as *mut std::ffi::c_void),
                &mut info,
                DIB_RGB_COLORS,
            );
            if lines > 0 {
                // BGRA → RGBA。注意 `GetDIBits` 拿到的 32bpp 位图 **alpha 恒为 0**，
                // 直接交给前端画会变成全透明（看起来就是一张白图），必须补满 255。
                let mut darkest: u8 = 0;
                for pixel in buffer.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                    pixel[3] = 255;
                    darkest = darkest.max(pixel[0]).max(pixel[1]).max(pixel[2]);
                }
                // 全黑说明 PrintWindow 没拿到真实画面（D3D 独占窗口的典型表现）
                if darkest > 8 {
                    result = Some(Thumbnail {
                        width: thumb_width as u32,
                        height: thumb_height as u32,
                        rgba: buffer,
                    });
                }
            }
        }

        SelectObject(thumb_dc, old_thumb);
        SelectObject(full_dc, old_full);
        let _ = DeleteObject(HGDIOBJ(thumb_bitmap.0));
        let _ = DeleteObject(HGDIOBJ(full_bitmap.0));
        let _ = DeleteDC(thumb_dc);
        let _ = DeleteDC(full_dc);
        let _ = ReleaseDC(None, screen);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_rect_of_the_virtual_desktop_covers_every_monitor() {
        let all = target_rect(-1);
        assert!(all.right > all.left);
        assert!(all.bottom > all.top);
        for monitor in monitors() {
            assert!(monitor.x >= all.left && monitor.y >= all.top);
            assert!(monitor.x + monitor.width <= all.right);
        }
    }

    #[test]
    fn monitor_indices_are_contiguous_starting_at_zero() {
        let list = monitors();
        assert!(!list.is_empty(), "至少应该有一台显示器");
        for (position, monitor) in list.iter().enumerate() {
            assert_eq!(monitor.index, position as i32);
        }
    }

    #[test]
    fn a_missing_window_is_not_alive() {
        assert!(!is_alive(0));
    }

    #[test]
    fn shell_classes_are_not_treated_as_apps() {
        // 任务栏、开始菜单、任务视图、托盘溢出、桌面 → 都不该算「应用」
        for class in [
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "NotifyIconOverflowWindow",
            "XamlExplorerHostIslandWindow",
            "Windows.UI.Core.CoreWindow",
            "Progman",
            "WorkerW",
            "SHELLDLL_DefView",
            "SysListView32",
        ] {
            assert!(is_shell_class(class), "{class} 应视为外壳窗口");
        }
        // 普通应用窗口不能误判为外壳
        for class in ["UnityWndClass", "Chrome_WidgetWin_1", "Notepad"] {
            assert!(!is_shell_class(class), "{class} 不应视为外壳窗口");
        }
    }

    #[test]
    fn desktop_icon_windows_are_recognized_as_the_desktop() {
        for class in [
            "Progman",
            "WorkerW",
            "SHELLDLL_DefView",
            "SysListView32",
            "_cls_desk_",
        ] {
            assert!(is_desktop_class(class), "{class} 应视为桌面层窗口");
        }
        for class in ["UnityWndClass", "Chrome_WidgetWin_1", "Shell_TrayWnd"] {
            assert!(!is_desktop_class(class), "{class} 不应视为桌面层窗口");
        }
    }
}
