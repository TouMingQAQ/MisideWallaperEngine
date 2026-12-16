//! 用独立线程抓取壁纸窗口，复用同尺寸的 GDI 位图和设备上下文。

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use windows::core::BOOL;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush,
    GetDC, PatBlt, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLACKNESS, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};

// `windows` crate 把 `PrintWindow` 归到 Xps 元数据下。直接绑定 user32 导出即可。
#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: HWND, hdc: HDC, nflags: u32) -> BOOL;
}

const PW_RENDERFULLCONTENT: u32 = 2;
const SURFACE_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// 一张缩略图（RGBA，行序自上而下）。
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub enum ThumbnailOutcome {
    Got(Thumbnail),
    Miss,
    /// 捕获未在调用方给定的时间内完成。
    Timeout,
    /// 上一次捕获仍在进行，跳过本次请求。
    Busy,
}

static WORKER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlight;

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.store(false, Ordering::Release);
    }
}

struct Request {
    hwnd: isize,
    preview_hwnd: isize,
    max_width: i32,
    reply: mpsc::Sender<Option<Thumbnail>>,
    in_flight: InFlight,
}

/// `PrintWindow` 是同步跨进程调用。调用方等待超时后，工作线程仍持有请求，
/// 因此旧请求返回前，后续请求不会堆积或启动新的捕获线程。
pub fn capture_thumbnail_guarded(
    hwnd: isize,
    preview_hwnd: isize,
    max_width: i32,
    timeout: Duration,
) -> ThumbnailOutcome {
    if hwnd == 0 || max_width <= 0 {
        return ThumbnailOutcome::Miss;
    }
    if IN_FLIGHT.swap(true, Ordering::Acquire) {
        return ThumbnailOutcome::Busy;
    }
    let (reply, result) = mpsc::channel();
    let request = Request {
        hwnd,
        preview_hwnd,
        max_width,
        reply,
        in_flight: InFlight,
    };
    {
        let mut worker = WORKER.lock().unwrap_or_else(|error| error.into_inner());
        if worker.is_none() {
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("wp-thumbnail".into())
                .spawn(move || run_worker(rx))
                .is_err()
            {
                return ThumbnailOutcome::Miss;
            }
            *worker = Some(tx);
        }
        if worker.as_ref().unwrap().send(request).is_err() {
            *worker = None;
            return ThumbnailOutcome::Miss;
        }
    }
    match result.recv_timeout(timeout) {
        Ok(Some(thumb)) => ThumbnailOutcome::Got(thumb),
        Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => ThumbnailOutcome::Miss,
        Err(mpsc::RecvTimeoutError::Timeout) => ThumbnailOutcome::Timeout,
    }
}

fn run_worker(rx: mpsc::Receiver<Request>) {
    let mut surfaces = None;
    loop {
        let request = match rx.recv_timeout(SURFACE_IDLE_TIMEOUT) {
            Ok(request) => Ok(request),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                surfaces = None;
                rx.recv()
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let Ok(Request {
            hwnd,
            preview_hwnd,
            max_width,
            reply,
            in_flight,
        }) = request
        else {
            return;
        };
        // 主窗口可能在等待调度期间被隐藏或最小化。
        let frame = if super::is_visible_and_not_minimized(preview_hwnd) {
            capture_thumbnail(HWND(hwnd as *mut c_void), max_width, &mut surfaces)
        } else {
            None
        };
        drop(in_flight);
        let _ = reply.send(frame);
    }
}

fn capture_thumbnail(
    hwnd: HWND,
    max_width: i32,
    cached: &mut Option<Surfaces>,
) -> Option<Thumbnail> {
    let source = super::client_size(hwnd);
    let (width, height) = source;
    if width <= 0 || height <= 0 {
        return None;
    }
    let scale = (max_width as f32 / width as f32).min(1.0);
    let output = (
        width.min(max_width),
        ((height as f32 * scale).round() as i32).max(1),
    );
    if cached.as_ref().map(|s| (s.source_size, s.output_size)) != Some((source, output)) {
        *cached = None;
        *cached = Surfaces::new(source, output);
    }
    let surfaces = cached.as_ref()?;
    if !surfaces.draw(hwnd) {
        // 下次重新创建资源，以便捕获恢复时重新适配显示设备。
        *cached = None;
        return None;
    }
    surfaces.read_frame()
}

struct Surfaces {
    source_size: (i32, i32),
    output_size: (i32, i32),
    full: SelectedBitmap,
    scaled: SelectedBitmap,
    pixels: NonNull<u8>,
    pixel_bytes: usize,
}

impl Surfaces {
    fn new(source_size: (i32, i32), output_size: (i32, i32)) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return None;
            }
            let surfaces = Self::create(screen, source_size, output_size);
            let _ = ReleaseDC(None, screen);
            surfaces
        }
    }

    unsafe fn create(
        screen: HDC,
        source_size: (i32, i32),
        output_size: (i32, i32),
    ) -> Option<Self> {
        let (width, height) = output_size;
        let pixel_bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if pixel_bytes > isize::MAX as usize {
            return None;
        }

        let full = SelectedBitmap::new(
            screen,
            CreateCompatibleBitmap(screen, source_size.0, source_size.1),
        )?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // 负高度让 DIB 从上往下排列，与预览响应的行序一致。
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let dib =
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
        let scaled = SelectedBitmap::new(screen, dib)?;
        let pixels = NonNull::new(pixels.cast())?;
        let _ = SetStretchBltMode(scaled.dc, HALFTONE);
        let _ = SetBrushOrgEx(scaled.dc, 0, 0, None);
        Some(Self {
            source_size,
            output_size,
            full,
            scaled,
            pixels,
            pixel_bytes,
        })
    }

    fn draw(&self, hwnd: HWND) -> bool {
        unsafe {
            let (width, height) = self.source_size;
            let (scaled_width, scaled_height) = self.output_size;
            // PrintWindow 有时返回成功却没有绘制完整画面。清掉前一帧，避免把旧画面当作新帧。
            PatBlt(self.full.dc, 0, 0, width, height, BLACKNESS).as_bool()
                // 清屏先完成，再让窗口线程绘制到同一个 DC。
                && GdiFlush().as_bool()
                && PrintWindow(hwnd, self.full.dc, PW_RENDERFULLCONTENT).as_bool()
                && StretchBlt(
                    self.scaled.dc, 0, 0, scaled_width, scaled_height,
                    Some(self.full.dc), 0, 0, width, height, SRCCOPY,
                ).as_bool()
                // GDI 绘制到 DIB 后，CPU 读取这个内存前必须先同步 GDI 批处理。
                && GdiFlush().as_bool()
        }
    }

    fn read_frame(&self) -> Option<Thumbnail> {
        let pixels = unsafe { std::slice::from_raw_parts(self.pixels.as_ptr(), self.pixel_bytes) };
        let mut rgba = pixels.to_vec();
        let mut max_channel = 0;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
            max_channel = max_channel.max(pixel[0]).max(pixel[1]).max(pixel[2]);
        }
        // DirectX 独占渲染窗口经常只能抓到黑帧，延续预览的空响应语义。
        (max_channel > 8).then_some(Thumbnail {
            width: self.output_size.0 as u32,
            height: self.output_size.1 as u32,
            rgba,
        })
    }
}

/// 内存 DC 和当前选入的位图都由捕获线程持有，创建中途失败也会释放已分配的对象。
struct SelectedBitmap {
    dc: HDC,
    bitmap: HGDIOBJ,
    previous: HGDIOBJ,
}

impl SelectedBitmap {
    unsafe fn new(screen: HDC, bitmap: HBITMAP) -> Option<Self> {
        if bitmap.is_invalid() {
            return None;
        }
        let mut surface = Self {
            dc: CreateCompatibleDC(Some(screen)),
            bitmap: HGDIOBJ(bitmap.0),
            previous: HGDIOBJ::default(),
        };
        if surface.dc.is_invalid() {
            return None;
        }
        surface.previous = SelectObject(surface.dc, surface.bitmap);
        (!surface.previous.is_invalid()).then_some(surface)
    }
}

impl Drop for SelectedBitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() {
                if !self.previous.is_invalid() {
                    SelectObject(self.dc, self.previous);
                }
                let _ = DeleteDC(self.dc);
            }
            let _ = DeleteObject(self.bitmap);
        }
    }
}
