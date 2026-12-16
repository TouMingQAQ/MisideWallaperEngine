import type { ThumbFrame } from "./thumbnail";

const STORE = "covers";
const MAX_COVERS = 96;
const MEMORY_COVERS = 24;
const MAX_BYTES = 160 * 1024;
const MAX_EDGE = 640;

interface StoredCover {
  wallpaperId: string;
  capturedAt: number;
  blob: Blob;
}

type Listener = (url: string | null) => void;

interface CoverState {
  listeners: Set<Listener>;
  generation: number;
  blob: Blob | null;
  url: string | null;
  loading: Promise<void> | null;
  loaded: boolean;
  capturing: boolean;
}

const states = new Map<string, CoverState>();
const memory = new Map<string, Blob>();
let database: Promise<IDBDatabase | null> | undefined;

function openDatabase(): Promise<IDBDatabase | null> {
  return (database ??= new Promise((resolve) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open("wallpaper-cover-cache", 1);
    } catch {
      resolve(null);
      return;
    }
    let blocked = false;
    request.onblocked = () => {
      blocked = true;
      resolve(null);
    };
    request.onerror = () => resolve(null);
    request.onupgradeneeded = () => {
      request.result
        .createObjectStore(STORE, { keyPath: "wallpaperId" })
        .createIndex("capturedAt", "capturedAt");
    };
    request.onsuccess = () => {
      const db = request.result;
      if (blocked) {
        db.close();
        return;
      }
      db.onversionchange = () => {
        db.close();
        database = undefined;
      };
      resolve(db);
    };
  }));
}

async function readStoredCover(wallpaperId: string): Promise<Blob | null> {
  const db = await openDatabase();
  if (!db) return null;
  return new Promise((resolve) => {
    const tx = db.transaction(STORE, "readonly");
    const request = tx.objectStore(STORE).get(wallpaperId);
    request.onsuccess = () => {
      const cover = request.result as StoredCover | undefined;
      resolve(cover?.blob ?? null);
    };
    tx.onabort = () => resolve(null);
  });
}

function pruneStoredCovers(store: IDBObjectStore): void {
  const count = store.count();
  count.onsuccess = () => {
    let excess = count.result - MAX_COVERS;
    if (excess <= 0) return;
    const oldest = store.index("capturedAt").openKeyCursor();
    oldest.onsuccess = () => {
      const cursor = oldest.result;
      if (!cursor) return;
      store.delete(cursor.primaryKey);
      if (--excess > 0) cursor.continue();
    };
  };
}

async function saveStoredCover(
  cover: StoredCover,
  isCurrent: () => boolean,
): Promise<Blob> {
  const db = await openDatabase();
  if (!db || !isCurrent()) return cover.blob;
  return new Promise((resolve) => {
    const tx = db.transaction(STORE, "readwrite");
    const store = tx.objectStore(STORE);
    const existing = store.get(cover.wallpaperId);
    let blob = cover.blob;
    existing.onsuccess = () => {
      if (!isCurrent()) return;
      const previous = existing.result as StoredCover | undefined;
      if (previous) {
        blob = previous.blob;
        return;
      }
      // 读写同一事务，多个 WebView 同时捕获时也保留先写入的封面。
      store.add(cover);
      pruneStoredCovers(store);
    };
    tx.oncomplete = () => resolve(blob);
    tx.onabort = () => resolve(blob);
  });
}

async function deleteStoredCover(wallpaperId: string): Promise<void> {
  const db = await openDatabase();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(STORE, "readwrite");
    tx.objectStore(STORE).delete(wallpaperId);
    tx.oncomplete = () => resolve();
    tx.onabort = () => resolve();
  });
}

function getState(wallpaperId: string): CoverState {
  const existing = states.get(wallpaperId);
  if (existing) return existing;
  const blob = memory.get(wallpaperId) ?? null;
  const state: CoverState = {
    listeners: new Set(),
    generation: 0,
    blob,
    url: null,
    loading: null,
    loaded: blob !== null,
    capturing: false,
  };
  states.set(wallpaperId, state);
  return state;
}

function releaseState(wallpaperId: string, state: CoverState): void {
  if (state.listeners.size > 0) return;
  if (state.url) URL.revokeObjectURL(state.url);
  state.url = null;
  if (!state.loading && !state.capturing) states.delete(wallpaperId);
}

function publish(wallpaperId: string, state: CoverState, blob: Blob | null): void {
  const previousUrl = state.url;
  state.blob = blob;
  if (blob) {
    memory.delete(wallpaperId);
    memory.set(wallpaperId, blob);
    if (memory.size > MEMORY_COVERS) {
      const oldest = memory.keys().next();
      if (!oldest.done) memory.delete(oldest.value);
    }
  } else {
    memory.delete(wallpaperId);
  }
  state.url = blob && state.listeners.size ? URL.createObjectURL(blob) : null;
  if (previousUrl !== state.url) {
    for (const listener of state.listeners) listener(state.url);
  }
  if (previousUrl) URL.revokeObjectURL(previousUrl);
}

function loadCover(wallpaperId: string, state: CoverState): Promise<void> | null {
  if (state.loaded) return null;
  if (state.loading) return state.loading;
  const generation = state.generation;
  state.loading = readStoredCover(wallpaperId)
    .catch(() => null)
    .then((blob) => {
      if (generation !== state.generation) return;
      state.loading = null;
      state.loaded = true;
      if (blob) publish(wallpaperId, state, blob);
      releaseState(wallpaperId, state);
    });
  return state.loading;
}

async function encodeCover(image: ImageData): Promise<Blob | null> {
  const scale = Math.min(1, MAX_EDGE / Math.max(image.width, image.height));
  const width = Math.max(1, Math.round(image.width * scale));
  const height = Math.max(1, Math.round(image.height * scale));
  const bitmap = await createImageBitmap(image, {
    resizeWidth: width,
    resizeHeight: height,
    resizeQuality: "medium",
  });
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d", { alpha: false });
  try {
    if (!ctx) return null;
    ctx.drawImage(bitmap, 0, 0);
  } finally {
    bitmap.close();
  }
  for (const quality of [0.8, 0.55, 0.3]) {
    const blob = await new Promise<Blob | null>((resolve) =>
      canvas.toBlob(resolve, "image/jpeg", quality),
    );
    if (blob && blob.size > 0 && blob.size <= MAX_BYTES) return blob;
  }
  return null;
}

/** 订阅期间借用对象 URL。切换 ID 时清掉旧图的 src，再取消订阅。 */
export function watchCover(wallpaperId: string, onChange: Listener): () => void {
  const state = getState(wallpaperId);
  const listener: Listener = (url) => onChange(url);
  state.listeners.add(listener);
  if (!state.url && state.blob) state.url = URL.createObjectURL(state.blob);
  listener(state.url);
  void loadCover(wallpaperId, state);
  return () => {
    if (state.listeners.delete(listener)) releaseState(wallpaperId, state);
  };
}

/** 在实时帧匹配当前 ID 时调用。仅在缓存缺失时异步编码并保存。 */
export function captureCover(wallpaperId: string, frame: ThumbFrame | ImageData): void {
  if (!wallpaperId || memory.has(wallpaperId)) return;
  const image = "image" in frame ? frame.image : frame;
  if (image.width < 2 || image.height < 2) return;
  const state = getState(wallpaperId);
  if (state.capturing || state.blob) return;
  state.capturing = true;
  const generation = state.generation;
  const isCurrent = () => state.generation === generation;

  void (async () => {
    try {
      await loadCover(wallpaperId, state);
      if (state.blob || !isCurrent()) return;
      const blob = await encodeCover(image);
      if (!blob || !isCurrent()) return;
      const stored = await saveStoredCover({ wallpaperId, blob, capturedAt: Date.now() }, isCurrent)
        .catch(() => blob);
      if (isCurrent()) publish(wallpaperId, state, stored);
    } catch (err) {
      console.debug("[wp] cover capture failed", err);
    } finally {
      if (isCurrent()) {
        state.capturing = false;
        releaseState(wallpaperId, state);
      }
    }
  })();
}

/** 删除条目时释放内存和持久记录，使同 ID 当前正在编码的帧失效。 */
export function removeCover(wallpaperId: string): void {
  const state = states.get(wallpaperId);
  if (state) {
    state.generation++;
    state.loading = null;
    state.loaded = true;
    state.capturing = false;
    publish(wallpaperId, state, null);
    releaseState(wallpaperId, state);
  }
  memory.delete(wallpaperId);
  void deleteStoredCover(wallpaperId).catch(() => {});
}
