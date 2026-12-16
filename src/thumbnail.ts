/**
 * src/thumbnail.ts
 * 「当前壁纸」实时缩略图：命令 `wallpaper_thumbnail` 返回裸二进制
 * （`[width u32 LE][height u32 LE][RGBA 自上而下]`），0 字节 = 当前拿不到预览。
 *
 * 这个命令不走 api.ts 的 JSON Result 包装（返回的是 ArrayBuffer），所以单独处理错误：
 * 失败一律当成「这一帧拿不到」，只 console.debug，不弹提示、不抛异常。
 */
import { invoke } from "@tauri-apps/api/core";

/** 一帧缩略图 */
export interface ThumbFrame {
  width: number;
  height: number;
  image: ImageData;
}

/** GDI 捕获完成后给壁纸留出的最短间隔（毫秒）。 */
const THUMB_INTERVAL_MS = 90;
const MAX_CAPTURE_DELAY_MS = 1_000;
const FIRST_RETRY_DELAY_MS = 600;
const MAX_RETRY_DELAY_MS = 3_000;

function toBuffer(raw: unknown): ArrayBuffer | null {
  if (raw instanceof ArrayBuffer) return raw;
  if (ArrayBuffer.isView(raw)) {
    const view = raw as ArrayBufferView;
    return view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength) as ArrayBuffer;
  }
  if (Array.isArray(raw)) return new Uint8Array(raw as number[]).buffer;
  return null;
}

/**
 * 抓一帧缩略图。拿不到（空响应 / 后端未就绪 / 尺寸非法）返回 null。
 * 任何异常都被吞掉——缩略图只是锦上添花，不能影响主界面。
 */
export async function fetchThumbnail(): Promise<ThumbFrame | null> {
  try {
    const buf = toBuffer(await invoke("wallpaper_thumbnail"));
    if (!buf || buf.byteLength < 8) return null;

    const view = new DataView(buf);
    const width = view.getUint32(0, true);
    const height = view.getUint32(4, true);
    if (width < 2 || height < 2) return null;
    const bytes = width * height * 4;
    if (buf.byteLength < 8 + bytes) {
      console.warn(
        `[wp] thumbnail payload too short: ${buf.byteLength} < ${8 + bytes} (${width}x${height})`,
      );
      return null;
    }

    const rgba = new Uint8ClampedArray(buf, 8, bytes);
    return { width, height, image: new ImageData(rgba, width, height) };
  } catch (err) {
    console.debug("[wp] wallpaper_thumbnail failed", err);
    return null;
  }
}

type ThumbnailSize = Pick<DOMRectReadOnly, "width" | "height">;

interface ThumbnailCanvas {
  context: CanvasRenderingContext2D;
  size: ThumbnailSize;
}

const thumbnailCanvases = new WeakMap<HTMLCanvasElement, ThumbnailCanvas>();
let scratchContext: CanvasRenderingContext2D | null | undefined;

function prepareCanvas(
  canvas: HTMLCanvasElement,
  size?: ThumbnailSize,
): CanvasRenderingContext2D | null {
  let surface = thumbnailCanvases.get(canvas);
  if (!surface) {
    const context = canvas.getContext("2d");
    if (!context) return null;
    surface = {
      context,
      size: size ?? { width: canvas.clientWidth, height: canvas.clientHeight },
    };
    thumbnailCanvases.set(canvas, surface);
    // 透明区域由 CSS 着色，主题切换时会立即更新黑边和空画布。
    canvas.style.backgroundColor = "var(--bg-input, #10151c)";
  } else if (size) {
    surface.size = size;
  }

  const dpr = window.devicePixelRatio || 1;
  const width = Math.max(1, Math.round(surface.size.width * dpr));
  const height = Math.max(1, Math.round(surface.size.height * dpr));
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  return surface.context;
}

/** 等比缩放缩略图，布局变化时可传入 ResizeObserver 的 contentRect。 */
export function drawThumbnail(
  canvas: HTMLCanvasElement,
  frame: ThumbFrame,
  size?: ThumbnailSize,
): void {
  const ctx = prepareCanvas(canvas, size);
  if (!ctx) return;

  const pixelW = canvas.width;
  const pixelH = canvas.height;
  ctx.clearRect(0, 0, pixelW, pixelH);

  const scale = Math.min(pixelW / frame.width, pixelH / frame.height);
  const drawW = Math.max(1, Math.floor(frame.width * scale));
  const drawH = Math.max(1, Math.floor(frame.height * scale));
  const dx = Math.floor((pixelW - drawW) / 2);
  const dy = Math.floor((pixelH - drawH) / 2);

  // 源尺寸和 ImageData 一致时直接 putImageData（省一次缩放），否则用中间位图缩放
  if (drawW === frame.width && drawH === frame.height) {
    ctx.putImageData(frame.image, dx, dy);
    return;
  }
  // 共用一张暂存画布，尺寸只在捕获源变化时调整。
  if (scratchContext === undefined) {
    scratchContext = document.createElement("canvas").getContext("2d");
  }
  if (!scratchContext) {
    ctx.putImageData(frame.image, dx, dy);
    return;
  }
  const scratch = scratchContext.canvas;
  if (scratch.width !== frame.width) scratch.width = frame.width;
  if (scratch.height !== frame.height) scratch.height = frame.height;
  scratchContext.putImageData(frame.image, 0, 0);
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "medium";
  ctx.drawImage(scratch, dx, dy, drawW, drawH);
}

/** 清空 canvas（切到占位状态时用） */
export function clearThumbnail(canvas: HTMLCanvasElement, size?: ThumbnailSize): void {
  prepareCanvas(canvas, size)?.clearRect(0, 0, canvas.width, canvas.height);
}

/**
 * 轮询控制器：`start()` 请求首帧，后续按耗时和失败次数调整间隔。
 * 页面不可见 / 未运行 / 已暂停时由调用方保证不会 start。
 */
export interface ThumbnailSource {
  start(): void;
  stop(): void;
  /** 不等轮询，立刻抓一帧（尺寸变化、切换壁纸后用） */
  request(): void;
}

export function createThumbnailSource(
  onFrame: (frame: ThumbFrame) => void,
  onMiss: () => void,
): ThumbnailSource {
  let timer = 0;
  let active = false;
  let inFlight = false;
  let generation = 0;
  let pending = false;
  let retryDelay = 0;

  function clearTimer(): void {
    if (timer === 0) return;
    window.clearTimeout(timer);
    timer = 0;
  }

  async function tick(): Promise<void> {
    if (!active || inFlight) return;
    inFlight = true;
    pending = false;
    const requestedGeneration = generation;
    const started = performance.now();
    let delay = THUMB_INTERVAL_MS;
    try {
      const frame = await fetchThumbnail();
      if (requestedGeneration !== generation) return;
      if (frame) {
        retryDelay = 0;
        // 同步的原生捕获越慢，留给壁纸和桌面合成的时间越长。
        delay = Math.max(delay, Math.min(MAX_CAPTURE_DELAY_MS, (performance.now() - started) * 2));
        onFrame(frame);
      } else {
        retryDelay = retryDelay === 0
          ? FIRST_RETRY_DELAY_MS
          : Math.min(MAX_RETRY_DELAY_MS, retryDelay * 2);
        delay = retryDelay;
        onMiss();
      }
    } catch (err) {
      console.debug("[wp] thumbnail tick failed", err);
    } finally {
      inFlight = false;
      if (active) {
        if (pending) {
          void tick();
        } else {
          timer = window.setTimeout(() => {
            timer = 0;
            void tick();
          }, delay);
        }
      }
    }
  }

  return {
    start(): void {
      if (active) return;
      active = true;
      pending = true;
      void tick();
    },
    stop(): void {
      active = false;
      generation += 1;
      pending = false;
      retryDelay = 0;
      clearTimer();
    },
    request(): void {
      if (!active) return;
      clearTimer();
      pending = true;
      void tick();
    },
  };
}
