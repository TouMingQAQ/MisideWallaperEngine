#include "native-worker.h"

#include <gdiplus.h>
#include <knownfolders.h>
#include <objbase.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <windowsx.h>

#include <algorithm>
#include <array>
#include <string>
#include <string_view>
#include <vector>

namespace {

using namespace Gdiplus;
using setup::Stage;

#ifdef MISIDE_UNINSTALL
constexpr bool removing = true;
#else
constexpr bool removing = false;
#endif

constexpr int width = 720, height = 452, titleHeight = 59, footer = 370;
constexpr UINT_PTR progressTimer = 1;
constexpr UINT editKey = WM_APP + 1;
constexpr UINT beginWork = WM_APP + 2;
constexpr COLORREF ground = RGB(17, 20, 27), panel = RGB(23, 27, 37);
constexpr COLORREF border = RGB(47, 55, 71), field = RGB(18, 23, 34);
constexpr COLORREF white = RGB(240, 243, 250), body = RGB(177, 190, 212);
constexpr COLORREF muted = RGB(149, 164, 191), accent = RGB(139, 166, 250);
constexpr COLORREF accentInk = RGB(16, 23, 42), buttonFill = RGB(31, 37, 52);
constexpr wchar_t appName[] = L"MiSide Wallpaper";

enum class Page { welcome, location, progress, complete, error, confirmRemove };
enum class Action { none, close, next, back, cancel, browse, directory, start, details, finish, run, shortcut, data, retry };
enum UiFont { normal, strong, heading, title, secondary, count };

struct Item {
    Action action;
    RECT rect;
    const wchar_t* label;
    bool primary = false;
    bool textOnly = false;
    bool checked = false;
};

struct Window {
    HWND hwnd = nullptr, edit = nullptr;
    HINSTANCE instance;
    setup::Options options;
    setup::Installation previous;
    setup::Worker worker;
    bool chinese = PRIMARYLANGID(GetUserDefaultUILanguage()) == LANG_CHINESE;
    bool details = false, cancelPending = false, cancelLocked = false;
    bool run = true, shortcut = false, deleteData = false, keyboard = false, mutablePath = true;
    int dpi = 96;
    Page page = removing ? Page::confirmRemove : Page::welcome;
    Action focus = Action::none, hover = Action::none, pressed = Action::none;
    DWORD status = ERROR_SUCCESS, finishWarning = ERROR_SUCCESS;
    std::wstring directory, version, validation;
    std::vector<Stage> history;
    Stage stage = Stage::preparing;
    IStream* stream = nullptr;
    Bitmap* artwork = nullptr;
    HICON icon = nullptr;
    HBRUSH editBackground = CreateSolidBrush(field);
    std::array<HFONT, UiFont::count> fonts{};

    explicit Window(HINSTANCE module, setup::Options args) : instance(module), options(std::move(args)) {}
    ~Window() {
        delete artwork;
        if (stream) stream->Release();
        if (icon) DestroyIcon(icon);
        DeleteObject(editBackground);
        for (const auto font : fonts) if (font) DeleteObject(font);
    }

    const wchar_t* local(const wchar_t* zh, const wchar_t* en) const { return chinese ? zh : en; }
    int p(int logical) const { return MulDiv(logical, dpi, 96); }
    bool canCancel() const {
        return !cancelPending && !cancelLocked && stage < Stage::installing;
    }
    void invalidate() const { InvalidateRect(hwnd, nullptr, FALSE); }
};

Color color(COLORREF rgb, BYTE alpha = 255) {
    return Color(alpha, GetRValue(rgb), GetGValue(rgb), GetBValue(rgb));
}

void roundPath(GraphicsPath& path, const RectF& rect, float radius) {
    const float d = std::min({radius * 2, rect.Width, rect.Height});
    if (d <= 0) return;
    path.AddArc(rect.X, rect.Y, d, d, 180, 90);
    path.AddArc(rect.GetRight() - d, rect.Y, d, d, 270, 90);
    path.AddArc(rect.GetRight() - d, rect.GetBottom() - d, d, d, 0, 90);
    path.AddArc(rect.X, rect.GetBottom() - d, d, d, 90, 90);
    path.CloseFigure();
}

RectF shape(const RECT& rect) {
    return RectF(static_cast<REAL>(rect.left), static_cast<REAL>(rect.top),
                 static_cast<REAL>(rect.right - rect.left), static_cast<REAL>(rect.bottom - rect.top));
}

void rounded(Graphics& g, const RectF& rect, float radius, Color fill, Color outline = Color(0, 0, 0, 0)) {
    GraphicsPath path;
    roundPath(path, rect, radius);
    if (fill.GetAlpha()) { SolidBrush brush(fill); g.FillPath(&brush, &path); }
    if (outline.GetAlpha()) { Pen pen(outline, 1); g.DrawPath(&pen, &path); }
}

void line(Graphics& g, COLORREF ink, REAL x, REAL y, REAL x2, REAL y2, REAL weight = 1) {
    Pen pen(color(ink), weight);
    g.DrawLine(&pen, x, y, x2, y2);
}

void text(const Window& w, HDC dc, std::wstring_view value, RECT r, UiFont font, COLORREF ink = white,
          UINT flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS) {
    if (value.empty()) return;
    r = {w.p(r.left), w.p(r.top), w.p(r.right), w.p(r.bottom)};
    const auto original = SelectObject(dc, w.fonts[font]);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, ink);
    DrawTextW(dc, value.data(), static_cast<int>(value.size()), &r, flags | DT_NOPREFIX);
    SelectObject(dc, original);
}

std::vector<Item> items(const Window& w) {
    const auto cancel = w.local(L"取消", L"Cancel");
    const auto back = w.local(L"‹  上一步", L"‹  Back");
    const auto finish = w.local(L"完成", L"Finish");
    const Item close{Action::close, {664, 9, 706, 50}, L"×", false, true};
    std::vector<Item> result;
    switch (w.page) {
    case Page::welcome:
        result = {{Action::cancel, {476, 389, 572, 434}, cancel},
                  {Action::next, {583, 389, 692, 434}, w.local(L"下一步  ›", L"Next  ›"), true}};
        break;
    case Page::location:
        if (w.mutablePath) {
            result.push_back({Action::directory, {56, 241, 571, 290}, w.local(L"安装目录", L"Install folder")});
            result.push_back({Action::browse, {583, 241, 663, 290}, w.local(L"浏览…", L"Browse…")});
        }
        result.insert(result.end(), {{Action::back, {27, 389, 126, 434}, back, false, true},
                      {Action::cancel, {486, 389, 582, 434}, cancel},
                      {Action::start, {595, 389, 692, 434}, w.local(L"安装", L"Install"), true}});
        break;
    case Page::confirmRemove:
        result = {{Action::data, {56, 211, 638, 247}, w.local(L"同时删除 MiSide Wallpaper 的应用数据", L"Also remove MiSide Wallpaper app data"), false, false, w.deleteData},
                  {Action::cancel, {486, 389, 582, 434}, cancel},
                  {Action::start, {595, 389, 692, 434}, w.local(L"卸载", L"Uninstall"), true}};
        break;
    case Page::progress:
        result = {{Action::details, {27, 389, 215, 434}, w.details
                       ? w.local(L"收起详情  ⌃", L"Hide details  ⌃")
                       : removing ? w.local(L"查看卸载详情  ⌄", L"Show details  ⌄")
                                  : w.local(L"查看安装详情  ⌄", L"Show details  ⌄"), false, true}};
        if (w.canCancel()) result.push_back({Action::cancel, {595, 389, 692, 434}, cancel});
        break;
    case Page::complete:
        if (!removing) {
            if (!w.options.run) result.push_back({Action::run, {56, 207, 656, 241}, w.local(L"打开 MiSide Wallpaper", L"Open MiSide Wallpaper"), false, false, w.run});
            if (!w.options.noShortcuts && !w.options.update) {
                result.push_back({Action::shortcut, {56, 244, 656, 278}, w.local(L"创建桌面快捷方式", L"Create a desktop shortcut"), false, false, w.shortcut});
            }
        }
        result.push_back({Action::finish, {595, 389, 692, 434}, finish, true});
        break;
    case Page::error:
        if (w.status != ERROR_ALREADY_EXISTS && (!removing || w.options.relayParent) && w.finishWarning == ERROR_SUCCESS) {
            if (!removing && !w.options.passive) result.push_back({Action::back, {27, 389, 126, 434}, back, false, true});
            result.push_back({Action::retry, {486, 389, 582, 434}, w.local(L"重试", L"Retry")});
        }
        result.push_back({Action::finish, {595, 389, 692, 434}, w.local(L"关闭", L"Close"), true});
        break;
    }
    if (w.page != Page::progress || w.canCancel()) result.push_back(close);
    return result;
}

void drawCard(const Window& w, Graphics& g) {
    const RectF card(28, 86, 664, 259);
    GraphicsPath path;
    roundPath(path, card, 14);
    const auto saved = g.Save();
    g.SetClip(&path);
    SolidBrush base(color(panel));
    g.FillRectangle(&base, card);
    if (w.artwork && w.artwork->GetLastStatus() == Ok && w.artwork->GetWidth() && w.artwork->GetHeight()) {
        const float scale = std::max(card.Width / w.artwork->GetWidth(), card.Height / w.artwork->GetHeight());
        const float aw = w.artwork->GetWidth() * scale, ah = w.artwork->GetHeight() * scale;
        const RectF image(card.X - (aw - card.Width) / 2, card.Y - (ah - card.Height) * .42f, aw, ah);
        g.SetInterpolationMode(InterpolationModeHighQualityBicubic);
        g.DrawImage(w.artwork, image);
        if (w.page == Page::welcome) {
            LinearGradientBrush shadow(card, color(ground, 10), color(ground), LinearGradientModeVertical);
            const Color shades[] = {color(ground, 0), color(ground, 9), color(ground, 110), color(ground, 227), color(ground)};
            const REAL stops[] = {0, .38f, .60f, .87f, 1};
            shadow.SetInterpolationColors(shades, stops, ARRAYSIZE(stops));
            g.FillRectangle(&shadow, card);
        } else {
            LinearGradientBrush shadow(card, color(panel), color(panel, 213), LinearGradientModeHorizontal);
            const Color shades[] = {color(panel), color(panel, 244), color(panel, 212)};
            const REAL stops[] = {0, .47f, 1};
            shadow.SetInterpolationColors(shades, stops, ARRAYSIZE(stops));
            g.FillRectangle(&shadow, card);
        }
    }
    g.Restore(saved);
    Pen outline(color(border), 1);
    g.DrawPath(&outline, &path);
}

bool checkbox(Action action) { return action == Action::run || action == Action::shortcut || action == Action::data; }

void drawItemShape(const Window& w, Graphics& g, const Item& item) {
    const RectF rect = shape(item.rect);
    const bool hot = w.hover == item.action;
    const bool active = w.pressed == item.action;
    if (item.action == Action::directory) {
        rounded(g, rect, 10, color(field), color(w.focus == item.action ? accent : RGB(62, 75, 102)));
    } else if (checkbox(item.action)) {
        const float x = rect.X, y = rect.Y + 8;
        rounded(g, RectF(x, y, 18, 18), 3, color(item.checked ? accent : field), color(item.checked ? accent : muted));
        if (item.checked) {
            line(g, accentInk, x + 4, y + 9, x + 8, y + 13, 2);
            line(g, accentInk, x + 8, y + 13, x + 15, y + 5, 2);
        }
    } else if (item.action == Action::close) {
        if (hot) rounded(g, rect, 9, color(active ? RGB(92, 43, 61) : buttonFill));
        const COLORREF ink = hot ? white : muted;
        line(g, ink, 680, 24, 690, 34, 1.5f);
        line(g, ink, 690, 24, 680, 34, 1.5f);
    } else if (item.textOnly) {
        if (hot) rounded(g, rect, 8, color(buttonFill));
    } else {
        const COLORREF fill = item.primary ? (active ? RGB(108, 141, 240) : hot ? RGB(160, 182, 255) : accent)
                                          : (hot ? RGB(43, 52, 73) : buttonFill);
        rounded(g, rect, 10, color(fill), color(item.primary ? fill : border));
    }
    if (w.keyboard && item.action == w.focus && item.action != Action::directory) {
        RectF focus(rect.X + 2, rect.Y + 2, rect.Width - 4, rect.Height - 4);
        rounded(g, focus, 8, Color(0, 0, 0, 0), color(item.primary ? accentInk : accent));
    }
}

const wchar_t* stageText(const Window& w, Stage stage) {
    switch (stage) {
    case Stage::webviewPreparing: return w.local(L"正在准备 WebView2 引导程序", L"Preparing the WebView2 bootstrapper");
    case Stage::webviewInstalling: return w.local(L"正在下载并安装 Microsoft Edge WebView2", L"Downloading and installing Microsoft Edge WebView2");
    case Stage::installing: return w.local(L"正在写入应用文件并注册安装信息", L"Installing application files and registering the app");
    case Stage::uninstalling: return w.local(L"正在移除应用文件和注册信息", L"Removing application files and registration");
    case Stage::succeeded: return w.local(L"操作完成", L"Operation completed");
    default: return w.local(L"正在检查安装环境", L"Checking the installation environment");
    }
}

int progressValue(Stage stage) {
    switch (stage) {
    case Stage::preparing: return 1;
    case Stage::webviewPreparing: return 2;
    case Stage::webviewInstalling: return 3;
    case Stage::installing: case Stage::uninstalling: return 4;
    default: return 5;
    }
}

std::wstring errorText(const Window& w) {
    if (w.finishWarning) return w.local(L"安装已完成，但所选的完成操作执行失败。", L"Installation completed, but a selected finish action failed.");
    switch (w.status) {
    case ERROR_ALREADY_EXISTS: return w.local(L"另一个 MiSide Wallpaper 安装或卸载操作正在运行。", L"Another MiSide Wallpaper setup operation is running.");
    case ERROR_INVALID_NAME: return w.local(L"指定的应用目录无效。", L"The specified application folder is invalid.");
    case ERROR_ACCESS_DENIED: return w.local(L"当前用户没有完成操作所需的文件或目录权限。", L"The current user lacks access to a required file or folder.");
    case ERROR_CANCELLED: return w.local(L"已取消操作。", L"The operation was canceled.");
    default:
        if (w.stage == Stage::webviewPreparing || w.stage == Stage::webviewInstalling) {
            return w.local(L"WebView2 未能完成安装。检查网络和系统设置后重试。", L"WebView2 installation failed. Check your network and system settings, then retry.");
        }
        if (w.previous.legacyMsi) {
            return w.local(L"检测到 MSI 旧版。请先通过 Windows 的「已安装的应用」卸载旧版，再运行安装器。",
                           L"An older MSI installation was detected. Remove it through Windows Installed apps, then run setup again.");
        }
        return w.local(L"后台操作未完成。请检查剩余磁盘空间和目标目录权限后重试。",
                       L"The operation did not complete. Check free space and folder permissions, then retry.");
    }
}

void draw(Window& w, HDC target) {
    RECT client{};
    GetClientRect(w.hwnd, &client);
    HDC dc = CreateCompatibleDC(target);
    HBITMAP frame = CreateCompatibleBitmap(target, client.right, client.bottom);
    if (!dc || !frame) {
        if (frame) DeleteObject(frame);
        if (dc) DeleteDC(dc);
        FillRect(target, &client, w.editBackground);
        return;
    }
    const auto original = SelectObject(dc, frame);
    const auto actions = items(w);
    {
        Graphics g(dc);
        g.Clear(color(ground));
        g.ScaleTransform(w.dpi / 96.0f, w.dpi / 96.0f);
        g.SetSmoothingMode(SmoothingModeAntiAlias);
        SolidBrush chrome(color(panel));
        g.FillRectangle(&chrome, 0, 0, width, titleHeight);
        g.FillRectangle(&chrome, 0, footer, width, height - footer);
        line(g, border, 0, titleHeight, width, titleHeight);
        line(g, border, 0, footer, width, footer);
        drawCard(w, g);
        if (w.page == Page::location && !w.mutablePath) {
            rounded(g, RectF(56, 241, 607, 49), 10, color(field), color(RGB(62, 75, 102)));
        }
        if (w.page == Page::progress) {
            const RectF track(56, 233, 606, 10);
            rounded(g, track, 5, color(RGB(42, 52, 74)));
            const RectF fill(track.X, track.Y, track.Width * progressValue(w.stage) / 5, track.Height);
            GraphicsPath path;
            roundPath(path, fill, 5);
            LinearGradientBrush brush(fill, color(RGB(119, 156, 253)), color(RGB(170, 151, 248)), LinearGradientModeHorizontal);
            g.FillPath(&brush, &path);
        }
        if (w.page == Page::complete) {
            rounded(g, RectF(56, 112, 42, 42), 11, Color(28, 55, 51), Color(53, 94, 82));
            line(g, RGB(119, 215, 174), 67, 134, 74, 141, 2.3f);
            line(g, RGB(119, 215, 174), 74, 141, 88, 127, 2.3f);
        }
        for (const auto& item : actions) drawItemShape(w, g, item);
        rounded(g, RectF(.5f, .5f, width - 1.f, height - 1.f), 17, Color(0, 0, 0, 0), color(border));
    }
    if (w.icon) DrawIconEx(dc, w.p(17), w.p(16), w.icon, w.p(27), w.p(27), 0, nullptr, DI_NORMAL);
    text(w, dc, appName, {54, 0, 203, titleHeight}, UiFont::title);
    text(w, dc, w.version, {199, 0, 282, titleHeight}, UiFont::secondary, muted);

    switch (w.page) {
    case Page::welcome:
        text(w, dc, w.local(L"安装 MiSide Wallpaper", L"Install MiSide Wallpaper"), {56, 249, 670, 296}, UiFont::heading);
        text(w, dc, w.local(L"安装动态壁纸控制台。已安装的版本可以直接更新。", L"Install the live wallpaper app or update your existing installation."),
             {56, 296, 664, 329}, UiFont::normal);
        break;
    case Page::location: {
        text(w, dc, w.local(L"选择安装位置", L"Choose an install location"), {56, 109, 664, 155}, UiFont::heading);
        const auto hint = w.previous.legacyMsi
            ? w.local(L"检测到 MSI 旧版，请通过 Windows 卸载旧版后重试。", L"An older MSI installation was found. Remove it through Windows before continuing.")
            : w.previous.installed ? w.local(L"保留应用数据和设置。正在运行的应用将在安装时关闭。", L"Keep your data and settings. Setup will close the app if it is running.")
            : w.local(L"使用默认位置，或选择另一个文件夹。", L"Use the default folder or choose a different one.");
        text(w, dc, hint, {56, 154, 664, 187}, UiFont::normal, body);
        text(w, dc, w.local(L"安装目录", L"Install folder"), {56, 196, 665, 231}, UiFont::normal, body);
        if (!w.mutablePath) {
            text(w, dc, w.directory, {68, 242, 652, 290}, UiFont::secondary, white, DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS);
        }
        std::wstring note = w.local(L"仅为当前 Windows 用户安装", L"Install for the current Windows user");
        if (w.previous.installed && !w.previous.version.empty()) {
            note = std::wstring(w.local(L"检测到已安装版本 ", L"Installed version ")) + w.previous.version;
        }
        text(w, dc, w.validation.empty() ? note : w.validation, {56, 294, 665, 332}, UiFont::normal,
             w.validation.empty() ? muted : RGB(255, 168, 173));
        break;
    }
    case Page::confirmRemove:
        text(w, dc, w.local(L"卸载 MiSide Wallpaper", L"Uninstall MiSide Wallpaper"), {56, 109, 664, 155}, UiFont::heading);
        text(w, dc, w.local(L"为当前 Windows 用户移除应用。正在运行的应用将关闭。", L"Remove the app for the current user and close it if it is running."),
             {56, 154, 664, 187}, UiFont::normal, body);
        text(w, dc, w.directory, {56, 271, 665, 312}, UiFont::secondary, muted, DT_SINGLELINE | DT_VCENTER | DT_PATH_ELLIPSIS);
        break;
    case Page::progress: {
        const auto title = removing ? w.local(L"正在卸载 MiSide Wallpaper", L"Uninstalling MiSide Wallpaper")
                                    : w.local(L"正在安装 MiSide Wallpaper", L"Installing MiSide Wallpaper");
        text(w, dc, title, {56, 111, 665, 163}, UiFont::heading);
        const auto status = w.cancelPending ? w.local(L"已请求取消，正在等待当前步骤结束…", L"Cancel requested. Waiting for the current step…") : stageText(w, w.stage);
        text(w, dc, status, {56, 191, 598, 228}, UiFont::normal, body);
        // These are confirmed milestones, not interpolated transfer percentages.
        if (w.stage >= Stage::installing) {
            text(w, dc, w.local(L"正在写入", L"Applying"), {590, 191, 662, 228}, UiFont::secondary, white, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
        }
        if (w.details) {
            int y = 249;
            for (const auto stage : w.history) {
                if (y > 313 || stage == Stage::succeeded) break;
                text(w, dc, stageText(w, stage), {58, y, 660, y + 20}, UiFont::secondary, muted);
                y += 20;
            }
        }
        break;
    }
    case Page::complete:
        text(w, dc, removing ? w.local(L"卸载完成", L"Uninstallation complete") : w.local(L"安装完成", L"Installation complete"),
             {111, 106, 665, 158}, UiFont::heading);
        text(w, dc, w.local(L"点击「完成」退出。", L"Select Finish to close setup."), {56, 163, 665, 199}, UiFont::normal, body);
        break;
    case Page::error:
        text(w, dc, w.finishWarning ? w.local(L"安装完成", L"Installation complete") :
             removing ? w.local(L"卸载未完成", L"Uninstallation incomplete") : w.local(L"安装未完成", L"Installation incomplete"),
             {56, 109, 665, 160}, UiFont::heading);
        text(w, dc, errorText(w), {56, 174, 660, 240}, UiFont::normal, body, DT_WORDBREAK);
        text(w, dc, std::wstring(w.local(L"错误代码 ", L"Error code ")) + std::to_wstring(w.finishWarning ? w.finishWarning : w.status),
             {56, 250, 665, 292}, UiFont::secondary, muted);
        break;
    }

    for (const auto& item : actions) {
        if (item.action == Action::directory || item.action == Action::close) continue;
        RECT label = item.rect;
        if (checkbox(item.action)) label.left += 29;
        if (item.textOnly) label.left += 6;
        const bool left = checkbox(item.action) || item.textOnly;
        text(w, dc, item.label, label, item.primary ? UiFont::strong : UiFont::normal,
             item.primary ? accentInk : item.textOnly ? body : white,
             DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | (left ? DT_LEFT : DT_CENTER));
    }
    BitBlt(target, 0, 0, client.right, client.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, original);
    DeleteObject(frame);
    DeleteDC(dc);
}

void updateFonts(Window& w) {
    constexpr int sizes[] = {16, 16, 29, 17, 14};
    constexpr int weights[] = {FW_NORMAL, FW_BOLD, FW_BOLD, FW_SEMIBOLD, FW_NORMAL};
    for (size_t i = 0; i < w.fonts.size(); ++i) {
        if (w.fonts[i]) DeleteObject(w.fonts[i]);
        w.fonts[i] = CreateFontW(-w.p(sizes[i]), 0, 0, 0, weights[i], FALSE, FALSE, FALSE,
                                 DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                                 CLEARTYPE_QUALITY, DEFAULT_PITCH, w.chinese ? L"Microsoft YaHei UI" : L"Segoe UI");
    }
    SendMessageW(w.edit, WM_SETFONT, reinterpret_cast<WPARAM>(w.fonts[UiFont::secondary]), FALSE);
    SetWindowPos(w.edit, nullptr, w.p(68), w.p(255), w.p(491), w.p(22), SWP_NOACTIVATE | SWP_NOZORDER);
}

std::wstring editText(const Window& w) {
    const int size = GetWindowTextLengthW(w.edit);
    std::wstring text(static_cast<size_t>(size) + 1, L'\0');
    text.resize(GetWindowTextW(w.edit, text.data(), size + 1));
    return text;
}

void goTo(Window& w, Page page) {
    if (w.page == Page::location && w.mutablePath) w.directory = editText(w);
    w.page = page;
    w.focus = w.hover = w.pressed = Action::none;
    w.keyboard = false;
    if (page == Page::location && w.mutablePath) {
        SetWindowTextW(w.edit, w.directory.c_str());
        ShowWindow(w.edit, SW_SHOWNA);
    } else {
        ShowWindow(w.edit, SW_HIDE);
    }
    SetFocus(w.hwnd);
    w.invalidate();
}

void setFocus(Window& w, Action action, bool keyboard) {
    w.focus = action;
    w.keyboard = keyboard;
    if (action == Action::directory && keyboard) {
        SetFocus(w.edit);
        SendMessageW(w.edit, EM_SETSEL, 0, -1);
    } else if (action != Action::directory) {
        SetFocus(w.hwnd);
    }
    w.invalidate();
}

void start(Window& w) {
    std::wstring directory = w.page == Page::location && w.mutablePath ? editText(w) : w.directory;
    if (!setup::canonicalDirectory(directory)) {
        if (w.page == Page::location) {
            w.validation = w.local(L"请输入有效的绝对目录路径。", L"Enter a valid absolute folder path.");
            w.invalidate();
        } else {
            w.status = ERROR_INVALID_NAME;
            goTo(w, Page::error);
        }
        return;
    }
    if (w.previous.legacyMsi && setup::previousInstallation().legacyMsi) {
        w.status = ERROR_INSTALL_ALREADY_RUNNING;
        goTo(w, Page::error);
        return;
    }
    w.previous.legacyMsi = false;
    goTo(w, Page::progress);
    w.directory = std::move(directory);
    w.status = ERROR_SUCCESS;
    w.stage = Stage::preparing;
    w.history.clear();
    w.details = w.cancelPending = w.cancelLocked = false;
    w.status = w.worker.start(w.options, w.directory, true, w.deleteData);
    if (w.status) goTo(w, Page::error);
    else SetTimer(w.hwnd, progressTimer, 150, nullptr);
}

void browse(Window& w) {
    IFileDialog* dialog = nullptr;
    if (FAILED(CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&dialog)))) return;
    DWORD flags = 0;
    if (SUCCEEDED(dialog->GetOptions(&flags))) dialog->SetOptions(flags | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR);
    dialog->SetTitle(w.local(L"选择安装目录", L"Choose an install folder"));
    const auto current = editText(w);
    IShellItem* folder = nullptr;
    if (SUCCEEDED(SHCreateItemFromParsingName(current.c_str(), nullptr, IID_PPV_ARGS(&folder)))) {
        dialog->SetFolder(folder);
        folder->Release();
    }
    if (SUCCEEDED(dialog->Show(w.hwnd)) && SUCCEEDED(dialog->GetResult(&folder))) {
        wchar_t* path = nullptr;
        if (SUCCEEDED(folder->GetDisplayName(SIGDN_FILESYSPATH, &path))) {
            SetWindowTextW(w.edit, path);
            CoTaskMemFree(path);
        }
        folder->Release();
    }
    dialog->Release();
}

void perform(Window& w, Action action) {
    switch (action) {
    case Action::none: case Action::directory: break;
    case Action::next: goTo(w, Page::location); break;
    case Action::back: goTo(w, w.page == Page::error ? Page::location : Page::welcome); break;
    case Action::browse: browse(w); break;
    case Action::start: case Action::retry: start(w); break;
    case Action::details: w.details = !w.details; w.invalidate(); break;
    case Action::run: w.run = !w.run; w.invalidate(); break;
    case Action::shortcut: w.shortcut = !w.shortcut; w.invalidate(); break;
    case Action::data: w.deleteData = !w.deleteData; w.invalidate(); break;
    case Action::finish:
        if (w.page == Page::complete && !removing) {
            if (w.shortcut) w.finishWarning = setup::desktopShortcut(w.directory);
            if (w.run && !w.options.run) {
                const DWORD result = setup::launchApplication(w.directory);
                if (!w.finishWarning) w.finishWarning = result;
            }
            if (w.finishWarning) { goTo(w, Page::error); break; }
        }
        DestroyWindow(w.hwnd);
        break;
    case Action::close: case Action::cancel:
        if (w.page == Page::progress) {
            if (w.canCancel()) {
                DWORD error = ERROR_SUCCESS;
                if (w.worker.requestCancel(error)) w.cancelPending = true;
                else if (error == ERROR_FILE_EXISTS || error == ERROR_ALREADY_EXISTS) w.cancelLocked = true;
                w.invalidate();
            }
        } else {
            if (w.page != Page::complete && w.page != Page::error) w.status = setup::canceled;
            DestroyWindow(w.hwnd);
        }
        break;
    }
}

void poll(Window& w) {
    const auto history = w.worker.stages();
    if (history != w.history && !history.empty()) {
        w.history = history;
        w.stage = history.back();
        w.invalidate();
    }
    DWORD result = 0;
    if (!w.worker.finished(result)) return;
    KillTimer(w.hwnd, progressTimer);
    w.status = result;
    if (result == setup::canceled || (!result && w.options.passive)) DestroyWindow(w.hwnd);
    else goTo(w, result ? Page::error : Page::complete);
}

Action hit(const Window& w, LPARAM lparam) {
    const POINT point{MulDiv(GET_X_LPARAM(lparam), 96, w.dpi), MulDiv(GET_Y_LPARAM(lparam), 96, w.dpi)};
    for (const auto& item : items(w)) if (PtInRect(&item.rect, point)) return item.action;
    return Action::none;
}

void key(Window& w, WPARAM key) {
    const auto actions = items(w);
    if (key == VK_ESCAPE) { perform(w, Action::cancel); return; }
    if (key == VK_TAB) {
        const bool backwards = GetKeyState(VK_SHIFT) < 0;
        const auto it = std::find_if(actions.begin(), actions.end(), [&](const Item& item) { return item.action == w.focus; });
        const auto index = it == actions.end() ? (backwards ? 0 : actions.size() - 1) : static_cast<size_t>(it - actions.begin());
        const auto next = (index + (backwards ? actions.size() - 1 : 1)) % actions.size();
        setFocus(w, actions[next].action, true);
        return;
    }
    if (key != VK_RETURN && key != VK_SPACE) return;
    if (w.focus != Action::none && w.focus != Action::directory &&
        std::any_of(actions.begin(), actions.end(), [&](const Item& item) { return item.action == w.focus; })) {
        perform(w, w.focus);
    } else if (key == VK_RETURN) {
        const auto primary = std::find_if(actions.begin(), actions.end(), [](const Item& item) { return item.primary; });
        if (primary != actions.end()) perform(w, primary->action);
    }
}

LRESULT CALLBACK editProc(HWND edit, UINT message, WPARAM wp, LPARAM lp) {
    const auto previous = reinterpret_cast<WNDPROC>(GetPropW(edit, L"MiSideEditProc"));
    if (message == WM_KEYDOWN && (wp == VK_TAB || wp == VK_RETURN || wp == VK_ESCAPE)) {
        SendMessageW(GetParent(edit), editKey, wp, lp);
        return 0;
    }
    if (message == WM_CHAR && (wp == L'\t' || wp == L'\r' || wp == 27)) return 0;
    if (message == WM_NCDESTROY) RemovePropW(edit, L"MiSideEditProc");
    return CallWindowProcW(previous, edit, message, wp, lp);
}

void region(Window& w) {
    HRGN clip = CreateRoundRectRgn(0, 0, w.p(width) + 1, w.p(height) + 1, w.p(34), w.p(34));
    if (!SetWindowRgn(w.hwnd, clip, TRUE)) DeleteObject(clip);
}

int fittingDpi(int dpi, const RECT& workArea) {
    return std::max(1, std::min({dpi,
        static_cast<int>((workArea.right - workArea.left) * 96 / width),
        static_cast<int>((workArea.bottom - workArea.top) * 96 / height)}));
}

LRESULT CALLBACK windowProc(HWND hwnd, UINT message, WPARAM wp, LPARAM lp) {
    if (message == WM_NCCREATE) {
        auto* w = static_cast<Window*>(reinterpret_cast<CREATESTRUCTW*>(lp)->lpCreateParams);
        w->hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(w));
    }
    auto* w = reinterpret_cast<Window*>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (!w) return DefWindowProcW(hwnd, message, wp, lp);
    switch (message) {
    case WM_CREATE: {
        w->edit = CreateWindowExW(0, L"EDIT", L"", WS_CHILD | ES_AUTOHSCROLL,
                                  0, 0, 0, 0, hwnd, nullptr, w->instance, nullptr);
        if (!w->edit) return -1;
        SetPropW(w->edit, L"MiSideEditProc", reinterpret_cast<HANDLE>(GetWindowLongPtrW(w->edit, GWLP_WNDPROC)));
        SetWindowLongPtrW(w->edit, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(editProc));
        SendMessageW(w->edit, EM_SETLIMITTEXT, 240, 0);
        SendMessageW(w->edit, EM_SETMARGINS, EC_LEFTMARGIN | EC_RIGHTMARGIN, 0);
        updateFonts(*w);
        return 0;
    }
    case WM_NCCALCSIZE: return 0;
    case WM_ERASEBKGND: return 1;
    case WM_PAINT: {
        PAINTSTRUCT paint{};
        const HDC dc = BeginPaint(hwnd, &paint);
        draw(*w, dc);
        EndPaint(hwnd, &paint);
        return 0;
    }
    case WM_CTLCOLOREDIT: {
        auto dc = reinterpret_cast<HDC>(wp);
        SetTextColor(dc, white);
        SetBkColor(dc, field);
        return reinterpret_cast<LRESULT>(w->editBackground);
    }
    case WM_COMMAND:
        if (reinterpret_cast<HWND>(lp) == w->edit && HIWORD(wp) == EN_SETFOCUS) {
            w->focus = Action::directory;
            w->invalidate();
        } else if (reinterpret_cast<HWND>(lp) == w->edit && HIWORD(wp) == EN_CHANGE && !w->validation.empty()) {
            w->validation.clear();
            w->invalidate();
        }
        return 0;
    case WM_NCHITTEST: {
        POINT point{GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
        ScreenToClient(hwnd, &point);
        if (point.y >= 0 && point.y < w->p(titleHeight) && point.x < w->p(661)) return HTCAPTION;
        return HTCLIENT;
    }
    case WM_DPICHANGED: {
        const auto* pos = reinterpret_cast<const RECT*>(lp);
        MONITORINFO display{sizeof(display)};
        int x = pos->left;
        int y = pos->top;
        if (GetMonitorInfoW(MonitorFromRect(pos, MONITOR_DEFAULTTONEAREST), &display)) {
            w->dpi = fittingDpi(HIWORD(wp), display.rcWork);
            x = std::clamp<int>(x, display.rcWork.left,
                std::max<LONG>(display.rcWork.left, display.rcWork.right - w->p(width)));
            y = std::clamp<int>(y, display.rcWork.top,
                std::max<LONG>(display.rcWork.top, display.rcWork.bottom - w->p(height)));
        } else {
            w->dpi = HIWORD(wp);
        }
        updateFonts(*w);
        SetWindowPos(hwnd, nullptr, x, y, w->p(width), w->p(height), SWP_NOZORDER | SWP_NOACTIVATE);
        region(*w);
        w->invalidate();
        return 0;
    }
    case WM_MOUSEMOVE: {
        const Action hovered = hit(*w, lp);
        if (hovered != w->hover) {
            w->hover = hovered;
            w->invalidate();
        }
        TRACKMOUSEEVENT track{sizeof(track), TME_LEAVE, hwnd, 0};
        TrackMouseEvent(&track);
        return 0;
    }
    case WM_MOUSELEAVE: w->hover = Action::none; w->invalidate(); return 0;
    case WM_LBUTTONDOWN:
        w->pressed = hit(*w, lp);
        if (w->pressed == Action::directory) { SetFocus(w->edit); break; }
        if (w->pressed != Action::none) { setFocus(*w, w->pressed, false); SetCapture(hwnd); }
        return 0;
    case WM_LBUTTONUP: {
        const auto action = w->pressed;
        w->pressed = Action::none;
        if (GetCapture() == hwnd) ReleaseCapture();
        if (action == hit(*w, lp)) perform(*w, action);
        if (IsWindow(hwnd)) w->invalidate();
        return 0;
    }
    case WM_CAPTURECHANGED: w->pressed = Action::none; w->invalidate(); return 0;
    case WM_KEYDOWN: case editKey: key(*w, wp); return 0;
    case WM_CLOSE: perform(*w, Action::close); return 0;
    case WM_TIMER: if (wp == progressTimer) poll(*w); return 0;
    case beginWork: start(*w); return 0;
    case WM_QUERYENDSESSION: return w->page != Page::progress;
    case WM_DESTROY: PostQuitMessage(static_cast<int>(w->status)); return 0;
    }
    return DefWindowProcW(hwnd, message, wp, lp);
}

DWORD show(Window& w) {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    w.dpi = GetDpiForSystem();
    wchar_t version[32]{};
    LoadStringW(w.instance, 104, version, ARRAYSIZE(version));
    w.version = version;
    const auto art = FindResourceW(w.instance, MAKEINTRESOURCEW(102), RT_RCDATA);
    if (art) {
        const auto data = static_cast<const BYTE*>(LockResource(LoadResource(w.instance, art)));
        w.stream = SHCreateMemStream(data, SizeofResource(w.instance, art));
        if (w.stream) w.artwork = Bitmap::FromStream(w.stream);
    }
    w.icon = static_cast<HICON>(LoadImageW(w.instance, MAKEINTRESOURCEW(101), IMAGE_ICON, 48, 48, LR_DEFAULTCOLOR));
    WNDCLASSEXW klass{sizeof(klass)};
    klass.lpfnWndProc = windowProc;
    klass.hInstance = w.instance;
    klass.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    klass.hIcon = klass.hIconSm = w.icon;
    klass.lpszClassName = L"MiSideNativeSetupWindow";
    if (!RegisterClassExW(&klass)) return GetLastError();
    POINT cursor{};
    GetCursorPos(&cursor);
    MONITORINFO display{sizeof(display)};
    if (!GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY), &display)) {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &display.rcWork, 0);
    }
    w.dpi = fittingDpi(w.dpi, display.rcWork);
    const auto cx = (display.rcWork.left + display.rcWork.right - w.p(width)) / 2;
    const auto cy = (display.rcWork.top + display.rcWork.bottom - w.p(height)) / 2;
    const auto caption = removing ? w.local(L"卸载 MiSide Wallpaper", L"Uninstall MiSide Wallpaper")
                                  : w.local(L"安装 MiSide Wallpaper", L"MiSide Wallpaper Setup");
    const HWND window = CreateWindowExW(WS_EX_APPWINDOW, klass.lpszClassName, caption,
                                        WS_POPUP | WS_SYSMENU | WS_CLIPCHILDREN,
                                        cx, cy, w.p(width), w.p(height), nullptr, nullptr, w.instance, &w);
    if (!window) return GetLastError();
    const int actualDpi = GetDpiForWindow(window);
    const int monitorDpi = actualDpi ? fittingDpi(actualDpi, display.rcWork) : w.dpi;
    if (monitorDpi && monitorDpi != w.dpi) {
        w.dpi = monitorDpi;
        updateFonts(w);
        const auto x = (display.rcWork.left + display.rcWork.right - w.p(width)) / 2;
        const auto y = (display.rcWork.top + display.rcWork.bottom - w.p(height)) / 2;
        SetWindowPos(window, nullptr, x, y, w.p(width), w.p(height), SWP_NOZORDER | SWP_NOACTIVATE);
    }
    region(w);
    if (w.options.passive && w.page != Page::error) w.page = Page::progress;
    ShowWindow(window, SW_SHOWNORMAL);
    UpdateWindow(window);
    if (w.options.passive && w.page != Page::error) PostMessageW(window, beginWork, 0, 0);
    MSG message{};
    BOOL state;
    while ((state = GetMessageW(&message, nullptr, 0, 0)) > 0) {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    return state == -1 ? GetLastError() : static_cast<DWORD>(message.wParam);
}

} // namespace

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int) {
    auto options = setup::parseOptions();
    if (removing && !options.relayParent) {
        const DWORD result = setup::relayUninstaller(options);
        if (!result || options.silent) return static_cast<int>(result);
        options.directory = setup::parentOf(setup::modulePath());
        options.passive = false;
        const HRESULT com = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
        GdiplusStartupInput input;
        ULONG_PTR token = 0;
        GdiplusStartup(&token, &input, nullptr);
        {
            Window window(instance, std::move(options));
            window.status = result;
            window.page = Page::error;
            show(window);
        }
        if (token) GdiplusShutdown(token);
        if (SUCCEEDED(com)) CoUninitialize();
        return static_cast<int>(result);
    }
    if (removing) {
        HANDLE parent = OpenProcess(SYNCHRONIZE, FALSE, options.relayParent);
        if (parent) {
            const auto waited = WaitForSingleObject(parent, 10000);
            CloseHandle(parent);
            if (waited != WAIT_OBJECT_0) return ERROR_BUSY;
        }
    }

    HANDLE mutex = CreateMutexW(nullptr, FALSE, L"Local\\MiSideWallpaper.Setup.{7446E74D-DD30-41F2-ACD8-4628A28D2A12}");
    const DWORD lock = mutex ? (GetLastError() == ERROR_ALREADY_EXISTS ? ERROR_ALREADY_EXISTS : ERROR_SUCCESS) : GetLastError();
    auto previous = removing ? setup::Installation{} : setup::previousInstallation();
    const auto directory = options.directory.empty() ? previous.directory : options.directory;
    DWORD result = lock;
    if (options.silent) {
        auto path = directory;
        if (!result && previous.legacyMsi) result = ERROR_INSTALL_ALREADY_RUNNING;
        if (!result && !setup::canonicalDirectory(path)) result = ERROR_INVALID_NAME;
        if (!result) {
            setup::Worker worker;
            result = worker.start(options, path, false, options.deleteData);
            if (!result) while (!worker.finished(result)) Sleep(150);
        }
    } else {
        const HRESULT com = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
        GdiplusStartupInput input;
        ULONG_PTR token = 0;
        if (GdiplusStartup(&token, &input, nullptr) == Ok) {
            {
                Window window(instance, std::move(options));
                window.directory = directory;
                window.mutablePath = !previous.installed && window.options.directory.empty();
                window.previous = std::move(previous);
                window.deleteData = window.options.deleteData;
                if (result) { window.status = result; window.page = Page::error; }
                result = show(window);
            }
            GdiplusShutdown(token);
        } else {
            result = ERROR_GEN_FAILURE;
        }
        if (SUCCEEDED(com)) CoUninitialize();
    }
    if (mutex) CloseHandle(mutex);
    if (removing) setup::cleanUninstallRelay();
    return static_cast<int>(result);
}
