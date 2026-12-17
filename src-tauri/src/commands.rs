//! Tauri 命令、应用状态与后台扫描线程。
//!
//! 三条常驻线索：
//! * **扫描线程**（1.2s）—— 驱动壁纸进程（找窗口 / 挂 WorkerW / 暂停条件 / 音量 / 输入转发）、
//!   挑音频源（自动跟随或指定进程）并起停采集、刷新托盘；
//! * **音频推流线程**（`audio_link::spawn_pump`）—— 配置包 / 输入包 / 状态广播；
//! * **采集发射线程**（`capture`）—— 帧包与界面可视化事件。

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use crate::audio_link::{self, AudioStatus};
use crate::capture::{self, ActiveCapture};
use crate::crash;
use crate::library::{self, WallpaperEntry};
use crate::pac::{self, PacLibrary};
use crate::prefs::{self, Settings};
use crate::sessions::{self, AudioTarget};
use crate::unity::{Mode, RuntimeState, UnityHost};
use crate::win::{control, desktop};

/// 运行状态广播。
pub const STATE_EVENT: &str = "wp://state";
/// 系统状态广播（全屏 / 电池 / 遮挡）。
pub const MONITOR_EVENT: &str = "wp://monitor";
/// 日志广播。
pub const LOG_EVENT: &str = "wp://log";

/// 后台扫描周期。
// 状态检测需要足够快地响应窗口切换；音频采集自身有独立的节流逻辑。
const SCAN_INTERVAL: Duration = Duration::from_millis(250);
/// 起流失败后的退避：别每 1.2 秒重拉一次被独占的设备。
const START_BACKOFF: Duration = Duration::from_secs(10);
/// 内存里保留的日志条数。
const MAX_LOGS: usize = 500;

/// 上一次记录的壁纸窗口几何摘要；变化时才写日志，避免每 250ms 刷屏。
static LAST_GEOMETRY: Mutex<String> = Mutex::new(String::new());

/// 上一次「前台是否为应用」的判定；翻转时才打日志（诊断点桌面被误判的问题）。
static LAST_FOREGROUND_APP: Mutex<Option<bool>> = Mutex::new(None);

/* ------------------------------------------------------------------ 状态 */

/// 一条日志。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    /// `info` / `warn` / `error`
    pub level: String,
    pub message: String,
    /// Unix 毫秒。
    pub at: u64,
}

/// 系统状态广播负载（契约第 4 节）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorTick {
    pub attached: bool,
    pub occluded: bool,
    pub covered: bool,
    pub foreground_app: bool,
    pub on_battery: bool,
    pub on_battery_saver: bool,
    pub paused: bool,
    pub pid: u32,
    pub mode: String,
    pub monitor_index: i32,
}

/// 「关于」页要的信息。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub library_dir: String,
    pub default_library_dir: String,
    pub wallpaper_count: usize,
    pub total_bytes: u64,
    pub dll_ok: bool,
    pub dll_version: u32,
    pub dll_path: String,
    pub autostart: bool,
}

/// 音频源的状态机：正在等谁、上次失败是什么时候。
#[derive(Debug, Default)]
struct SourceState {
    /// 上一次起流失败的进程名与时间（用于退避）。
    failed: Option<(String, Instant)>,
}

/// 全局状态。
pub struct AppState {
    settings: Mutex<Settings>,
    host: Mutex<UnityHost>,
    main_hwnd: OnceLock<isize>,
    preview_volume: Mutex<Option<f32>>,
    library: Mutex<Option<Arc<PacLibrary>>>,
    dll_error: Mutex<Option<String>>,
    capture: Mutex<Option<ActiveCapture>>,
    source: Mutex<SourceState>,
    logs: Mutex<Vec<LogLine>>,
    /// 最近几次壁纸进程异常退出的摘要（最多 20 条），导出诊断时附上。
    exits: Mutex<Vec<String>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            settings: Mutex::new(Settings::default()),
            host: Mutex::new(UnityHost::default()),
            main_hwnd: OnceLock::new(),
            preview_volume: Mutex::new(None),
            library: Mutex::new(None),
            dll_error: Mutex::new(None),
            capture: Mutex::new(None),
            source: Mutex::new(SourceState::default()),
            logs: Mutex::new(Vec::new()),
            exits: Mutex::new(Vec::new()),
        }
    }
}

impl AppState {
    /// 供托盘 / 扫描线程读取的当前设置。
    fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    fn set_settings(&self, settings: Settings) {
        *lock(&self.settings) = settings;
    }

    fn runtime(&self) -> RuntimeState {
        lock(&self.host).state()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/* ------------------------------------------------------------------ 日志 */

/// 记一条日志：内存（给界面）+ 文件（给排查）+ 事件。
///
/// 对 runtime 泛型是为了能在 `cleanup_orphan` / `shutdown_cleanup` 这类泛型函数里复用。
pub fn log<R: Runtime>(app: &AppHandle<R>, level: &str, message: impl Into<String>) {
    let message = message.into();
    let line = LogLine {
        level: level.to_string(),
        message: message.clone(),
        at: now_ms(),
    };

    let state = app.state::<AppState>();
    {
        let mut logs = lock(&state.logs);
        logs.push(line.clone());
        let overflow = logs.len().saturating_sub(MAX_LOGS);
        if overflow > 0 {
            logs.drain(..overflow);
        }
    }

    let _ = app.emit(LOG_EVENT, &line);

    // 写盘统一走 crash::write_host_log：它和崩溃日志共用同一把锁与轮转规则，
    // 免得两条路径同时改 host.log 把行写花。
    crash::write_host_log(level, &message);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

/* ------------------------------------------------- 残留壁纸进程的清理 */

/// 「当前正在跑的壁纸进程」的落盘记录。
///
/// 存它是为了解决一个很恶心的情况：**宿主被强杀（任务管理器结束进程 / 崩溃）时，
/// 壁纸子进程不会跟着退**，它的窗口会一直挂在桌面层上 —— 用户在新实例里点「停止」
/// 是摘不掉的，因为那是**上一个实例**的进程。启动时凭这份记录把这个孤儿收掉。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunningWallpaper {
    pid: u32,
    exe: String,
    started_at_ms: u64,
}

fn running_file<R: Runtime>(app: &AppHandle<R>) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("running.json")
}

/// 起流成功后登记一笔。
fn remember_running<R: Runtime>(app: &AppHandle<R>, snapshot: &RuntimeState) {
    if snapshot.pid == 0 {
        return;
    }
    let record = RunningWallpaper {
        pid: snapshot.pid,
        exe: snapshot.exe.clone(),
        started_at_ms: snapshot.started_at_ms,
    };
    let Ok(text) = serde_json::to_string_pretty(&record) else {
        return;
    };
    let file = running_file(app);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, text);
}

/// 壁纸已经正常结束，把登记抹掉。
fn forget_running<R: Runtime>(app: &AppHandle<R>) {
    let _ = std::fs::remove_file(running_file(app));
}

/// 启动时清理上一次运行留下的壁纸进程。
///
/// 只凭 PID 杀进程是有风险的（PID 会被系统复用），所以先核对**这个 PID 现在的可执行文件
/// 就是当初记录的那个 exe**，再动手：先把窗口从桌面层摘下来，再结束进程。
fn cleanup_orphan<R: Runtime>(app: &AppHandle<R>) {
    let file = running_file(app);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return;
    };
    let _ = std::fs::remove_file(&file);
    let Ok(record) = serde_json::from_str::<RunningWallpaper>(&text) else {
        return;
    };
    if record.pid == 0 || !control::process_alive(record.pid) {
        return;
    }
    let still_ours = control::process_path(record.pid)
        .map(|path| control::same_executable(&path, &record.exe))
        .unwrap_or(false);
    if !still_ours {
        return;
    }

    let hwnd = desktop::find_main_window(record.pid);
    let _ = control::resume_process(record.pid);
    // 先杀进程（窗口随进程销毁），再兜底 detach —— 避免对「上次被挂起、可能已无响应」
    // 的旧壁纸窗口做 SetParent，把启动流程卡死。
    let terminated = control::terminate_process(record.pid);
    if let Some(hwnd) = hwnd {
        let _ = desktop::detach(hwnd);
    } else {
        desktop::forget_attachment();
    }
    match terminated {
        Ok(()) => log(
            app,
            "warn",
            format!(
                "已清理上次运行残留的壁纸进程（PID {}，{}）",
                record.pid, record.exe
            ),
        ),
        Err(err) => log(app, "error", format!("清理残留壁纸失败：{err}")),
    }
    std::thread::sleep(Duration::from_millis(200));
}

/// 退出前把壁纸收干净：结束进程 + 从桌面层摘窗口 + 清掉登记。
///
/// 每一步都留一条日志：退出路径上的代码一旦中途没跑完，光看"壁纸还在"是查不出来的
/// （实测踩过 —— 只看到入口那条日志，后面的都没了）。
pub fn shutdown_cleanup(app: &AppHandle) {
    let state = app.state::<AppState>();
    let pid = {
        let mut host = lock(&state.host);
        let pid = host.state().pid;
        let tracked = host.has_child();
        log(
            app,
            "info",
            format!("退出清理 · 开始：pid={pid} 有子进程句柄={tracked}"),
        );
        host.stop();
        log(app, "info", "退出清理 · host.stop() 已返回");
        pid
    };
    forget_running(app);
    log(
        app,
        "info",
        format!(
            "退出清理 · 登记已清除：pid={pid} 进程仍存活={}",
            control::process_alive(pid)
        ),
    );
}

/* --------------------------------------------------------- 采集内核加载 */

fn ensure_library(app: &AppHandle, state: &AppState) -> Result<Arc<PacLibrary>, String> {
    if let Some(library) = lock(&state.library).as_ref() {
        return Ok(Arc::clone(library));
    }
    let resource_dir = app.path().resource_dir().ok();
    let candidates = pac::candidate_paths(resource_dir.as_deref());

    let mut last_error = "未找到 ProcessAudioCapture.dll".to_string();
    for path in &candidates {
        match PacLibrary::load(path) {
            Ok(library) => {
                let library = Arc::new(library);
                *lock(&state.library) = Some(Arc::clone(&library));
                *lock(&state.dll_error) = None;
                return Ok(library);
            }
            Err(err) => last_error = err,
        }
    }

    *lock(&state.dll_error) = Some(last_error.clone());
    Err(format!(
        "{last_error}（请把 ProcessAudioCapture.dll 放到程序目录）"
    ))
}

/* ------------------------------------------------------------ 采集起停 */

/// 停掉当前采集会话。
fn stop_active(app: &AppHandle, state: &AppState, notify: bool) {
    let active = { lock(&state.capture).take() };
    if let Some(active) = active {
        let report = active.stop(app, notify);
        log(
            app,
            "info",
            format!(
                "停止采集 {}：{} 帧 / {} ms",
                report.process_name, report.total_frames, report.duration_ms
            ),
        );
    }
}

/// 起一个采集会话（阻塞，最长约 10 秒 —— 只在扫描线程或阻塞线程里调）。
fn start_active(
    app: &AppHandle,
    state: &AppState,
    target: &AudioTarget,
    settings: &Settings,
) -> Result<(), String> {
    stop_active(app, state, false);
    let library = ensure_library(app, state)?;
    let interval = capture::frame_interval_ms(settings.audio_frame_rate);
    let active = capture::start_capture(
        app.clone(),
        Arc::clone(&library),
        target.pid,
        target.process_name.clone(),
        interval,
    )?;

    log(
        app,
        "info",
        format!(
            "开始采集 {}（PID {}）· {} Hz / {} 声道",
            target.process_name,
            active.pid,
            active
                .counters
                .sample_rate
                .load(std::sync::atomic::Ordering::Relaxed),
            active
                .counters
                .channels
                .load(std::sync::atomic::Ordering::Relaxed),
        ),
    );
    *lock(&state.capture) = Some(active);
    audio_link::reset_source();
    Ok(())
}

/* ------------------------------------------------------------ 音频源同步 */

/// 每一轮扫描：决定采谁、要不要切换，并把结果写回音频状态。
fn sync_audio(app: &AppHandle, state: &AppState, settings: &Settings) {
    // 设置随时可能变（音源、端口、增益……），每次进来先同步一遍
    audio_link::configure(settings);

    let library = match ensure_library(app, state) {
        Ok(library) => library,
        Err(err) => {
            stop_active(app, state, false);
            audio_link::update_session(
                &settings.audio_source,
                "",
                0,
                false,
                "error",
                &err,
                false,
                0,
            );
            return;
        }
    };
    let dll_version = library.version();
    let dll_ok = library.has_extras();

    // 关掉音频 / 明确不采：直接停
    if !settings.audio_enabled || settings.audio_source == "off" {
        stop_active(app, state, false);
        audio_link::update_session(
            &settings.audio_source,
            "",
            0,
            false,
            "idle",
            if settings.audio_enabled {
                "音频源设为「关闭」"
            } else {
                "音频节奏已关闭"
            },
            dll_ok,
            dll_version,
        );
        return;
    }

    if !dll_ok {
        stop_active(app, state, false);
        audio_link::update_session(
            &settings.audio_source,
            "",
            0,
            false,
            "error",
            &format!("采集内核版本 {dll_version} 过旧，需要 v3 及以上"),
            false,
            dll_version,
        );
        return;
    }

    let targets = match sessions::list_targets(&library) {
        Ok(targets) => targets,
        Err(err) => {
            audio_link::update_session(
                &settings.audio_source,
                "",
                0,
                false,
                "error",
                &format!("枚举音频目标失败：{err}"),
                dll_ok,
                dll_version,
            );
            return;
        }
    };

    // 该采谁
    let mut message = String::new();
    let desired: Option<AudioTarget> = match settings.audio_source.as_str() {
        "process" => {
            if settings.audio_process.trim().is_empty() {
                message = "还没有选音频源".to_string();
                None
            } else {
                match sessions::find_by_name(&targets, &settings.audio_process) {
                    Some(target) => Some(target),
                    None => {
                        message = format!("等待 {} 出现…", settings.audio_process);
                        None
                    }
                }
            }
        }
        _ => match sessions::pick_loudest(&targets) {
            Some(target) => Some(target),
            None => {
                message = "等待有程序出声…".to_string();
                None
            }
        },
    };

    let current_pid = lock(&state.capture).as_ref().map(|active| active.pid);
    let current_dead = lock(&state.capture)
        .as_ref()
        .map(|active| !active.is_alive())
        .unwrap_or(false);

    match desired {
        Some(target) => {
            let same = current_pid == Some(target.pid) && !current_dead;
            if !same {
                // 退避：上一次为同一个进程起流失败过就先等一会儿
                let blocked = {
                    let source = lock(&state.source);
                    source
                        .failed
                        .as_ref()
                        .map(|(name, at)| {
                            name.eq_ignore_ascii_case(&target.process_name)
                                && at.elapsed() < START_BACKOFF
                        })
                        .unwrap_or(false)
                };
                if !blocked {
                    match start_active(app, state, &target, settings) {
                        Ok(()) => lock(&state.source).failed = None,
                        Err(err) => {
                            log(
                                app,
                                "error",
                                format!("采集 {} 失败：{err}", target.process_name),
                            );
                            lock(&state.source).failed =
                                Some((target.process_name.clone(), Instant::now()));
                        }
                    }
                } else {
                    message = format!("{} 占用中，稍后重试…", target.process_name);
                }
            }
        }
        None => {
            if current_pid.is_some() {
                stop_active(app, state, false);
            }
        }
    }

    // 写回状态
    let (pid, name) = lock(&state.capture)
        .as_ref()
        .map(|active| (active.pid, active.process_name.clone()))
        .unwrap_or((0, String::new()));
    let running = pid != 0;
    if running {
        message = format!("正在采集 {name}");
    } else if message.is_empty() {
        message = "等待有程序出声…".to_string();
    }
    audio_link::update_session(
        &settings.audio_source,
        &name,
        pid,
        running,
        if running { "capturing" } else { "waiting" },
        &message,
        dll_ok,
        dll_version,
    );
}

/* ------------------------------------------------------------ 扫描线程 */

fn spawn_monitor(app: AppHandle) {
    std::thread::Builder::new()
        .name("wp-monitor".to_string())
        .spawn(move || loop {
            std::thread::sleep(SCAN_INTERVAL);
            // 心跳：看门狗靠它判断扫描线程还在不在跑
            crash::beat();
            // 单次 panic 不能把整条扫描线程带走 —— 那会让壁纸彻底失管，日志里却只剩
            // 「壁纸不动了」。捕获住、记下来、继续跑。
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan_once(&app)));
            if outcome.is_err() {
                log(
                    &app,
                    "error",
                    format!(
                        "扫描线程捕获到 panic（已继续运行）｜ 当时阶段：{}",
                        crash::current_stage()
                    ),
                );
            }
        })
        .expect("无法创建后台扫描线程");
}

/// 壁纸进程退出时把「怎么退的」写进日志与现场文件。
///
/// 这一条是排查「运行一会儿就崩」的核心：退出码能区分正常退出 / 被强杀 / Unity 自己
/// 崩了；再加上 Windows 应用日志里的崩溃记录（含出错模块）和 Unity 的 `Player.log`
/// 尾部，基本能直接看出原因。
fn report_wallpaper_exit(app: &AppHandle, state: &AppState, report: crate::unity::ExitReport) {
    let exe_name = std::path::Path::new(&report.exe)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut summary = format!(
        "壁纸进程退出：PID {} ｜ 退出码 {} ｜ 运行 {} ｜ 峰值内存 {:.1} MB ｜ {} ｜ 退出前{}",
        report.pid,
        crash::describe_exit_code(report.code),
        format_duration(report.uptime_ms),
        report.peak_memory_mb,
        if report.was_desktop {
            "桌面模式"
        } else {
            "预览模式"
        },
        if report.was_paused {
            "处于暂停（进程挂起）"
        } else {
            "未暂停"
        },
    );
    if !report.last_error.is_empty() {
        summary.push_str(&format!(" ｜ 最后错误：{}", report.last_error));
    }

    log(app, "error", summary.clone());
    crash::write_crash("壁纸进程退出", &summary);
    {
        let mut exits = lock(&state.exits);
        exits.push(format!(
            "[{}] {}",
            library::iso8601(std::time::SystemTime::now()),
            summary
        ));
        while exits.len() > 20 {
            exits.remove(0);
        }
    }

    // 现场一：Windows「应用程序」日志里的崩溃 / 挂起记录
    let events = crash::recent_application_crashes(&[exe_name.as_str()], 15);
    // 现场二：Unity 自己的 Player.log 与崩溃目录
    let unity = crash::unity_crash_artifacts(&report.exe);

    let mut body = summary.clone();
    body.push_str(&format!(
        "\n\n--- Windows 应用日志（最近 15 分钟，含 {exe_name}） ---\n"
    ));
    if events.is_empty() {
        body.push_str("（没有找到相关的崩溃 / 挂起记录）\n");
    } else {
        body.push_str(&events);
        body.push('\n');
    }
    body.push_str("\n--- Unity 崩溃现场 ---\n");
    if unity.is_empty() {
        body.push_str("（没有找到 Unity 日志或崩溃目录）\n");
    } else {
        body.push_str(&unity);
    }

    match crash::write_incident("wallpaper-exit", &body) {
        Some(path) => {
            let extra = if events.is_empty() {
                ""
            } else {
                "；Windows 事件日志里发现了相关崩溃记录"
            };
            log(
                app,
                "error",
                format!("崩溃现场已保存：{}{}", path.display(), extra),
            );
        }
        None => log(app, "warn", "崩溃现场写入失败（日志目录不可写）"),
    }
}

fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours} 小时 {minutes} 分 {seconds} 秒")
    } else if minutes > 0 {
        format!("{minutes} 分 {seconds} 秒")
    } else {
        format!("{seconds} 秒")
    }
}

fn scan_once(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    crash::set_stage("采样系统状态");
    let system = control::system_state(&settings);

    // 诊断：前台是否被判定为「应用」发生变化时，记一条前台窗口详情。
    // 专门用来排查「Win11 点桌面却被当成前台有应用 → 触发自动暂停」。
    {
        let mut last = lock(&LAST_FOREGROUND_APP);
        if *last != Some(system.foreground_app) {
            *last = Some(system.foreground_app);
            log(
                app,
                "info",
                format!(
                    "前台判定变化：前台应用={} 桌面前台={} ｜ {}",
                    system.foreground_app,
                    system.desktop_foreground,
                    desktop::foreground_window_summary(),
                ),
            );
        }
    }

    // 1. 壁纸进程
    crash::set_stage("同步壁纸进程/窗口");
    let (snapshot, auto_pause_note, attached_changed, exit_report) = {
        let mut host = lock(&state.host);
        // 获取 host 锁后重读音量，避免本轮扫描覆盖已经应用的新值。
        {
            let current = lock(&state.settings);
            settings.volume = lock(&state.preview_volume).unwrap_or(current.volume);
            settings.muted = current.muted;
        }
        let previous = host.state();
        let was_auto_paused = previous.auto_paused;
        let was_attached = previous.attached;
        host.tick(&settings, &system);
        let snapshot = host.state();
        // 自动暂停过去只改状态不写日志，"壁纸为什么自己停了"就只能靠猜 —— 补上原因
        let note = if snapshot.auto_paused != was_auto_paused {
            if snapshot.auto_paused {
                Some(format!("自动暂停壁纸：{}", host.pause_reason()))
            } else {
                Some("自动暂停已解除，壁纸继续".to_string())
            }
        } else {
            None
        };
        let attached_changed = snapshot.attached != was_attached;
        let exit_report = host.take_exit_report();
        (snapshot, note, attached_changed, exit_report)
    };
    if let Some(report) = exit_report {
        report_wallpaper_exit(app, &state, report);
    }
    if let Some(note) = auto_pause_note {
        log(app, "info", note);
    }
    if attached_changed {
        log(
            app,
            "info",
            if snapshot.attached {
                "壁纸已挂到桌面层"
            } else {
                "壁纸离开桌面层（可能是显示桌面 / explorer 重启，等待重挂）"
            },
        );
    }

    // 诊断：壁纸窗口几何一旦变化就记一条（减少刷屏，只在真的变了时写）。
    // 排查"壁纸缩小到左上角 / 错位"时，这条日志能直接看到尺寸/位置/所属显示器是怎么变的。
    if snapshot.mode == "desktop" && snapshot.hwnd != 0 {
        let summary = desktop::window_geometry_summary(snapshot.hwnd as isize);
        let mut last = lock(&LAST_GEOMETRY);
        if *last != summary {
            if !last.is_empty() {
                log(app, "info", format!("壁纸窗口几何变化：{summary}"));
            } else {
                log(app, "info", format!("壁纸窗口几何：{summary}"));
            }
            *last = summary;
        }
    } else {
        *lock(&LAST_GEOMETRY) = String::new();
    }
    audio_link::set_paused(snapshot.paused);
    audio_link::set_input_publishing(snapshot.input_forwarding && system.desktop_foreground);

    let _ = app.emit(STATE_EVENT, &snapshot);
    let _ = app.emit(
        MONITOR_EVENT,
        MonitorTick {
            attached: snapshot.attached,
            occluded: snapshot.occluded,
            covered: system.covered,
            foreground_app: system.foreground_app,
            on_battery: system.on_battery,
            on_battery_saver: system.on_battery_saver,
            paused: snapshot.paused,
            pid: snapshot.pid,
            mode: snapshot.mode.clone(),
            monitor_index: snapshot.monitor_index,
        },
    );

    // 2. 音频源
    crash::set_stage("同步音频源");
    sync_audio(app, &state, &settings);

    // 3. 托盘
    crash::set_stage("同步托盘");
    crate::tray::sync(app);
    crash::set_stage("空闲");
}

/* ------------------------------------------------------------------ 命令 */

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings()
}

/// 保存设置。
///
/// 前端送的是整份对象（后端 `normalized` 会夹一遍范围）。这里额外处理两件有副作用的事：
/// * 渲染倍率 / 显示器变了 —— 运行中的壁纸要重启才能生效；
/// * 开机自启变了 —— 同步注册表。
#[tauri::command]
fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> Result<Settings, String> {
    let previous = state.settings();
    let next = settings.normalized();
    prefs::store(&app, &next)?;
    state.set_settings(next.clone());
    audio_link::configure(&next);
    prefs::broadcast(&app, &next);

    // 互动参数和帧率变更立刻补发，避免等待下一次配置广播。
    if previous.custom_params != next.custom_params
        || previous.target_fps != next.target_fps
        || previous.vsync != next.vsync
    {
        audio_link::flush_config();
    }

    if previous.auto_start != next.auto_start {
        match control::set_autostart(next.auto_start) {
            Ok(value) => log(
                &app,
                "info",
                format!("开机自启已{}", if value { "开启" } else { "关闭" }),
            ),
            Err(err) => log(&app, "warn", err),
        }
    }

    // 这几个是**启动参数**，改完必须重启壁纸进程才生效（渲染倍率虽然走配置包，
    // 但和分辨率一起改的时候顺手重启一次更符合直觉）
    let needs_restart = previous.render_scale != next.render_scale
        || previous.monitor_index != next.monitor_index
        || previous.graphics_api != next.graphics_api;
    if needs_restart {
        let mode = lock(&state.host).mode();
        if mode == Mode::Desktop {
            if let Some(entry) = current_entry(&app, &state) {
                let result = {
                    let mut host = lock(&state.host);
                    host.reload(&next, &entry)
                };
                match result {
                    Ok(snapshot) => {
                        let _ = app.emit(STATE_EVENT, &snapshot);
                        log(
                            &app,
                            "info",
                            format!(
                                "分辨率 / 显示器 / 图形 API 变了，已重启壁纸进程（图形 API = {}）",
                                next.graphics_api
                            ),
                        );
                    }
                    Err(err) => log(&app, "error", format!("重启壁纸失败：{err}")),
                }
            }
        }
    }

    Ok(next)
}

fn current_entry(app: &AppHandle, state: &AppState) -> Option<WallpaperEntry> {
    let settings = state.settings();
    if settings.active_wallpaper.is_empty() {
        return None;
    }
    library::find(app, &settings.active_wallpaper).ok()
}

#[tauri::command]
fn app_info(app: AppHandle, state: State<'_, AppState>) -> AppInfo {
    let settings = state.settings();
    let (count, total) = library::stats(&app);
    let default_dir = app
        .path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("wallpapers");

    let loaded = lock(&state.library).clone();
    let (dll_ok, dll_version, dll_path) = match loaded {
        Some(library) => (
            library.has_extras(),
            library.version(),
            library.path.display().to_string(),
        ),
        None => (false, 0, String::new()),
    };

    AppInfo {
        version: crate::APP_VERSION.to_string(),
        library_dir: settings.library_root(&app).display().to_string(),
        default_library_dir: default_dir.display().to_string(),
        wallpaper_count: count,
        total_bytes: total,
        dll_ok,
        dll_version,
        dll_path,
        autostart: control::autostart_enabled(),
    }
}

#[tauri::command]
fn list_monitors() -> Vec<desktop::MonitorInfo> {
    desktop::monitors()
}

/* ------------------------------------------------------------- 壁纸库 */

#[tauri::command]
fn library_list(app: AppHandle, state: State<'_, AppState>) -> Vec<WallpaperEntry> {
    library::list(&app, &state.settings())
}

#[tauri::command(async)]
fn pick_zip_path(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .set_title("选择壁纸压缩包")
        .add_filter("壁纸压缩包", &["zip"])
        .blocking_pick_file()
        .and_then(|file| file.into_path().ok())
        .map(|path| path.display().to_string())
}

#[tauri::command(async)]
fn pick_library_dir(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .set_title("选择壁纸库目录")
        .blocking_pick_folder()
        .and_then(|file| file.into_path().ok())
        .map(|path| path.display().to_string())
}

#[tauri::command(async)]
fn import_zip(
    app: AppHandle,
    zip_path: String,
    name: Option<String>,
) -> Result<WallpaperEntry, String> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    log(&app, "info", format!("开始导入：{zip_path}"));
    match library::import_zip(&app, &settings, &zip_path, name) {
        Ok(entry) => {
            log(
                &app,
                "info",
                format!(
                    "导入完成：{}（{} 个文件，{:.1} MB）",
                    entry.name,
                    entry.file_count,
                    entry.size_bytes as f64 / 1024.0 / 1024.0
                ),
            );
            Ok(entry)
        }
        Err(err) => {
            log(&app, "error", format!("导入失败：{err}"));
            Err(err)
        }
    }
}

#[tauri::command(async)]
fn remove_wallpaper(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<WallpaperEntry>, String> {
    // 整个删除流程放在命令线程（async）里跑：结束壁纸进程 + 删几个 GB 的目录都可能耗时，
    // 绝不能占住界面主线程，否则窗口会「未响应」甚至被 Windows 直接关掉。
    let started = Instant::now();
    let mut settings = state.settings();
    // 正在跑的壁纸先停掉，否则文件被占用删不干净
    if settings.active_wallpaper == id {
        log(&app, "info", format!("删除壁纸 {id}：先停止正在运行的壁纸…"));
        {
            let mut host = lock(&state.host);
            if host.mode() != Mode::Stopped {
                host.stop();
            }
        }
        forget_running(&app);
        // 明确广播一次停止后的状态，别让界面在下一轮扫描前还显示旧壁纸
        let snapshot = state.runtime();
        let _ = app.emit(STATE_EVENT, &snapshot);
        log(
            &app,
            "info",
            format!(
                "删除壁纸 {id}：壁纸已停止（耗时 {:.2} 秒）",
                started.elapsed().as_secs_f64()
            ),
        );
    }
    let result = library::remove(&app, &settings, &id);
    if result.is_ok() {
        // 删掉的正好是「当前壁纸」时把这个记忆也清掉：
        // 否则下次启动会拿一个已经不存在的 id 去自动应用，白报一次警告
        if settings.active_wallpaper == id {
            settings.active_wallpaper = String::new();
            let _ = prefs::store(&app, &settings);
            state.set_settings(settings.clone());
            prefs::broadcast(&app, &settings);
        }
        log(
            &app,
            "info",
            format!(
                "已删除壁纸 {id}（总耗时 {:.2} 秒）",
                started.elapsed().as_secs_f64()
            ),
        );
    } else if let Err(err) = &result {
        log(&app, "error", format!("删除失败：{err}"));
    }
    result
}

#[tauri::command]
fn rename_wallpaper(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> Result<WallpaperEntry, String> {
    library::rename(&app, &state.settings(), &id, &name)
}

#[tauri::command]
fn reveal_wallpaper(app: AppHandle, id: String) -> Result<(), String> {
    let entry = library::find(&app, &id)?;
    let dir = if entry.dir.is_empty() {
        return Err("这个壁纸没有目录".to_string());
    } else {
        entry.dir
    };
    std::process::Command::new("explorer")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开资源管理器失败：{e}"))
}

/* --------------------------------------------------------------- 运行 */

/// 启动壁纸进程（`preview` = 普通窗口预览，`desktop` = 挂到桌面）。
fn launch(app: &AppHandle, state: &AppState, id: &str, mode: Mode) -> Result<RuntimeState, String> {
    let settings = state.settings();
    let entry = library::find(app, id)?;
    if !entry.is_runnable() {
        return Err(format!("壁纸「{}」的文件不完整，重新导入一次", entry.name));
    }
    let snapshot = {
        let mut host = lock(&state.host);
        host.start(&settings, &entry, mode)?
    };
    // 登记：万一宿主之后被强杀，下次启动能把这个进程收掉
    remember_running(app, &snapshot);

    // 记成当前壁纸（下次启动自动接着用）
    let mut next = state.settings();
    if next.active_wallpaper != entry.id {
        next.active_wallpaper = entry.id.clone();
        if let Err(err) = prefs::store(app, &next) {
            log(app, "warn", err);
        }
        state.set_settings(next.clone());
        prefs::broadcast(app, &next);
    }

    audio_link::reset_source();
    let _ = app.emit(STATE_EVENT, &snapshot);

    // 「渲染倍率」只在 D3D12 下有效（Unity 的动态分辨率在 Windows 独立平台仅支持 D3D12）。
    // 用户选了 D3D11 或自动却开了倍率时明确说一声，免得以为设置坏了。
    if settings.render_scale < 1.0 && settings.graphics_api != "d3d12" {
        log(
            app,
            "warn",
            "「渲染倍率」需要 DirectX 12：当前图形 API 不是 D3D12，这一项不会有效果（可在设置里把图形 API 选成 D3D12）。",
        );
    }

    log(
        app,
        "info",
        format!(
            "已{}：{}（PID {}）",
            if mode == Mode::Desktop {
                "应用到桌面"
            } else {
                "打开预览"
            },
            entry.name,
            snapshot.pid
        ),
    );
    Ok(snapshot)
}

#[tauri::command(async)]
fn preview_wallpaper(app: AppHandle, id: String) -> Result<RuntimeState, String> {
    let state = app.state::<AppState>();
    launch(&app, &state, &id, Mode::Preview)
}

#[tauri::command(async)]
fn apply_wallpaper(app: AppHandle, id: String) -> Result<RuntimeState, String> {
    let state = app.state::<AppState>();
    launch(&app, &state, &id, Mode::Desktop)
}

#[tauri::command(async)]
fn stop_wallpaper(app: AppHandle, state: State<'_, AppState>) -> RuntimeState {
    // async：结束进程可能涉及跨进程窗口操作，不能堵在界面主线程上
    let started = Instant::now();
    {
        let mut host = lock(&state.host);
        host.stop();
    }
    forget_running(&app);
    let snapshot = state.runtime();
    let _ = app.emit(STATE_EVENT, &snapshot);
    log(
        &app,
        "info",
        format!("已停止壁纸（耗时 {:.2} 秒）", started.elapsed().as_secs_f64()),
    );
    snapshot
}

#[tauri::command(async)]
fn reload_wallpaper(app: AppHandle) -> Result<RuntimeState, String> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    let entry = library::find(&app, &settings.active_wallpaper)?;
    let snapshot = {
        let mut host = lock(&state.host);
        host.reload(&settings, &entry)?
    };
    audio_link::reset_source();
    let _ = app.emit(STATE_EVENT, &snapshot);
    log(&app, "info", format!("已重载壁纸：{}", entry.name));
    Ok(snapshot)
}

#[tauri::command]
fn toggle_pause(app: AppHandle, state: State<'_, AppState>) -> Result<RuntimeState, String> {
    let snapshot = {
        let mut host = lock(&state.host);
        host.toggle_pause()?
    };
    let _ = app.emit(STATE_EVENT, &snapshot);
    log(
        &app,
        "info",
        if snapshot.paused {
            "壁纸已暂停（进程挂起）"
        } else {
            "壁纸已继续"
        },
    );
    Ok(snapshot)
}

#[tauri::command(async)]
fn set_volume(
    app: AppHandle,
    state: State<'_, AppState>,
    volume: f32,
    persist: Option<bool>,
) -> Result<RuntimeState, String> {
    let volume = volume.clamp(0.0, 1.0);
    let persist = persist.unwrap_or(true);
    let host = lock(&state.host);
    let mut snapshot = host.state();
    let mut settings = lock(&state.settings);
    let mut preview = lock(&state.preview_volume);

    if persist {
        let mut next = settings.clone();
        next.volume = volume;
        *preview = None;
        if let Err(err) = prefs::store(&app, &next) {
            // 预览已经改变了会话音量，落盘失败时恢复之前的设置。
            if let Err(restore_err) =
                control::set_process_volume(snapshot.pid, Some(settings.volume), None)
            {
                log(&app, "warn", restore_err);
            }
            return Err(err);
        }
        *settings = next;
        prefs::broadcast(&app, &settings);
    } else {
        *preview = Some(volume);
    }

    snapshot.volume = volume;
    snapshot.muted = settings.muted;
    drop(preview);
    drop(settings);
    // 没有音频会话时，扫描线程会在会话出现后补设。
    if let Err(err) = control::set_process_volume(snapshot.pid, Some(volume), None) {
        if persist {
            log(&app, "warn", err);
        }
    }
    Ok(snapshot)
}

#[tauri::command(async)]
fn set_muted(
    app: AppHandle,
    state: State<'_, AppState>,
    muted: bool,
) -> Result<RuntimeState, String> {
    let host = lock(&state.host);
    let mut snapshot = host.state();
    let mut settings = lock(&state.settings);
    let mut next = settings.clone();
    next.muted = muted;
    prefs::store(&app, &next)?;
    *settings = next;
    prefs::broadcast(&app, &settings);
    snapshot.muted = muted;
    snapshot.volume = lock(&state.preview_volume).unwrap_or(settings.volume);
    drop(settings);

    if let Err(err) = control::set_process_volume(snapshot.pid, None, Some(muted)) {
        log(&app, "warn", err);
    }
    Ok(snapshot)
}

#[tauri::command]
fn wallpaper_state(state: State<'_, AppState>) -> RuntimeState {
    state.runtime()
}

/// 「当前壁纸预览」用的缩略图宽度上限（再大对界面也没意义，IPC 却要搬更多字节）。
const THUMBNAIL_WIDTH: i32 = 720;

/// 主界面里那张实时壁纸预览图。
///
/// 返回裸二进制：前 8 字节 = `width u32 LE` + `height u32 LE`，其后是 RGBA 像素（自上而下）。
/// **空响应**表示「主窗口隐藏或最小化 / 当前没有运行壁纸 / 已暂停 / 抓不到画面」——
/// 用 `PrintWindow` 抓 DirectX 独占渲染的窗口时经常只能拿到全黑，这种情况按抓不到处理，
/// 界面显示占位而不是一块黑屏。
#[tauri::command]
async fn wallpaper_thumbnail(app: AppHandle) -> tauri::ipc::Response {
    let (hwnd, paused, preview_hwnd) = {
        let state = app.state::<AppState>();
        let Some(&preview_hwnd) = state.main_hwnd.get() else {
            return tauri::ipc::Response::new(Vec::new());
        };
        if !desktop::is_visible_and_not_minimized(preview_hwnd) {
            return tauri::ipc::Response::new(Vec::new());
        }
        // 用 try_lock：万一后台扫描线程正卡在某个跨进程窗口调用上（手里还攥着 host 锁），
        // 这里宁可这一帧不抓，也不要让 IPC 线程排在锁上一起卡死。
        let snapshot = match state.host.try_lock() {
            Ok(host) => (
                host.hwnd().map(|hwnd| hwnd.0 as isize),
                host.state().paused,
                preview_hwnd,
            ),
            Err(_) => return tauri::ipc::Response::new(Vec::new()),
        };
        snapshot
    };
    // 被挂起的进程不会响应 PrintWindow，硬抓会把宿主线程一起拖住
    if paused {
        return tauri::ipc::Response::new(Vec::new());
    }
    let Some(hwnd) = hwnd else {
        return tauri::ipc::Response::new(Vec::new());
    };

    let result = tauri::async_runtime::spawn_blocking(move || {
        desktop::capture_thumbnail_guarded(
            hwnd,
            preview_hwnd,
            THUMBNAIL_WIDTH,
            Duration::from_millis(1500),
        )
    })
    .await;
    match result {
        Ok(desktop::ThumbnailOutcome::Got(thumb)) => {
            let mut payload = Vec::with_capacity(thumb.rgba.len() + 8);
            payload.extend_from_slice(&thumb.width.to_le_bytes());
            payload.extend_from_slice(&thumb.height.to_le_bytes());
            payload.extend_from_slice(&thumb.rgba);
            tauri::ipc::Response::new(payload)
        }
        Ok(desktop::ThumbnailOutcome::Timeout) => {
            // 这是「壁纸/宿主卡死」最常见的直接原因：抓图线程等不到窗口响应
            static LAST_WARN: Mutex<Option<Instant>> = Mutex::new(None);
            let mut last = lock(&LAST_WARN);
            let due = last
                .map(|at: Instant| at.elapsed() >= Duration::from_secs(30))
                .unwrap_or(true);
            if due {
                *last = Some(Instant::now());
                drop(last);
                log(
                    &app,
                    "warn",
                    format!(
                        "壁纸窗口缩略图抓取超时 1500ms（窗口可能卡死/无响应，已跳过本帧）｜ {}",
                        desktop::window_geometry_summary(hwnd)
                    ),
                );
            }
            tauri::ipc::Response::new(Vec::new())
        }
        _ => tauri::ipc::Response::new(Vec::new()),
    }
}

/* ------------------------------------------- 给托盘 / 内部线程用的包装 */

/// 当前设置（托盘菜单要用）。
pub fn settings_of(app: &AppHandle) -> Settings {
    app.state::<AppState>().settings()
}

/// 直接覆盖内存里的设置（托盘改完设置后写回）。
pub fn set_settings_of(app: &AppHandle, settings: Settings) {
    app.state::<AppState>().set_settings(settings);
}

/// 当前运行状态。
pub fn runtime_of(app: &AppHandle) -> RuntimeState {
    app.state::<AppState>().runtime()
}

/// 暂停 / 继续（阻塞版本，托盘用）。
pub fn toggle_pause_blocking(app: &AppHandle) -> Result<RuntimeState, String> {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut host = lock(&state.host);
        host.toggle_pause()?
    };
    let _ = app.emit(STATE_EVENT, &snapshot);
    Ok(snapshot)
}

/// 停止壁纸（阻塞版本，托盘用）。
pub fn stop_blocking(app: &AppHandle) {
    let state = app.state::<AppState>();
    {
        let mut host = lock(&state.host);
        host.stop();
    }
    forget_running(app);
    let _ = app.emit(STATE_EVENT, &state.runtime());
    log(app, "info", "托盘：已停止壁纸");
}

/// 按 id 应用到桌面（阻塞版本，托盘用）。
pub fn apply_blocking(app: &AppHandle, id: &str) -> Result<RuntimeState, String> {
    let state = app.state::<AppState>();
    launch(app, &state, id, Mode::Desktop)
}

/* --------------------------------------------------------------- 音频 */

#[tauri::command(async)]
fn list_audio_targets(app: AppHandle) -> Result<Vec<AudioTarget>, String> {
    let state = app.state::<AppState>();
    let library = ensure_library(&app, &state)?;
    sessions::list_targets(&library)
}

fn audio_status_now() -> AudioStatus {
    let mut status = audio_link::status();
    status.packets_sent = audio_link::packets_sent();
    status
}

#[tauri::command]
fn audio_status() -> AudioStatus {
    audio_status_now()
}

/// 壁纸端上报的参数能力快照（契约 2.8）。
///
/// 界面打开设置页 / 收到 `wp://param-report` 时来取。`ageMs` 为 `None` 表示
/// 从未收到过上报 —— 要么壁纸端没跑，要么没实现上报，要么上报端口没通。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ParamReportSnapshot {
    client: String,
    params: Vec<audio_link::ParamReport>,
    age_ms: Option<u64>,
}

#[tauri::command]
fn param_report() -> ParamReportSnapshot {
    let report = audio_link::param_report().unwrap_or_default();
    ParamReportSnapshot {
        client: report.client,
        params: report.params,
        age_ms: audio_link::report_age_ms(),
    }
}

/// 指定音频源（空串 = 回到自动跟随最响的进程）。
#[tauri::command]
fn set_audio_target(
    app: AppHandle,
    state: State<'_, AppState>,
    process_name: String,
) -> AudioStatus {
    let mut settings = state.settings();
    let trimmed = process_name.trim().to_lowercase();
    if trimmed.is_empty() {
        settings.audio_source = "auto".to_string();
        settings.audio_process = String::new();
    } else {
        settings.audio_source = "process".to_string();
        settings.audio_process = trimmed.clone();
    }
    let settings = settings.normalized();
    let _ = prefs::store(&app, &settings);
    state.set_settings(settings.clone());
    audio_link::configure(&settings);
    prefs::broadcast(&app, &settings);
    audio_link::reset_source();
    log(
        &app,
        "info",
        if trimmed.is_empty() {
            "音频源：自动跟随最响的进程".to_string()
        } else {
            format!("音频源：{trimmed}")
        },
    );
    audio_status_now()
}

#[tauri::command]
fn set_audio_enabled(app: AppHandle, state: State<'_, AppState>, enabled: bool) -> AudioStatus {
    let mut settings = state.settings();
    settings.audio_enabled = enabled;
    let _ = prefs::store(&app, &settings);
    state.set_settings(settings.clone());
    audio_link::configure(&settings);
    prefs::broadcast(&app, &settings);
    log(
        &app,
        "info",
        if enabled {
            "音频节奏推送已开启"
        } else {
            "音频节奏推送已关闭"
        },
    );
    audio_status_now()
}

/* --------------------------------------------------------------- 系统 */

#[tauri::command]
fn set_autostart(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    let value = control::set_autostart(enabled)?;
    let mut settings = state.settings();
    settings.auto_start = value;
    let _ = prefs::store(&app, &settings);
    state.set_settings(settings.clone());
    prefs::broadcast(&app, &settings);
    log(
        &app,
        "info",
        format!("开机自启已{}", if value { "开启" } else { "关闭" }),
    );
    Ok(value)
}

#[tauri::command]
fn open_log_dir(app: AppHandle) -> Result<(), String> {
    let dir: PathBuf = app
        .path()
        .app_log_dir()
        .map_err(|e| format!("取不到日志目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败：{e}"))?;
    std::process::Command::new("explorer")
        .arg(&dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开日志目录失败：{e}"))
}

/// 前端（WebView）把 JS 异常 / 未处理的 Promise 拒绝报上来。
///
/// 界面这一侧崩掉时，Rust 日志里什么都不会有；有了这条，至少能知道「是界面的错」
/// 以及错误信息本身。
#[tauri::command]
fn ui_log(app: AppHandle, level: String, message: String) {
    let level = match level.as_str() {
        "error" => "error",
        "warn" => "warn",
        _ => "info",
    };
    let message: String = message.chars().take(4000).collect();
    log(&app, level, format!("[界面] {message}"));
}

/// 前端心跳：渲染进程卡死 / 崩溃时，看门狗靠它发现（见 `crash::spawn_watchdog`）。
#[tauri::command]
fn ui_heartbeat() {
    crash::ui_beat();
}

/// 导出诊断日志：把系统环境、显示器/DPI、窗口几何、设置、运行状态、内存日志与磁盘日志
/// 打包成一个 zip，让用户选位置保存后发回分析。
#[tauri::command(async)]
fn export_diagnostics(app: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    let settings = state.settings();
    let runtime = state.runtime();

    let mut text = String::new();
    text.push_str("=== miside-wallpaper-engine 诊断报告 ===\n");
    text.push_str(&format!(
        "导出时间: {}\n",
        library::iso8601(std::time::SystemTime::now())
    ));
    text.push_str(&format!("应用版本: {}\n\n", app.package_info().version));
    text.push_str(&desktop::system_diagnostics());

    text.push_str("\n--- 壁纸窗口几何 ---\n");
    if runtime.hwnd != 0 {
        text.push_str(&desktop::window_geometry_summary(runtime.hwnd as isize));
    } else {
        text.push_str("（当前没有壁纸窗口）");
    }
    text.push('\n');

    text.push_str("\n--- 运行状态 ---\n");
    text.push_str(&serde_json::to_string_pretty(&runtime).unwrap_or_default());

    text.push_str("\n\n--- 设置 ---\n");
    text.push_str(&serde_json::to_string_pretty(&settings).unwrap_or_default());

    text.push_str("\n\n--- 内存日志（最近） ---\n");
    {
        let logs = lock(&state.logs);
        for line in logs.iter() {
            let at = std::time::UNIX_EPOCH + Duration::from_millis(line.at);
            text.push_str(&format!(
                "[{}] {:<5} {}\n",
                library::iso8601(at),
                line.level.to_uppercase(),
                line.message
            ));
        }
    }

    // ---- 崩溃排查专区 ----
    text.push_str("\n\n--- 最近的壁纸进程退出 ---\n");
    {
        let exits = lock(&state.exits);
        if exits.is_empty() {
            text.push_str("（本次运行没有记录到壁纸进程退出）\n");
        } else {
            for line in exits.iter() {
                text.push_str(line);
                text.push('\n');
            }
        }
    }

    text.push_str("\n\n--- Windows 应用日志（崩溃 / 挂起，最近 7 天） ---\n");
    {
        let wall_name = std::path::Path::new(&runtime.exe)
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let events = crash::recent_application_crashes(
            &[wall_name.as_str(), "miside-wallpaper-engine.exe"],
            7 * 24 * 60,
        );
        if events.is_empty() {
            text.push_str("（没有找到相关记录）\n");
        } else {
            text.push_str(&events);
            text.push('\n');
        }
    }

    text.push_str("\n\n--- Unity 崩溃现场 ---\n");
    if runtime.exe.is_empty() {
        text.push_str("（当前没有运行中的壁纸）\n");
    } else {
        let unity = crash::unity_crash_artifacts(&runtime.exe);
        text.push_str(if unity.is_empty() {
            "（没有找到 Unity 日志或崩溃目录）\n"
        } else {
            &unity
        });
    }

    if let Some(dir) = crash::log_dir() {
        if let Ok(bytes) = std::fs::read(dir.join("crash.log")) {
            let tail_text = String::from_utf8_lossy(&bytes).into_owned();
            let lines: Vec<&str> = tail_text.lines().collect();
            let start = lines.len().saturating_sub(200);
            text.push_str("\n\n--- crash.log（尾部） ---\n");
            text.push_str(&lines[start..].join("\n"));
            text.push('\n');
        }
    }

    // 默认文件名：带时间戳，方便区分多次导出
    let stamp: String = library::iso8601(std::time::SystemTime::now())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let default_name = format!("miside-wallpaper-diagnostics-{stamp}.zip");

    let Some(save_path) = app
        .dialog()
        .file()
        .set_title("导出诊断日志")
        .set_file_name(&default_name)
        .add_filter("Zip 压缩包", &["zip"])
        .blocking_save_file()
    else {
        return Err("已取消".to_string());
    };
    let path = save_path
        .into_path()
        .map_err(|e| format!("解析保存路径失败：{e}"))?;

    // 写 zip：诊断文本 + 现有日志文件
    {
        use std::io::Write;
        let file = std::fs::File::create(&path).map_err(|e| format!("创建文件失败：{e}"))?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer
            .start_file("diagnostics.txt", options)
            .map_err(|e| format!("写入诊断文本失败：{e}"))?;
        writer
            .write_all(text.as_bytes())
            .map_err(|e| format!("写入诊断文本失败：{e}"))?;

        if let Ok(dir) = app.path().app_log_dir() {
            for name in ["host.log", "host.log.1", "crash.log", "crash.log.1"] {
                if let Ok(bytes) = std::fs::read(dir.join(name)) {
                    writer
                        .start_file(name, options)
                        .map_err(|e| format!("写入 {name} 失败：{e}"))?;
                    writer
                        .write_all(&bytes)
                        .map_err(|e| format!("写入 {name} 失败：{e}"))?;
                }
            }
            // 崩溃现场文件与 minidump：排查「为什么崩」的关键证据
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let is_incident = name.starts_with("crash-")
                        && (name.ends_with(".txt") || name.ends_with(".dmp"));
                    if !is_incident {
                        continue;
                    }
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    // 单个转储超过 64MB 就不塞进 zip（避免导出变得极慢），只留名字提示
                    if meta.len() > 64 * 1024 * 1024 {
                        continue;
                    }
                    if let Ok(bytes) = std::fs::read(entry.path()) {
                        writer
                            .start_file(name, options)
                            .map_err(|e| format!("写入崩溃现场失败：{e}"))?;
                        writer
                            .write_all(&bytes)
                            .map_err(|e| format!("写入崩溃现场失败：{e}"))?;
                    }
                }
            }
        }
        writer.finish().map_err(|e| format!("完成压缩失败：{e}"))?;
    }

    let shown = path.display().to_string();
    log(&app, "info", format!("已导出诊断日志：{shown}"));
    Ok(shown)
}

/* ------------------------------------------------------------------ 入口 */
/// 构建并运行应用。
pub fn run_app() {
    // 崩溃捕捉要赶在所有业务线程之前装好：GUI 版本没有控制台，panic 默认输出会丢，
    // 访问违例则是直接把进程带走 —— 不先挂上钩子，日志里就永远只有「上次运行到一半」。
    crash::install_panic_hook();
    crash::install_exception_filter();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            app_info,
            list_monitors,
            library_list,
            pick_zip_path,
            pick_library_dir,
            import_zip,
            remove_wallpaper,
            rename_wallpaper,
            reveal_wallpaper,
            preview_wallpaper,
            apply_wallpaper,
            stop_wallpaper,
            reload_wallpaper,
            toggle_pause,
            set_volume,
            set_muted,
            wallpaper_state,
            wallpaper_thumbnail,
            list_audio_targets,
            audio_status,
            param_report,
            set_audio_target,
            set_audio_enabled,
            set_autostart,
            open_log_dir,
            export_diagnostics,
            ui_log,
            ui_heartbeat,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            // 在 UI 线程取一次主窗口句柄，后台抓图直接读原生窗口状态。
            if let Some(hwnd) = app
                .get_webview_window("main")
                .and_then(|window| window.hwnd().ok())
            {
                let _ = app.state::<AppState>().main_hwnd.set(hwnd.0 as isize);
            }
            // 日志目录 / 心跳先就位，后面所有线程都靠它写盘
            crash::init(&handle);

            let settings = prefs::load(&handle);
            app.state::<AppState>().set_settings(settings.clone());

            // 上次是不是没正常退出？（session.json 还在 = 崩溃 / 被强杀）
            if let Some(previous) = crash::take_previous_session(&handle) {
                log(&handle, "warn", format!("检测到上次异常退出：{previous}"));
            }
            crash::mark_session_start(&handle);

            // 音频链路与推流线程
            audio_link::configure(&settings);
            audio_link::spawn_pump(handle.clone());
            if settings.report_port != 0 {
                audio_link::spawn_report_listener(handle.clone());
            }

            // 托盘
            if let Err(err) = crate::tray::setup(&handle) {
                log(&handle, "warn", format!("托盘创建失败：{err}"));
            }

            // 后台扫描
            spawn_monitor(handle.clone());

            // 看门狗：扫描线程 / 界面线程 / WebView 谁卡住了都要留痕
            crash::spawn_watchdog(handle.clone());

            log(
                &handle,
                "info",
                format!(
                    "miside-wallpaper-engine v{} 启动（Wallpaper Engine 式设置 + 音频节奏推流）",
                    crate::APP_VERSION
                ),
            );

            // 上次运行如果被强杀（任务管理器结束进程 / 崩溃），壁纸子进程会残留并一直挂在
            // 桌面层上 —— 先把它收掉，否则这一轮点「停止」永远摘不掉那层壁纸
            cleanup_orphan(&handle);

            // 开机自启：以设置文件为准，自己纠正注册表（用户手工删过也能恢复）
            let registry = control::autostart_enabled();
            if registry != settings.auto_start {
                if let Err(err) = control::set_autostart(settings.auto_start) {
                    log(&handle, "warn", err);
                }
            }

            // 自动应用上次的壁纸：放到后台线程，别拖慢启动
            if settings.auto_apply && !settings.active_wallpaper.is_empty() {
                let handle = handle.clone();
                let id = settings.active_wallpaper.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(800));
                    let state = handle.state::<AppState>();
                    if let Err(err) = launch(&handle, &state, &id, Mode::Desktop) {
                        log(&handle, "warn", format!("自动应用上次的壁纸失败：{err}"));
                    }
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let close_to_tray = app.state::<AppState>().settings().close_to_tray;
                if close_to_tray {
                    // 点 × 只是收进托盘：壁纸和音频采集继续跑
                    api.prevent_close();
                    let _ = window.hide();
                    crate::tray::sync(app);
                } else {
                    // 这次是真的要退出：在窗口关掉之前先把壁纸收了，
                    // 别指望退出事件一定会到（实测"关窗口退出"这条路径上不一定触发）
                    cleanup_once(app, "CloseRequested");
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用失败");

    app.run(|handle, event| {
        // 退出前把壁纸收干净：结束进程 + 从桌面层摘窗口 + 清登记。
        // 少了这一步，用户"退出程序"之后桌面上会留下一层摘不掉的壁纸
        // （新实例还能靠 running.json 兜底，但用户不该看到那一层）。
        //
        // `ExitRequested` 与 `Exit` 都挂上：不同退出路径（关掉最后一个窗口 / 托盘"退出" /
        // 系统关机）触发的事件不完全一样，实测只挂 `Exit` 时"关窗口退出"这条路径不会执行到，
        // 所以两个都挂，并靠 `cleanup_once` 保证只做一次。
        match event {
            tauri::RunEvent::ExitRequested { .. } => cleanup_once(handle, "ExitRequested"),
            tauri::RunEvent::Exit => cleanup_once(handle, "Exit"),
            _ => {}
        }
    });
}

/// 退出清理只做一次（两个退出事件可能都到）。
fn cleanup_once(app: &AppHandle, reason: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static CLEANED: AtomicBool = AtomicBool::new(false);
    if CLEANED.swap(true, Ordering::SeqCst) {
        return;
    }
    let running = app.state::<AppState>().runtime();
    log(
        app,
        "info",
        format!(
            "退出清理（{reason}）：壁纸 PID {}",
            if running.pid == 0 {
                "无".to_string()
            } else {
                running.pid.to_string()
            }
        ),
    );
    shutdown_cleanup(app);
    // 正常退出：把会话标记清掉，下次启动就不会误报「上次异常退出」
    crash::clear_session(app);
    log(app, "info", "退出清理 · 会话标记已清除");
}
