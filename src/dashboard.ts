/**
 * src/dashboard.ts
 * 主界面：壁纸预览、播放控制、音频律动和音频来源。
 */
import {
  api,
  EV,
  safeListen,
  type AudioFramePayload,
  type AudioTarget,
  type ImportProgress,
  type WallpaperEntry,
} from "./api";
import {
  getAudioStatus,
  getImportProgress,
  getRuntime,
  getSettings,
  isBackendReady,
  lang,
  onLangChange,
  reportFailure,
  store,
  subscribeAudioStatus,
  subscribeImportProgress,
  subscribeRuntime,
  subscribeSettings,
  t,
} from "./state";
import { clamp, fmtBytes, fmtDateTime, h, icon, modalConfirm } from "./ui";
import type { TabId } from "./tabs";
import type { SettingsDialog } from "./settings-dialog";
import { createVisualizer } from "./visualizer";
import { createMitaTab } from "./params";
import { captureCover, watchCover } from "./covers";
import {
  clearThumbnail,
  createThumbnailSource,
  drawThumbnail,
  type ThumbFrame,
} from "./thumbnail";

/** 音频目标列表轮询间隔 */
const TARGET_POLL_MS = 1200;
/** 峰值条的保持 / 衰减刷新间隔 */
const PEAK_TICK_MS = 160;
const PEAK_DECAY = 0.88;
const PREVIEW_MISS_MS = 2000;

type WallpaperAction = "start" | "reload" | "stop" | "pause";

const ACTION_LABEL = {
  start: "dash.previewStarting",
  reload: "dash.previewReloading",
  stop: "dash.previewStopping",
  pause: "dash.previewUpdating",
} as const;

export interface Dashboard {
  element: HTMLElement;
  /** 语言切换等需要整体重刷时调用 */
  refresh(): void;
  /** 首次挂载后调用：拉库列表、起轮询 */
  init(): void;
  /** 打开设置弹窗（main.ts / 空状态按钮用） */
  openSettings(tab?: TabId): void;
  toggleMita(): void;
}

export function createDashboard(dialog: SettingsDialog, volumeBox: HTMLElement): Dashboard {
  /* ==================================================================== *
   * 状态
   * ==================================================================== */

  let library: WallpaperEntry[] = [];
  let targets: AudioTarget[] = [];
  let requestedProcess: string | null = null;
  let targetPollTimer = 0;
  let peakTimer = 0;
  let targetsLoading = false;
  const peakHold = new Map<string, number>();
  let lastFrame: ThumbFrame | null = null;
  let previewSource = "";
  let lastFrameAt = 0;
  let coverId = "";
  let unwatchCover: (() => void) | undefined;
  let pendingAction: WallpaperAction | null = null;
  let confirmOpen = false;

  /* ==================================================================== *
   * 左栏：可视化
   * ==================================================================== */

  const visualizer = createVisualizer();

  const vizCard = h(
    "section",
    { cls: "card dash__viz" },
    h(
      "div",
      { cls: "card__head" },
      h(
        "div",
        {},
        h("h2", { cls: "card__title", text: t("dash.visualizer") }),
      ),
    ),
    h("div", { cls: "card__body dash__viz-body" }, visualizer.element),
  );

  /* ==================================================================== *
   * 左栏下半：当前监听进程
   * ==================================================================== */

  const audioToggleInput = h("input", { type: "checkbox" });
  audioToggleInput.checked = getSettings().audioEnabled;
  const audioToggle = h(
    "label",
    { cls: "switch", title: t("audio.enabled") },
    audioToggleInput,
    h("span", { cls: "switch__track" }),
  );
  audioToggleInput.addEventListener("change", () => {
    void store.setAudioEnabled(audioToggleInput.checked);
  });

  const openAudioSettingsBtn = h("button", {
    cls: "btn btn--sm btn--ghost",
    html: `${icon("audio", 14)}<span>${t("dialog.tabAudio")}</span>`,
  });
  openAudioSettingsBtn.addEventListener("click", () => dialog.open("audio"));

  const sourceBadge = h("span", { cls: "badge" });
  const targetList = h("div", { cls: "target-list" });
  const targetEmpty = h("div", { cls: "muted target-empty" });

  const listenBody = h(
    "div",
    { cls: "dash__listen" },
    h(
      "div",
      { cls: "dash__listen-head" },
      audioToggle,
      h("span", { cls: "dash__listen-label", text: t("audio.enabled") }),
      sourceBadge,
      h("div", { cls: "toolbar__spacer" }),
      openAudioSettingsBtn,
    ),
    targetList,
    targetEmpty,
  );

  const listenCard = h(
    "section",
    { cls: "card dash__listen-card" },
    h(
      "div",
      { cls: "card__head" },
      h(
        "div",
        {},
        h("h2", { cls: "card__title", text: t("dash.listening") }),
      ),
    ),
    h("div", { cls: "card__body" }, listenBody),
  );
  const audioSide = h("div", { cls: "dash__side" }, vizCard, listenCard);
  const mita = createMitaTab();
  const mitaHeading = h("h2", { cls: "card__title", attrs: { tabindex: "-1" } });
  const closeMita = h("button", { cls: "btn btn--icon", type: "button", html: icon("close", 16) });
  const mitaSide = h("section", { cls: "card dash__mita", id: "dashboard-mita" },
    h("div", { cls: "card__head" }, mitaHeading, closeMita), mita.element);
  mitaSide.hidden = true;
  let mitaTrigger: HTMLElement | null = null;

  function toggleMita(): void {
    const opening = mitaSide.hidden;
    mitaSide.hidden = !opening;
    audioSide.hidden = opening;
    if (opening) {
      mitaTrigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      mitaTrigger?.setAttribute("aria-expanded", "true");
      mita.onShow?.();
      mitaHeading.focus({ preventScroll: true });
    } else {
      mita.onHide?.();
      mitaTrigger?.setAttribute("aria-expanded", "false");
      mitaTrigger?.focus({ preventScroll: true });
    }
  }
  closeMita.addEventListener("click", toggleMita);

  /* ==================================================================== *
   * 右栏：当前壁纸预览
   * ==================================================================== */

  const thumbCanvas = h("canvas", { cls: "thumb__canvas" });
  const coverImage = h("img", { cls: "thumb__cover", attrs: { alt: "", decoding: "async" } });
  coverImage.hidden = true;
  const thumbInner = h("div", { cls: "thumb__inner" }, coverImage, thumbCanvas);
  const placeholderIcon = h("div", { cls: "thumb__icon", html: icon("monitor", 25) });
  const placeholderText = h("div", { cls: "thumb__text" });
  const placeholderHint = h("div", { cls: "thumb__hint" });
  const resumeOverlay = h("button", { cls: "btn btn--primary", type: "button" });
  const thumbPlaceholder = h("div", { cls: "thumb__placeholder" }, placeholderIcon, placeholderText, placeholderHint, resumeOverlay);
  const expandPreview = h("button", { cls: "btn btn--icon thumb__expand", type: "button", html: icon("expand", 17) });
  const thumbBox = h("div", { cls: "thumb" }, thumbInner, thumbPlaceholder, expandPreview);
  const thumbSlot = h("div", { cls: "thumb-slot" }, thumbBox);
  const expandedTitle = h("h2", { cls: "preview-dialog__title", id: "expanded-preview-title" });
  const collapsePreview = h("button", { cls: "btn btn--icon", type: "button", html: icon("close", 18) });
  const expanded = h(
    "dialog", { cls: "preview-dialog", attrs: { "aria-labelledby": expandedTitle.id } },
    h("div", { cls: "preview-dialog__head" }, expandedTitle, collapsePreview),
  );

  const wpName = h("div", { cls: "dash__wp-name" });
  const wpMeta = h("div", { cls: "dash__wp-meta" });
  const wpStatus = h("span", { cls: "badge" });
  const wpActionStatus = h("div", { cls: "sr-only", attrs: { role: "status" } });

  const previewBtn = h("button", { cls: "btn" });
  const applyBtn = h("button", { cls: "btn btn--primary" });
  const stopBtn = h("button", { cls: "btn dash__stop" });
  const reloadBtn = h("button", { cls: "btn" });
  const pauseBtn = h("button", { cls: "btn btn--primary" });
  const menuTrigger = h("summary", { cls: "btn btn--icon", html: icon("more", 18) });
  const switchPreviewBtn = h("button", { cls: "btn" });
  const more = h("details", { cls: "dash__more" }, menuTrigger,
    h("div", { cls: "dash__menu" }, switchPreviewBtn, stopBtn));
  const actions = h(
    "div",
    { cls: "dash__actions" },
    applyBtn,
    pauseBtn,
    previewBtn,
    reloadBtn,
    more,
  );

  const importBtn = h("button", { cls: "btn btn--primary" });
  importBtn.addEventListener("click", () => dialog.importWallpaper());
  const libraryBtn = h("button", { cls: "btn" });
  libraryBtn.addEventListener("click", () => dialog.open("library"));
  const emptyActions = h("div", { cls: "dash__actions" }, importBtn, libraryBtn);

  // 导入进度（拖 zip 进窗口时主界面上也要有反馈，否则用户只看到窗口"没反应"）
  const importPhase = h("span", { cls: "dash__import-phase" });
  const importPercent = h("span", { cls: "mono" });
  const importCurrent = h("div", { cls: "dash__import-current" });
  const importChip = h(
    "div",
    { cls: "dash__import" },
    h("div", { cls: "progress__top" }, importPhase, importPercent),
    h("div", { cls: "progress__track" }, h("div", { cls: "progress__fill" })),
    importCurrent,
  );
  importChip.hidden = true;

  const wallpaperCard = h(
    "section",
    { cls: "card dash__wallpaper" },
    h(
      "div",
      { cls: "card__head" },
      h("h2", { cls: "card__title", text: t("dash.wallpaper") }),
      wpStatus,
    ),
    h(
      "div",
      { cls: "card__body dash__wallpaper-body" },
      importChip,
      thumbSlot,
      h("div", { cls: "dash__wp-info" }, wpName, wpMeta),
      emptyActions,
      actions,
      wpActionStatus,
      volumeBox,
    ),
  );

  /* ==================================================================== *
   * 页面骨架
   * ==================================================================== */

  const grid = h(
    "div",
    { cls: "dash__grid" },
    wallpaperCard,
    h("div", { cls: "dash__side-slot" }, audioSide, mitaSide),
  );
  const element = h("div", { cls: "dash" }, grid, expanded);

  /* ==================================================================== *
   * 缩略图
   * ==================================================================== */

  const thumbs = createThumbnailSource(
    (frame) => {
      lastFrame = frame;
      lastFrameAt = performance.now();
      updatePreviewOverlay();
      drawThumbnail(thumbCanvas, frame);
      const id = getRuntime().wallpaperId;
      if (id) captureCover(id, frame);
    },
    () => updatePreviewOverlay(),
  );

  function updatePreviewOverlay(): void {
    const state = getRuntime();
    const hasWallpaper = Boolean(activeEntry());
    const paused = state.paused || state.userPaused || state.autoPaused;
    const stale = performance.now() - lastFrameAt >= PREVIEW_MISS_MS;
    const text = pendingAction ? t(ACTION_LABEL[pendingAction])
      : !hasWallpaper ? t("dash.noWallpaper")
      : state.mode === "stopped" || !state.pid ? t("dash.previewStopped")
      : paused ? t(state.autoPaused && !state.userPaused ? "status.pausedAuto" : "dash.previewPaused")
      : stale ? t("dash.previewUnavailable")
      : !lastFrame ? t("dash.previewLoading") : "";
    const hint = !hasWallpaper && !pendingAction ? t("dash.noWallpaperHint")
      : state.autoPaused && state.occluded ? t("status.occluded") : "";
    if (placeholderText.textContent !== text) placeholderText.textContent = text;
    if (placeholderHint.textContent !== hint) placeholderHint.textContent = hint;
    placeholderHint.hidden = hint.length === 0;
    thumbPlaceholder.hidden = text.length === 0;
    thumbBox.classList.toggle("has-frame", lastFrame !== null);
    coverImage.hidden = !coverImage.hasAttribute("src") || Boolean(lastFrame);
    resumeOverlay.hidden = !state.userPaused || pendingAction !== null || !isBackendReady();
    expandPreview.hidden = expanded.open || !lastFrame;
  }

  function shouldPoll(): boolean {
    if (document.visibilityState !== "visible") return false;
    if (dialog.isOpen() || confirmOpen || pendingAction !== null) return false;
    const state = getRuntime();
    if (state.mode === "stopped" || state.pid === 0) return false;
    if (state.paused || state.userPaused || state.autoPaused) return false;
    return true;
  }

  let polling = false;
  function syncCover(id: string): void {
    if (id === coverId) return;
    coverImage.removeAttribute("src");
    coverImage.hidden = true;
    thumbBox.classList.remove("has-cover");
    unwatchCover?.();
    coverId = id;
    unwatchCover = id ? watchCover(id, (url) => {
      if (url) coverImage.src = url;
      else coverImage.removeAttribute("src");
      coverImage.hidden = !url || lastFrame !== null;
      thumbBox.classList.toggle("has-cover", Boolean(url));
    }) : undefined;
  }

  function syncThumbnailPolling(): void {
    const state = getRuntime();
    const source = state.pid ? `${state.wallpaperId}:${state.pid}:${state.startedAtMs}` : "";
    if (source !== previewSource) {
      thumbs.stop();
      polling = false;
      previewSource = source;
      lastFrame = null;
      clearThumbnail(thumbCanvas);
    }
    syncCover(activeId());
    if (shouldPoll()) {
      if (!polling) {
        polling = true;
        lastFrameAt = performance.now();
        thumbs.start();
      }
    } else if (polling) {
      polling = false;
      thumbs.stop();
    }
    updatePreviewOverlay();
  }

  document.addEventListener("visibilitychange", () => syncThumbnailPolling());

  const thumbObserver = new ResizeObserver(([entry]) => {
    if (!entry) return;
    if (lastFrame) drawThumbnail(thumbCanvas, lastFrame, entry.contentRect);
    else clearThumbnail(thumbCanvas, entry.contentRect);
  });
  thumbObserver.observe(thumbCanvas);

  function openExpandedPreview(): void {
    if (expanded.open || !lastFrame) return;
    expanded.append(thumbBox);
    expanded.showModal();
    expandPreview.hidden = true;
    collapsePreview.focus();
  }

  expandPreview.addEventListener("click", openExpandedPreview);
  thumbInner.addEventListener("dblclick", () => {
    if (expanded.open) expanded.close();
    else openExpandedPreview();
  });
  collapsePreview.addEventListener("click", () => expanded.close());
  expanded.addEventListener("close", () => {
    thumbSlot.append(thumbBox);
    updatePreviewOverlay();
    if (lastFrame) expandPreview.focus();
  });

  /* ==================================================================== *
   * 音频目标列表
   * ==================================================================== */

  const targetRows = new Map<string, ReturnType<typeof makeTargetRow>>();

  function renderTargets(): void {
    const status = getAudioStatus();
    const settings = getSettings();
    const current = requestedProcess ?? (settings.audioSource === "process" ? settings.audioProcess : "");
    const seen = new Set([""]);
    updateTargetRow("", t("dash.targetAuto"), t("audio.targetAutoHint"), "", false, current === "");
    for (const target of targets) {
      if (!target.processName || seen.has(target.processName)) continue;
      seen.add(target.processName);
      const playing = target.sessionState === "active" && (target.sessionPeak > 0.001 || target.mediaStatus === "playing");
      const media = target.mediaTitle
        ? [target.mediaTitle, target.mediaArtist].filter(Boolean).join(" · ")
        : target.title;
      updateTargetRow(
        target.processName, target.processName, media,
        t("audio.targetPid", [target.pid]), playing, current === target.processName,
      );
    }
    for (const [key, row] of targetRows) {
      if (seen.has(key)) continue;
      if (row.input === document.activeElement) targetRows.get("")?.input.focus();
      row.element.remove();
      targetRows.delete(key);
      peakHold.delete(key);
    }
    targetEmpty.hidden = targets.length > 0;
    targetEmpty.textContent = t("dash.targetsEmpty");

    const sourceName = status.processName || (status.source === "process" ? settings.audioProcess : "");
    sourceBadge.hidden = !status.enabled || !sourceName;
    sourceBadge.textContent = sourceName;
    sourceBadge.title = status.pid > 0 ? t("audio.targetPid", [status.pid]) : "";
    sourceBadge.className = `badge${status.running ? " badge--ok" : ""}`;
  }

  function updateTargetRow(key: string, name: string, subtitle: string, detail: string, playing: boolean, checked: boolean): void {
    let row = targetRows.get(key);
    if (!row) {
      row = makeTargetRow(key);
      targetRows.set(key, row);
      targetList.append(row.element);
    }
    row.input.checked = checked;
    row.element.classList.toggle("is-active", checked);
    row.element.title = detail;
    if (row.name.textContent !== name) row.name.textContent = name;
    const description = subtitle || (key ? t(playing ? "audio.targetPlaying" : "audio.targetSilent") : "");
    if (row.subtitle.textContent !== description) row.subtitle.textContent = description;
  }

  function makeTargetRow(key: string) {
    const input = h("input", { type: "radio", attrs: { name: "audio-target" } });
    input.addEventListener("change", () => {
      if (!input.checked) return;
      void selectTarget(key);
    });

    const fill = h("div", { cls: "meter__fill" });
    const peakBar = h(
      "div",
      { cls: "target__peak", attrs: { "aria-hidden": "true" } },
      h("div", { cls: "meter__track target__peak-track" }, fill),
    );
    const name = h("div", { cls: "target-row__name" });
    const subtitle = h("div", { cls: "target-row__sub" });
    const element = h(
      "label",
      { cls: "target-row" },
      input,
      h("div", { cls: "target-row__text" }, name, subtitle),
      peakBar,
    );
    return { element, input, name, subtitle, fill };
  }

  async function selectTarget(processName: string): Promise<void> {
    if (requestedProcess !== null) {
      renderTargets();
      return;
    }
    requestedProcess = processName;
    renderTargets();
    try {
      await store.setAudioTarget(processName);
    } finally {
      requestedProcess = null;
      renderTargets();
    }
  }

  async function refreshTargets(): Promise<void> {
    if (targetsLoading) return;
    targetsLoading = true;
    try {
      const res = await api.listAudioTargets();
      if (res.ok) {
        targets = res.value;
        for (const target of targets) {
          const key = target.processName;
          if (key) peakHold.set(key, Math.max(peakHold.get(key) ?? 0, target.sessionPeak));
        }
        renderTargets();
      } else if (!res.canceled && !res.unavailable) {
        reportFailure(res);
      }
    } finally {
      targetsLoading = false;
    }
  }

  function tickPeaks(): void {
    const status = getAudioStatus();
    for (const [key, { fill }] of targetRows) {
      const current = peakHold.get(key) ?? 0;
      const next = key ? current * PEAK_DECAY : (peakHold.get(status.processName) ?? 0);
      peakHold.set(key, next);
      const width = `${(clamp(next, 0, 1) * 100).toFixed(1)}%`;
      if (fill.style.width !== width) fill.style.width = width;
    }
  }

  /* ==================================================================== *
   * 导入进度
   * ==================================================================== */

  function renderImportProgress(): void {
    const progress = getImportProgress();
    if (!progress) {
      importChip.hidden = true;
      return;
    }
    importChip.hidden = false;
    const labels: Record<ImportProgress["phase"], string> = {
      reading: t("library.progress.reading"),
      extracting: t("library.progress.extracting"),
      finalizing: t("library.progress.finalizing"),
      done: t("library.progress.done"),
    };
    const pct = Number.isFinite(progress.percent)
      ? Math.min(100, Math.max(0, progress.percent))
      : 0;
    importPhase.textContent = labels[progress.phase] ?? progress.phase;
    const counts =
      progress.totalFiles > 0
        ? ` · ${t("library.progress.files", [progress.files, progress.totalFiles])}`
        : "";
    importPercent.textContent = `${pct.toFixed(0)}%${counts}`;
    importCurrent.textContent = progress.current || "";
    importCurrent.hidden = progress.current === "";
    const fill = importChip.querySelector<HTMLElement>(".progress__fill");
    if (fill) fill.style.width = `${pct}%`;
  }

  /* ==================================================================== *
   * 壁纸卡片
   * ==================================================================== */

  function activeEntry(): WallpaperEntry | null {
    const id = getRuntime().wallpaperId || getSettings().activeWallpaper;
    if (!id) return null;
    return library.find((item) => item.id === id) ?? null;
  }

  function activeId(): string {
    return getRuntime().wallpaperId || getSettings().activeWallpaper;
  }

  function labelButton(button: HTMLButtonElement, glyph: string, label: string): void {
    if (button.textContent !== label || button.dataset.icon !== glyph) {
      button.dataset.icon = glyph;
      button.innerHTML = `${icon(glyph, 16)}<span>${label}</span>`;
    }
  }

  function renderWallpaper(): void {
    const entry = activeEntry();
    const state = getRuntime();
    const backendUp = isBackendReady();
    const running = state.mode !== "stopped" && state.pid !== 0;
    const busy = pendingAction !== null;
    const runnable = Boolean(entry && !entry.broken && !entry.missingExe);
    wpName.hidden = !entry;
    const name = entry?.name ?? "";
    if (wpName.textContent !== name) wpName.textContent = name;
    wpMeta.hidden = !entry;
    const message = entry?.broken ? t("library.card.broken")
      : entry?.missingExe ? t("library.card.missingExe") : "";
    if (wpMeta.textContent !== message) wpMeta.textContent = message;
    wpName.title = entry ? [entry.name,
      entry.unityVersion ? t("library.card.unity", [entry.unityVersion]) : "",
      fmtBytes(entry.sizeBytes), t("library.card.files", [entry.fileCount]),
      t("library.card.imported", [fmtDateTime(entry.importedAt, lang())]),
    ].filter(Boolean).join(" · ") : "";

    const status = pendingAction ? t(ACTION_LABEL[pendingAction])
      : state.userPaused ? t("status.pausedUser")
      : state.autoPaused ? t("status.pausedAuto")
      : state.mode === "preview" ? t("status.preview")
      : state.mode === "desktop" ? t("status.desktop") : t("status.stopped");
    if (wpStatus.textContent !== status) wpStatus.textContent = status;
    wpStatus.className = `badge${running && !state.paused && !busy ? " badge--ok" : ""}`;
    wpStatus.title = running ? [t("status.pid", [state.pid]),
      state.memoryMb > 0 && t("status.memory", [Math.round(state.memoryMb)]),
      state.autoPaused && state.occluded && t("status.occluded"),
    ].filter(Boolean).join(" · ") : "";
    const announcedAction = pendingAction ? status : "";
    if (wpActionStatus.textContent !== announcedAction) wpActionStatus.textContent = announcedAction;

    labelButton(applyBtn, "desktop", pendingAction === "start" ? status : t("action.apply"));
    labelButton(previewBtn, "play", t("action.preview"));
    labelButton(switchPreviewBtn, "play", t("action.preview"));
    labelButton(stopBtn, "stop", t("action.stop"));
    labelButton(reloadBtn, "reload", pendingAction === "reload" ? status : t("action.reload"));
    const resume = state.userPaused;
    labelButton(pauseBtn, resume ? "play" : "pause", t(resume ? "action.resume" : "action.pause"));
    labelButton(resumeOverlay, "play", t("action.resume"));

    emptyActions.hidden = Boolean(entry) || running;
    actions.hidden = !entry && !running;
    volumeBox.hidden = !entry && !running;
    importBtn.disabled = !backendUp;
    applyBtn.hidden = running && state.mode !== "preview";
    applyBtn.disabled = !runnable || !backendUp || busy;
    previewBtn.hidden = running || !runnable;
    previewBtn.disabled = !backendUp || busy;
    switchPreviewBtn.hidden = state.mode === "preview" || !runnable;
    switchPreviewBtn.disabled = !backendUp || busy;
    pauseBtn.hidden = !running;
    pauseBtn.disabled = !backendUp || busy || (state.autoPaused && !state.userPaused);
    pauseBtn.title = state.autoPaused && !state.userPaused ? t("status.pausedAuto") : "";
    reloadBtn.hidden = !running;
    reloadBtn.disabled = !backendUp || busy;
    stopBtn.disabled = !backendUp || busy;
    more.hidden = !running;
    if (more.hidden) more.open = false;
    updatePreviewOverlay();
  }

  async function runWallpaperAction(action: WallpaperAction, run: () => Promise<unknown>): Promise<void> {
    if (pendingAction || !isBackendReady()) return;
    pendingAction = action;
    more.open = false;
    renderWallpaper();
    syncThumbnailPolling();
    try {
      await run();
    } finally {
      pendingAction = null;
      renderWallpaper();
      syncThumbnailPolling();
    }
  }

  pauseBtn.addEventListener("click", () => void runWallpaperAction("pause", store.togglePause));
  resumeOverlay.addEventListener("click", () => void runWallpaperAction("pause", store.togglePause));
  stopBtn.addEventListener("click", () => void runWallpaperAction("stop", store.stop));
  reloadBtn.addEventListener("click", () => void runWallpaperAction("reload", store.reload));
  applyBtn.addEventListener("click", () => void runWallpaperAction("start", () => store.apply(activeId())));
  previewBtn.addEventListener("click", () => void runWallpaperAction("start", () => store.preview(activeId())));
  switchPreviewBtn.addEventListener("click", async () => {
    const id = activeId();
    const pid = getRuntime().pid;
    confirmOpen = true;
    syncThumbnailPolling();
    try {
      const accepted = await modalConfirm({
        title: t("action.preview"), message: t("dash.previewSwitch"),
        confirmText: t("action.preview"), cancelText: t("action.close"),
      });
      if (accepted && id === activeId() && pid === getRuntime().pid) {
        await runWallpaperAction("start", () => store.preview(id));
      }
    } finally {
      confirmOpen = false;
      syncThumbnailPolling();
    }
  });
  document.addEventListener("pointerdown", (event) => {
    if (more.open && event.target instanceof Node && !more.contains(event.target)) more.open = false;
  });
  more.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && more.open) {
      more.open = false;
      menuTrigger.focus();
    }
  });

  /* ==================================================================== *
   * 文案刷新
   * ==================================================================== */

  function refresh(): void {
    audioToggleInput.checked = getSettings().audioEnabled;
    audioToggleInput.setAttribute("aria-label", t("audio.enabled"));
    const vizTitle = vizCard.querySelector(".card__title");
    if (vizTitle) vizTitle.textContent = t("dash.visualizer");
    const listenTitle = listenCard.querySelector(".card__title");
    if (listenTitle) listenTitle.textContent = t("dash.listening");
    listenBody.querySelector(".dash__listen-label")!.textContent = t("audio.enabled");
    openAudioSettingsBtn.innerHTML = `${icon("audio", 14)}<span>${t("dialog.tabAudio")}</span>`;
    const wpTitle = wallpaperCard.querySelector(".card__title");
    if (wpTitle) wpTitle.textContent = t("dash.wallpaper");
    mitaHeading.textContent = t("dialog.tabMita");
    closeMita.setAttribute("aria-label", t("action.close"));
    expandedTitle.textContent = t("dash.previewTitle");
    expandPreview.title = t("dash.previewExpand");
    expandPreview.setAttribute("aria-label", expandPreview.title);
    collapsePreview.title = t("action.close");
    collapsePreview.setAttribute("aria-label", collapsePreview.title);
    menuTrigger.title = t("dash.moreActions");
    menuTrigger.setAttribute("aria-label", menuTrigger.title);
    labelButton(importBtn, "download", t("dash.import"));
    labelButton(libraryBtn, "library", t("dash.openLibrary"));
    visualizer.refreshTexts();
    renderTargets();
    renderWallpaper();
    renderImportProgress();
  }

  /* ==================================================================== *
   * 事件订阅
   * ==================================================================== */

  const unsubs: Array<() => void> = [];
  unsubs.push(
    onLangChange(() => refresh()),
    subscribeRuntime(() => {
      renderWallpaper();
      syncThumbnailPolling();
    }),
    subscribeSettings(() => {
      audioToggleInput.checked = getSettings().audioEnabled;
      renderTargets();
      renderWallpaper();
      syncThumbnailPolling();
    }),
    subscribeAudioStatus(() => renderTargets()),
    subscribeImportProgress(() => renderImportProgress()),
    dialog.onOpenChange((open) => {
      syncThumbnailPolling();
      if (!mitaSide.hidden) {
        if (open) mita.onHide?.();
        else mita.onShow?.();
      }
    }),
  );

  void safeListen<WallpaperEntry[]>(EV.library, (payload) => {
    if (!Array.isArray(payload)) return;
    library = payload;
    renderWallpaper();
  });
  void safeListen<AudioFramePayload>(EV.audioFrame, (payload) => visualizer.push(payload));

  /* ==================================================================== *
   * 轮询
   * ==================================================================== */

  function startPolling(): void {
    if (targetPollTimer === 0) {
      targetPollTimer = window.setInterval(() => void refreshTargets(), TARGET_POLL_MS);
    }
    if (peakTimer === 0) {
      peakTimer = window.setInterval(() => tickPeaks(), PEAK_TICK_MS);
    }
  }

  function stopPolling(): void {
    if (targetPollTimer !== 0) {
      window.clearInterval(targetPollTimer);
      targetPollTimer = 0;
    }
    if (peakTimer !== 0) {
      window.clearInterval(peakTimer);
      peakTimer = 0;
    }
  }

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      startPolling();
      void refreshTargets();
    } else {
      stopPolling();
    }
  });

  /* ==================================================================== *
   * 初始化
   * ==================================================================== */

  function init(): void {
    refresh();
    startPolling();
    syncThumbnailPolling();
    void api.libraryList().then((res) => {
      if (res.ok) {
        library = res.value;
        renderWallpaper();
      }
    });
  }

  return {
    element,
    refresh,
    init,
    toggleMita,
    openSettings(tab?: TabId): void {
      dialog.open(tab);
    },
  };
}
