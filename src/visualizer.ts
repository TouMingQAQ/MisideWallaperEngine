import type { AudioFramePayload } from "./api";
import { getSettings, subscribeSettings, t } from "./state";
import { clamp, h } from "./ui";

export interface Visualizer {
  element: HTMLElement;
  push(frame: AudioFramePayload): void;
  reset(): void;
  refreshTexts(): void;
}

const SPECTRUM_BINS = 128;
const BAR_COUNT = 56;
const WAVE_PAIRS = 128;
const IDLE_MS = 1500;
const METER_INTERVAL_MS = 125;
const IDLE_PAINT_MS = 32;
const PLOT_FONT = '10px "Microsoft YaHei UI", "Segoe UI", system-ui, sans-serif';

interface Meter {
  wrap: HTMLElement;
  fill: HTMLElement;
  value: HTMLElement;
  label: HTMLElement;
  level: number;
  displayed: number;
}

function makeMeter(cls = ""): Meter {
  const fill = h("div", { cls: `meter__fill ${cls}`.trim() });
  const track = h("div", { cls: "meter__track" }, fill);
  const value = h("span", { cls: "mono", text: "0.00" });
  const label = h("span");
  const wrap = h("div", { cls: "meter" }, label, track, value);
  return { wrap, fill, value, label, level: 0, displayed: -1 };
}

function makePlot(cls: string) {
  const canvas = h("canvas", { cls });
  return { canvas, ctx: canvas.getContext("2d"), width: 0, height: 0, dpr: 0 };
}

type Plot = ReturnType<typeof makePlot>;

function fitPlot(plot: Plot, dpr: number): void {
  const pixelWidth = Math.max(1, Math.round(plot.width * dpr));
  const pixelHeight = Math.max(1, Math.round(plot.height * dpr));
  if (plot.canvas.width !== pixelWidth) plot.canvas.width = pixelWidth;
  if (plot.canvas.height !== pixelHeight) plot.canvas.height = pixelHeight;
  plot.ctx?.setTransform(dpr, 0, 0, dpr, 0, 0);
  plot.dpr = dpr;
}

function readColors() {
  const css = getComputedStyle(document.documentElement);
  return {
    accent: css.getPropertyValue("--accent").trim() || "#4c8dff",
    violet: css.getPropertyValue("--accent-violet").trim() || "#a78bfa",
    grid: css.getPropertyValue("--border").trim() || "#262d39",
    text: css.getPropertyValue("--text-mute").trim() || "#6d7788",
  };
}

export function createVisualizer(): Visualizer {
  const spectrumPlot = makePlot("viz__spectrum");
  const wavePlot = makePlot("viz__wave");
  const rms = makeMeter();
  const peak = makeMeter("meter__fill--peak");
  const bass = makeMeter();
  const mid = makeMeter();
  const treble = makeMeter();
  const meters = [bass, mid, treble];
  const beatLabel = h("span");
  const beatEl = h("span", { cls: "beat" }, h("span", { cls: "beat__dot" }), beatLabel);
  const bpmEl = h("span", { cls: "badge" });
  const hint = h("div", { cls: "muted" });
  const meterRow = h("div", { cls: "viz__summary" }, ...meters.map((meter) => meter.wrap));
  const rhythm = h("div", { cls: "viz__meters" }, beatEl, bpmEl);
  const detailsLabel = h("summary");
  const details = h("details", { cls: "viz__details" }, detailsLabel, h("div", { cls: "viz__meters" }, rms.wrap, peak.wrap));
  const element = h("div", { cls: "viz" }, spectrumPlot.canvas, wavePlot.canvas, meterRow, rhythm, details, hint);

  const spectrum = new Float32Array(BAR_COUNT);
  const displayed = new Float32Array(BAR_COUNT);
  const peaks = new Float32Array(BAR_COUNT);
  const wave = new Float32Array(WAVE_PAIRS * 2);
  let colors = readColors();
  let spectrumFill: CanvasGradient | null = null;
  let spectrumGrid = new Path2D();
  let waveLabel = "";
  let audioEnabled = getSettings().audioEnabled;
  let lastFrameAt = -Infinity;
  let lastMeterAt = -Infinity;
  let beatUntil = 0;
  let bpm = 0;
  let shownBpm = -1;
  let wasIdle = true;
  let wasBeat = false;
  let framePending = false;
  let plotsDirty = true;
  let metersDirty = true;
  let moving = false;
  let rafId = 0;
  let wakeTimer: number | null = null;
  let wakeAt = Infinity;

  function rebuildSpectrum(): void {
    const { ctx, width, height } = spectrumPlot;
    if (!ctx || width === 0 || height === 0) return;
    spectrumFill = ctx.createLinearGradient(0, 0, width, 0);
    spectrumFill.addColorStop(0, colors.accent);
    spectrumFill.addColorStop(1, colors.violet);
    spectrumGrid = new Path2D();
    const usable = Math.max(0, height - 16);
    for (let row = 1; row <= 4; row += 1) {
      const y = Math.round(8 + usable * row / 4) + 0.5;
      spectrumGrid.moveTo(8, y);
      spectrumGrid.lineTo(width - 8, y);
    }
  }

  function drawSpectrum(beat: boolean): void {
    const { ctx, width, height } = spectrumPlot;
    if (!ctx || !width || !height) return;
    ctx.clearRect(0, 0, width, height);
    ctx.strokeStyle = colors.grid;
    ctx.globalAlpha = 0.6;
    ctx.lineWidth = 1;
    ctx.stroke(spectrumGrid);
    ctx.globalAlpha = 1;

    const bottom = height - 8;
    const usable = Math.max(0, bottom - 8);
    const step = Math.max(0, width - 16) / BAR_COUNT;
    const barWidth = step - Math.min(3, step * 0.4);
    ctx.fillStyle = spectrumFill ?? colors.accent;
    ctx.beginPath();
    for (let i = 0; i < BAR_COUNT; i += 1) {
      if (displayed[i] < 0.003) continue;
      const barHeight = Math.min(usable, Math.max(2, displayed[i] * usable * 1.35));
      ctx.roundRect(8 + i * step, bottom - barHeight, barWidth, barHeight, Math.min(3, barWidth / 2));
    }
    ctx.fill();

    ctx.beginPath();
    for (let i = 0; i < BAR_COUNT; i += 1) {
      if (peaks[i] < 0.04) continue;
      const top = bottom - Math.min(usable, peaks[i] * usable * 1.35 + 2);
      ctx.rect(8 + i * step, top, barWidth, 1);
    }
    ctx.globalAlpha = 0.55;
    ctx.fillStyle = colors.text;
    ctx.fill();
    ctx.globalAlpha = 1;

    if (beat) {
      ctx.strokeStyle = spectrumFill ?? colors.accent;
      ctx.globalAlpha = 0.55;
      ctx.beginPath();
      ctx.roundRect(1, 1, Math.max(0, width - 2), Math.max(0, height - 2), 6);
      ctx.stroke();
      ctx.globalAlpha = 1;
    }
  }

  function drawWave(idle: boolean): void {
    const { ctx, width, height } = wavePlot;
    if (!ctx || !width || !height) return;
    ctx.clearRect(0, 0, width, height);
    const center = height / 2;
    ctx.strokeStyle = colors.grid;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, center);
    ctx.lineTo(width, center);
    ctx.stroke();
    if (idle) return;

    const step = width / WAVE_PAIRS;
    const amplitude = Math.max(2, center - 5);
    ctx.strokeStyle = colors.accent;
    ctx.globalAlpha = 0.85;
    ctx.lineWidth = clamp(step * 0.8, 1, 2);
    ctx.beginPath();
    for (let i = 0; i < WAVE_PAIRS; i += 1) {
      const x = (i + 0.5) * step;
      ctx.moveTo(x, center - wave[i * 2 + 1] * amplitude);
      ctx.lineTo(x, center - wave[i * 2] * amplitude);
    }
    ctx.stroke();
    ctx.globalAlpha = 1;
    ctx.fillStyle = colors.text;
    ctx.font = PLOT_FONT;
    ctx.textBaseline = "bottom";
    ctx.fillText(waveLabel, 8, height - 3);
  }

  function drawMeter(meter: Meter, idle: boolean): void {
    const percent = idle ? 0 : Math.round(meter.level * 100);
    if (percent === meter.displayed) return;
    meter.displayed = percent;
    meter.fill.style.width = `${percent}%`;
    meter.value.textContent = (percent / 100).toFixed(2);
  }

  function drawMeters(idle: boolean): void {
    for (const meter of meters) drawMeter(meter, idle);
    if (details.open) {
      drawMeter(rms, idle);
      drawMeter(peak, idle);
    }
    const nextBpm = idle ? 0 : bpm;
    if (shownBpm !== nextBpm) {
      shownBpm = nextBpm;
      bpmEl.textContent = nextBpm > 0 ? t("audio.bpm", [String(nextBpm)]) : t("audio.bpmUnknown");
    }
  }

  function scheduleWake(at: number): void {
    if (!Number.isFinite(at) || at >= wakeAt) return;
    if (wakeTimer !== null) window.clearTimeout(wakeTimer);
    wakeAt = at;
    wakeTimer = window.setTimeout(() => {
      wakeAt = Infinity;
      wakeTimer = null;
      kick();
    }, Math.max(1, Math.ceil(at - performance.now())));
  }

  function paint(): void {
    rafId = 0;
    const now = performance.now();
    const idleAt = lastFrameAt + IDLE_MS;
    const idle = now >= idleAt;
    const beat = !idle && now < beatUntil;
    const idleChanged = wasIdle !== idle;
    const beatChanged = wasBeat !== beat;
    const dpr = window.devicePixelRatio || 1;
    if (plotsDirty || spectrumPlot.dpr !== dpr || wavePlot.dpr !== dpr) {
      fitPlot(spectrumPlot, dpr);
      fitPlot(wavePlot, dpr);
      rebuildSpectrum();
      plotsDirty = true;
    }

    if (framePending || idleChanged || (idle && moving)) {
      moving = false;
      for (let i = 0; i < BAR_COUNT; i += 1) {
        const wanted = idle ? 0 : spectrum[i];
        const previous = displayed[i];
        displayed[i] = wanted > previous ? wanted : previous * (idle ? 0.66 : 0.8) + wanted * 0.2;
        peaks[i] = Math.max(peaks[i] * (idle ? 0.64 : 0.91), displayed[i]);
        moving ||= displayed[i] >= 0.003 || peaks[i] >= 0.04;
      }
      drawSpectrum(beat);
    } else if (plotsDirty || beatChanged) {
      drawSpectrum(beat);
    }
    if (framePending || plotsDirty || idleChanged) drawWave(idle);
    if (beatChanged) beatEl.classList.toggle("is-hit", beat);
    if (idleChanged) hint.hidden = !idle;
    if (idleChanged || (metersDirty && now - lastMeterAt >= METER_INTERVAL_MS)) {
      drawMeters(idle);
      lastMeterAt = now;
      metersDirty = false;
    }

    framePending = false;
    plotsDirty = false;
    wasIdle = idle;
    wasBeat = beat;
    if (idle) {
      if (moving) scheduleWake(now + IDLE_PAINT_MS);
    } else {
      scheduleWake(Math.min(idleAt, beat ? beatUntil : Infinity, metersDirty ? lastMeterAt + METER_INTERVAL_MS : Infinity));
    }
  }

  function kick(): void {
    if (rafId === 0) rafId = window.requestAnimationFrame(paint);
  }

  const observer = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const plot = entry.target === spectrumPlot.canvas ? spectrumPlot : wavePlot;
      plot.width = Math.floor(entry.contentRect.width);
      plot.height = Math.floor(entry.contentRect.height);
    }
    plotsDirty = true;
    kick();
  });
  observer.observe(spectrumPlot.canvas);
  observer.observe(wavePlot.canvas);
  details.addEventListener("toggle", () => {
    if (!details.open) return;
    const idle = performance.now() >= lastFrameAt + IDLE_MS;
    drawMeter(rms, idle);
    drawMeter(peak, idle);
  });
  window.addEventListener("resize", kick);
  new MutationObserver(() => {
    colors = readColors();
    plotsDirty = true;
    kick();
  }).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });

  function updateHint(): void {
    hint.textContent = t(audioEnabled ? "dash.audioWaiting" : "dash.audioOff");
  }

  function refreshTexts(): void {
    rms.label.textContent = t("audio.rms");
    peak.label.textContent = t("audio.peak");
    bass.label.textContent = t("audio.bass");
    mid.label.textContent = t("audio.mid");
    treble.label.textContent = t("audio.treble");
    beatLabel.textContent = t("audio.beat");
    detailsLabel.textContent = t("dash.audioDetails");
    waveLabel = t("audio.waveform");
    updateHint();
    shownBpm = -1;
    lastMeterAt = -Infinity;
    metersDirty = true;
    plotsDirty = true;
    kick();
  }

  function reset(): void {
    lastFrameAt = -Infinity;
    beatUntil = 0;
    spectrum.fill(0);
    displayed.fill(0);
    peaks.fill(0);
    wave.fill(0);
    moving = false;
    plotsDirty = true;
    kick();
  }

  subscribeSettings(() => {
    const enabled = getSettings().audioEnabled;
    if (audioEnabled === enabled) return;
    audioEnabled = enabled;
    updateHint();
    if (!enabled) reset();
  });
  refreshTexts();

  return {
    element,
    push(frame: AudioFramePayload): void {
      if (!audioEnabled || (!spectrumPlot.width && !wavePlot.width)) return;
      lastFrameAt = performance.now();
      if (Array.isArray(frame.spectrum)) {
        // 将相邻的对数频带合为一柱，窄峰可保留在新的柱宽里。
        for (let i = 0; i < BAR_COUNT; i += 1) {
          const from = Math.floor(i * SPECTRUM_BINS / BAR_COUNT);
          const end = Math.floor((i + 1) * SPECTRUM_BINS / BAR_COUNT);
          let level = 0;
          for (let bin = from; bin < end; bin += 1) {
            level = Math.max(level, Number(frame.spectrum[bin]) || 0);
          }
          spectrum[i] = clamp(level / 255, 0, 1);
        }
      }
      if (Array.isArray(frame.waveform)) {
        for (let i = 0; i < wave.length; i += 1) {
          wave[i] = clamp((Number(frame.waveform[i]) || 0) / 127, -1, 1);
        }
      }
      rms.level = clamp(Number(frame.rms) || 0, 0, 1);
      peak.level = clamp(Number(frame.peak) || 0, 0, 1);
      bass.level = clamp(Number(frame.bass) || 0, 0, 1);
      mid.level = clamp(Number(frame.mid) || 0, 0, 1);
      treble.level = clamp(Number(frame.treble) || 0, 0, 1);
      bpm = Math.round(Number(frame.bpm) || 0);
      if (Number(frame.beat) >= 0.5) beatUntil = lastFrameAt + 110;
      framePending = true;
      metersDirty = true;
      kick();
    },
    reset,
    refreshTexts,
  };
}
