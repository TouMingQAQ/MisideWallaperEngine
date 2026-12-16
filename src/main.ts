/**
 * src/main.ts
 * 入口：单页仪表盘 + 设置弹窗 + 拖放导入 + 吐司。
 * 顶栏打开壁纸库、米塔调节面板和通用设置。
 */
import { api, EV, safeListen, type DragDropPayload } from "./api";
import {
  getRuntime,
  initStore,
  isBackendReady,
  lang,
  onLangChange,
  setImportProgress,
  setToastSink,
  store,
  subscribeRuntime,
  subscribeSettings,
  t,
  type Toast,
} from "./state";
import { h, icon } from "./ui";
import { createDashboard } from "./dashboard";
import { createSettingsDialog, type SettingsDialog } from "./settings-dialog";

/* ======================================================================== *
 * 顶栏导航与共享的壁纸音量控件
 * ======================================================================== */

function createTopBar(dialog: SettingsDialog, onToggleMita: () => void): {
  element: HTMLElement;
  volumeBox: HTMLElement;
  update(): void;
} {
  const brandName = h("div", { cls: "brand__name" });
  const brand = h(
    "div",
    { cls: "brand" },
    h("div", { cls: "brand__badge", attrs: { "aria-hidden": "true" } }),
    brandName,
  );

  const muteBtn = h("button", { cls: "btn btn--icon" });
  const libraryBtn = h("button", { cls: "btn btn--ghost", type: "button" });
  const mitaBtn = h("button", { cls: "btn btn--ghost", type: "button", attrs: {
    "aria-controls": "dashboard-mita", "aria-expanded": "false",
  } });
  const settingsBtn = h("button", { cls: "btn btn--ghost", type: "button" });
  libraryBtn.addEventListener("click", () => dialog.open("library"));
  mitaBtn.addEventListener("click", onToggleMita);
  settingsBtn.addEventListener("click", () => dialog.open("general"));

  const volumeRange = h("input", { type: "range" });
  volumeRange.min = "0";
  volumeRange.max = "1";
  volumeRange.step = "0.01";
  const volumeValue = h("span", { cls: "dash__volume-value mono", attrs: { "aria-hidden": "true" } });

  function updateVolumeValue(): void {
    const percent = `${Math.round(volumeRange.valueAsNumber * 100)}%`;
    if (volumeValue.textContent !== percent) volumeValue.textContent = percent;
    if (volumeRange.getAttribute("aria-valuetext") !== percent) {
      volumeRange.setAttribute("aria-valuetext", percent);
    }
  }
  volumeRange.addEventListener("input", () => {
    updateVolumeValue();
    store.setVolume(volumeRange.valueAsNumber);
  });
  volumeRange.addEventListener("pointerup", () => store.flushVolume());

  const volumeBox = h("div", { cls: "dash__volume" }, muteBtn, volumeRange, volumeValue);
  const element = h(
    "header",
    { cls: "topbar" },
    brand,
    h("nav", { cls: "topbar__actions" }, libraryBtn, mitaBtn, settingsBtn),
  );

  function renderStatic(): void {
    brandName.textContent = t("app.title");
    libraryBtn.innerHTML = `${icon("library", 16)}<span>${t("dialog.tabLibrary")}</span>`;
    mitaBtn.innerHTML = `${icon("sparkles", 16)}<span>${t("dialog.tabMita")}</span>`;
    settingsBtn.innerHTML = `${icon("settings", 15)}<span>${t("app.settings")}</span>`;
    settingsBtn.title = t("app.settings");
    volumeRange.title = t("dash.wallpaperVolume");
    volumeRange.setAttribute("aria-label", volumeRange.title);
  }

  function renderButtons(): void {
    const state = getRuntime();
    const backendUp = isBackendReady();
    volumeRange.disabled = !backendUp;
    muteBtn.disabled = !backendUp;

    muteBtn.innerHTML = icon(state.muted ? "mute" : "volume", 15);
    muteBtn.title = state.muted ? t("action.unmute") : t("action.mute");

    const volume = Math.round(state.volume * 100) / 100;
    if (volumeRange.valueAsNumber !== volume) volumeRange.valueAsNumber = volume;
    updateVolumeValue();
  }

  muteBtn.addEventListener("click", () => void store.setMuted(!getRuntime().muted));

  function update(): void {
    renderButtons();
  }
  renderStatic();
  onLangChange(renderStatic);

  return {
    element,
    volumeBox,
    update,
  };
}

/* ======================================================================== *
 * 吐司
 * ======================================================================== */

function mountToasts(host: HTMLElement): void {
  const live: HTMLDivElement[] = [];
  setToastSink((toast: Toast) => {
    const el = h("div", { cls: `toast toast--${toast.kind}`, text: toast.message });
    host.append(el);
    live.push(el);
    while (live.length > 5) live.shift()?.remove();
    window.setTimeout(() => {
      el.style.opacity = "0";
      el.style.transition = "opacity .25s";
      window.setTimeout(() => {
        el.remove();
        const idx = live.indexOf(el);
        if (idx >= 0) live.splice(idx, 1);
      }, 260);
    }, 4600);
  });
}

/** 拖放这类没有组件引用的场景用的轻量吐司 */
function rawToast(kind: "info" | "ok" | "warn" | "error", message: string): void {
  const host = document.getElementById("toasts");
  if (!host) {
    console.warn(`[wp] ${kind}: ${message}`);
    return;
  }
  const el = h("div", { cls: `toast toast--${kind}`, text: message });
  host.append(el);
  window.setTimeout(() => el.remove(), 4600);
}

/* ======================================================================== *
 * 界面侧崩溃捕捉：异常上报 + 心跳
 * ======================================================================== */

/**
 * WebView 这一侧出事（JS 异常 / 渲染进程卡死）时，Rust 日志里是不会自动有记录的。
 * 这里把未捕获异常报给后端，并每 3 秒发一次心跳 —— 后端看门狗发现心跳断了就能判定
 * 「界面渲染进程崩了」，而不是只看到用户说「窗口没了」。
 */
function installCrashReporting(): void {
  const report = (level: "error" | "warn", message: string): void => {
    void api.uiLog(level, message).catch(() => {});
  };

  window.addEventListener("error", (event) => {
    const detail =
      event.error instanceof Error
        ? `${event.error.message}\n${event.error.stack ?? ""}`
        : String(event.message);
    report(
      "error",
      `未捕获异常：${detail}（${event.filename}:${event.lineno}:${event.colno}）`,
    );
  });

  window.addEventListener("unhandledrejection", (event) => {
    const reason =
      event.reason instanceof Error
        ? `${event.reason.message}\n${event.reason.stack ?? ""}`
        : String(event.reason);
    report("error", `未处理的 Promise 拒绝：${reason}`);
  });

  const beat = (): void => {
    void api.uiHeartbeat().catch(() => {});
  };
  beat();
  window.setInterval(beat, 3000);
}

/* ======================================================================== *
 * 启动
 * ======================================================================== */

function boot(): void {
  const viewHost = document.getElementById("view");
  const topbarHost = document.getElementById("topbar");
  const toastsHost = document.getElementById("toasts");
  const overlay = document.getElementById("drop-overlay");
  const overlayText = document.getElementById("drop-overlay-text");
  const hintHost = document.getElementById("tray-hint");

  if (!viewHost || !topbarHost || !toastsHost || !overlay || !overlayText) {
    console.error("[wp] 页面骨架缺失，无法启动界面");
    return;
  }

  mountToasts(toastsHost);
  installCrashReporting();

  /* ---- 弹窗 + 仪表盘 ---- */
  const dialog = createSettingsDialog();
  const topBar = createTopBar(dialog, () => dashboard.toggleMita());
  const dashboard = createDashboard(dialog, topBar.volumeBox);

  topbarHost.replaceWith(topBar.element);
  viewHost.append(dashboard.element);
  dashboard.init();
  topBar.update();
  if (hintHost) hintHost.textContent = t("app.trayHint");

  /* ---- 订阅 ---- */
  subscribeRuntime(() => topBar.update());
  subscribeSettings(() => topBar.update());
  onLangChange(() => {
    if (hintHost) hintHost.textContent = t("app.trayHint");
    topBar.update();
  });

  /* ---- 拖放导入 ---- */
  let importingNow = false;

  async function importPath(path: string): Promise<void> {
    if (importingNow) return;
    if (!path.toLowerCase().endsWith(".zip")) {
      rawToast("warn", t("library.dropBad"));
      return;
    }
    importingNow = true;
    setImportProgress({
      phase: "reading",
      percent: 0,
      files: 0,
      totalFiles: 0,
      current: path,
      id: "",
    });
    try {
      const res = await api.importZip(path);
      if (!res.ok) {
        rawToast("error", res.unavailable ? t("backend.unavailable") : res.error);
        return;
      }
      rawToast("ok", t("library.imported", [res.value.name]));
      // 导入完成 → 打开设置弹窗停在「壁纸库」
      dialog.open("library");
    } catch (err) {
      console.error("[wp] drop import failed", err);
      rawToast("error", String(err));
    } finally {
      importingNow = false;
      setImportProgress(null);
    }
  }

  void safeListen<DragDropPayload>(EV.dragEnter, (payload) => {
    overlay.hidden = false;
    const count = Array.isArray(payload?.paths) ? payload.paths.length : 0;
    overlayText.textContent =
      count > 0 ? `${t("library.dropHint")}（${count}）` : t("library.dropHint");
  });
  void safeListen<DragDropPayload>(EV.dragOver, () => {
    overlay.hidden = false;
  });
  void safeListen<DragDropPayload>(EV.dragLeave, () => {
    overlay.hidden = true;
  });
  void safeListen<DragDropPayload>(EV.dragDrop, (payload) => {
    overlay.hidden = true;
    const paths = Array.isArray(payload?.paths) ? payload.paths : [];
    const zips = paths.filter((p) => typeof p === "string" && p.toLowerCase().endsWith(".zip"));
    if (zips.length === 0) {
      if (paths.length > 0) rawToast("warn", t("library.dropBad"));
      return;
    }
    void (async () => {
      for (const zip of zips) await importPath(zip);
    })();
  });

  /* ---- 初始化设置 ---- */
  void (async () => {
    await initStore();
    topBar.update();
    dashboard.refresh();
    if (!isBackendReady()) console.warn("[wp] 后端未就绪，界面以降级模式运行");

  })();

  document.documentElement.lang = lang();
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", boot);
} else {
  boot();
}
