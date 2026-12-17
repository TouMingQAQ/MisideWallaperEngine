import { EV, safeListen, type AudioFramePayload } from "./api";
import { getSettings, patchSettings, subscribeSettings, t } from "./state";
import { card, h, segmented, settingRow, toggle } from "./ui";
import type { Tab } from "./tabs";

const NOD_RANGES = [
  ["nodStrength", 0, 5, "2.00"], ["nodSensitivity", 0.5, 2, "1.65"],
  ["nodDownSpeed", 0, 2, "0.20"], ["nodUpSpeed", 0, 2, "0.45"],
] as const;
const NOD_SWITCHES = ["nodEnabled", "nodAdaptive", "nodPredict"] as const;
const INTERACTION_SWITCHES = ["gazeFollow", "fingerFollow"] as const;

function setWallpaperParam(key: string, value: string): void {
  const customParams = [...getSettings().customParams];
  const index = customParams.findIndex((p) => p.key.toLowerCase() === key.toLowerCase());
  const param = { key, value, locked: false };
  if (index < 0) customParams.push(param);
  else customParams[index] = param;
  patchSettings({ customParams });
}

/** 只在米塔页可见时订阅。显示最新一帧，停流后清除旧值。 */
function createNodAnalysis() {
  const metrics = (["bpm", "confidence", "scale", "mode", "prediction"] as const).map((key) => {
    const label = h("dt");
    const value = h("dd");
    return { key, label, value, cell: h("div", {}, label, value) };
  });
  const element = h("dl", { cls: "nod-analysis" }, ...metrics.map((metric) => metric.cell));
  let enabled = true;
  let predict = true;
  let frame: AudioFramePayload | undefined;
  let lastFrameAt = 0;
  let timer = 0;
  let subscription: Promise<() => void> | undefined;

  function render(): void {
    if (performance.now() - lastFrameAt > 1500) frame = undefined;
    const data = enabled ? frame : undefined;
    const values = {
      bpm: data && data.bpm > 0 ? data.bpm.toFixed(0) : "—",
      confidence: data && Number.isFinite(data.nodConfidence) ? `${Math.round(data.nodConfidence * 100)}%` : "—",
      scale: data && Number.isFinite(data.nodScale) ? `${data.nodScale.toFixed(2)}×` : "—",
      mode: data?.nodMode ? t(`settings.nodMode.${data.nodMode}`) : "—",
      prediction: !predict ? t("settings.nodOff") : data?.nodPredictable == null ? "—"
        : data.nodPredictable ? t("settings.nodReady") : t("settings.nodWaiting"),
    };
    for (const { key, value } of metrics) {
      if (value.textContent !== values[key]) value.textContent = values[key];
    }
  }

  return {
    element,
    sync(active: boolean, prediction: boolean): void {
      enabled = active;
      predict = prediction;
      element.setAttribute("aria-label", t("settings.nodAnalysis"));
      for (const { key, label } of metrics) label.textContent = t(`settings.nodMetric.${key}`);
      render();
    },
    start(): void {
      if (subscription) return;
      const pending = safeListen<AudioFramePayload>(EV.audioFrame, (payload) => {
        if (subscription !== pending) return;
        frame = payload;
        lastFrameAt = performance.now();
      });
      subscription = pending;
      timer = window.setInterval(render, 200);
    },
    stop(): void {
      window.clearInterval(timer);
      void subscription?.then((unlisten) => unlisten());
      subscription = undefined;
      frame = undefined;
    },
  };
}

export function createMitaTab(): Tab {
  const outfit = h("select", { cls: "select", attrs: { style: "min-width:250px" } });
  outfit.addEventListener("change", () => setWallpaperParam("costume", outfit.value));
  // 与安卓端 ChangeBackground 的模式编号保持一致。
  const modes = ["0", "1", "2", "3"];
  const background = segmented(modes.map(value => ({ value, label: "" })), "0",
    value => setWallpaperParam("background", value));
  const outfitRow = settingRow("", "", [outfit]);
  const bgRow = settingRow("", "", [background.element]);
  const appearance = card("", "", h("div", {}, outfitRow.row, bgRow.row));

  const createSwitch = <Key extends string>(key: Key) => {
    const control = toggle(true, (checked) => setWallpaperParam(key, checked ? "1" : "0"));
    return { key, input: control.querySelector("input")!, row: settingRow("", "", control) };
  };
  const interactionSwitches = INTERACTION_SWITCHES.map(createSwitch);
  const interaction = card("", "", h("div", {}, ...interactionSwitches.map(({ row }) => row.row)));
  const nodSwitches = NOD_SWITCHES.map(createSwitch);
  const nodRanges = NOD_RANGES.map(([key, min, max, initial]) => {
    const range = h("input", { type: "range" });
    range.min = String(min);
    range.max = String(max);
    range.step = "0.05";
    range.style.width = "150px";
    const value = h("span", { cls: "mono", attrs: { style: "width:52px" } });
    range.addEventListener("input", () => setWallpaperParam(key, range.value));
    return { key, range, value, initial, row: settingRow("", "", [range, value]) };
  });
  const resetNod = h("button", { type: "button", cls: "btn btn--sm" });
  resetNod.onclick = () => {
    const defaults = [
      ...NOD_SWITCHES.map(key => ({ key, value: "1", locked: false })),
      ...nodRanges.map(({ key, initial }) => ({ key, value: initial, locked: false })),
    ];
    const keys = new Set(["nodspeed", ...defaults.map(p => p.key.toLowerCase())]);
    const other = getSettings().customParams.filter(p => !keys.has(p.key.toLowerCase()));
    patchSettings({ customParams: [...other, ...defaults] });
  };
  const analysis = createNodAnalysis();
  const nodCard = card("", "", h("div", { cls: "nod-settings" },
    ...nodSwitches.map(({ row }) => row.row),
    ...nodRanges.map(({ row }) => row.row),
    analysis.element,
  ), resetNod);

  let lastOptions = "";

  function render(): void {
    const s = getSettings();
    const readParam = (key: string) => s.customParams.find((p) => p.key.toLowerCase() === key.toLowerCase())?.value;
    const isOn = (key: string) => !/^(0|false|off|no)$/i.test(readParam(key)?.trim() ?? "1");
    interaction.setText(t("mita.interaction"), "");
    nodCard.setText(t("settings.nodTitle"), "");
    resetNod.textContent = t("settings.nodReset");
    for (const { key, input, row } of [...interactionSwitches, ...nodSwitches]) {
      const label = t(`settings.${key}`);
      input.setAttribute("aria-label", label);
      input.checked = isOn(key);
      row.setText(label, t(`settings.${key}Hint`));
    }
    for (const { key, row, range } of nodRanges) {
      const label = t(`settings.${key}` as const);
      range.setAttribute("aria-label", label);
      row.setText(label, key === "nodSensitivity" ? t("settings.nodSensitivityHint") :
        key.endsWith("Speed") ? t("settings.nodSpeedHint") : "");
    }
    const enabled = isOn("nodEnabled");
    const adaptive = enabled && isOn("nodAdaptive");
    for (const { key, input } of nodSwitches) {
      input.disabled = key === "nodPredict" ? !adaptive : key === "nodAdaptive" && !enabled;
    }
    analysis.sync(s.audioEnabled && enabled, adaptive && isOn("nodPredict"));
    for (const { key, range, value, initial } of nodRanges) {
      const raw = Number(readParam(key) || (key.endsWith("Speed") && readParam("nodSpeed")) || initial);
      range.value = Number.isFinite(raw) ? String(raw) : initial;
      value.textContent = `${Number(range.value).toFixed(2)}×`;
      range.disabled = !enabled;
    }

    const selected = readParam("costume") || "random";
    // 与 DataClothesMita 的 fileSave 一致。壁纸启动或上报中断时仍可选择。
    const choices = new Map([
      ["random", t("params.value.random")],
      ["original", t("mita.original")],
      ["FIIdClSchool", t("mita.school")],
      ["HellVamp", t("mita.vampire")],
      ["Chirfns", t("mita.santa")],
    ]);
    // 切换背景时保留下拉节点。
    const signature = JSON.stringify([...choices]);
    if (signature !== lastOptions) {
      outfit.replaceChildren(...Array.from(choices, ([value, label]) => new Option(label, value)));
      lastOptions = signature;
    }
    outfit.value = choices.has(selected) ? selected : "random";
    appearance.setText(t("mita.title"), "");
    outfit.setAttribute("aria-label", t("params.key.costume"));
    outfitRow.setText(t("params.key.costume"), "");
    bgRow.setText(t("mita.background"), "");
    background.setLabels([t("mita.seasonal"), t("mita.classic"), t("mita.halloween"), t("mita.christmas")]);
    const mode = readParam("background") || "0";
    background.setValue(modes.includes(mode) ? mode : "0");
  }

  let stop: (() => void) | undefined;
  function hide(): void {
    analysis.stop();
    stop?.();
    stop = undefined;
  }
  return {
    element: h("div", { cls: "page" }, appearance.element, interaction.element, nodCard.element),
    onShow() {
      hide();
      render();
      stop = subscribeSettings(render);
      analysis.start();
    },
    onHide: hide,
    destroy: hide,
  };
}
