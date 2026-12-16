#include "skin.h"

#include <commctrl.h>
#include <gdiplus.h>
#include <uxtheme.h>
#include <windowsx.h>

#include <algorithm>
#include <cwchar>
#include <iterator>
#include <memory>
#include <string>

#if defined(_MSC_VER) && defined(_M_IX86)
#pragma comment(linker, "/EXPORT:Attach=_Attach")
#endif

namespace {

using namespace Gdiplus;

constexpr UINT_PTR kRoot = 1, kPage = 2, kButton = 3, kText = 4;
constexpr UINT_PTR kEdit = 5, kProgress = 6, kCheckbox = 7, kChrome = 8;
constexpr UINT_PTR kPageTimer = 0x4D53;
constexpr UINT kLayoutMessage = WM_APP + 0x4D5;
constexpr int kCloseId = 0x4D53;
constexpr int kNativeBackId = 3;
constexpr int kWidth = 580, kHeight = 366;
constexpr int kChromeHeight = 47, kFooterHeight = 66;
constexpr wchar_t kProduct[] = L"MiSide Wallpaper";
constexpr DWORD kNativeFrame = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
constexpr DWORD kNativeEdges = WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE | WS_EX_CONTEXTHELP;

constexpr COLORREF kGround = RGB(16, 18, 25), kPanel = RGB(24, 28, 38);
constexpr COLORREF kLevel = RGB(32, 37, 52), kField = RGB(18, 22, 32);
constexpr COLORREF kLine = RGB(45, 52, 68), kHairline = RGB(37, 44, 58);
constexpr COLORREF kTextColor = RGB(240, 242, 248), kBody = RGB(171, 179, 197);
constexpr COLORREF kMuted = RGB(140, 151, 174), kAccent = RGB(136, 166, 255);
constexpr COLORREF kAccentInk = RGB(18, 24, 42);

struct SkinState {
    HWND root = nullptr;
    HWND page = nullptr;
    HWND titleBar = nullptr;
    HWND close = nullptr;
    ULONG_PTR gdiplus = 0;
    std::unique_ptr<Bitmap> image;
    std::unique_ptr<Bitmap> icon;
    HDC canvas = nullptr;
    HBITMAP backdrop = nullptr;
    HGDIOBJ previousBitmap = nullptr;
    HBRUSH editBrush = nullptr;
    HFONT heading = nullptr, body = nullptr, strong = nullptr;
    HFONT chrome = nullptr, versionFont = nullptr, edit = nullptr;
    std::wstring version;
    bool welcome = false;
    bool success = false;
    bool chinese = false;
    bool backIsDefault = false;
    bool dirty = true;
    bool layingOut = false;
    int dpi = 96;

    void reset_fonts() {
        for (HFONT font : {heading, body, strong, chrome, versionFont, edit}) {
            if (font) DeleteObject(font);
        }
        heading = body = strong = chrome = versionFont = edit = nullptr;
    }

    void reset_canvas() {
        if (canvas) {
            if (previousBitmap) SelectObject(canvas, previousBitmap);
            DeleteDC(canvas);
        }
        if (backdrop) DeleteObject(backdrop);
        canvas = nullptr;
        backdrop = nullptr;
        previousBitmap = nullptr;
    }

    ~SkinState() {
        reset_canvas();
        reset_fonts();
        if (editBrush) DeleteObject(editBrush);
        icon.reset();
        image.reset();
        if (gdiplus) GdiplusShutdown(gdiplus);
    }
};

SkinState* state = nullptr;

int px(int logical) { return skin::metrics().px(logical); }

Color color(COLORREF rgb, BYTE alpha = 255) {
    return Color(alpha, GetRValue(rgb), GetGValue(rgb), GetBValue(rgb));
}

void rounded_path(GraphicsPath& path, const RectF& rect, float radius) {
    const float d = std::min({radius * 2, rect.Width, rect.Height});
    if (d <= 0) return;
    path.AddArc(rect.X, rect.Y, d, d, 180, 90);
    path.AddArc(rect.GetRight() - d, rect.Y, d, d, 270, 90);
    path.AddArc(rect.GetRight() - d, rect.GetBottom() - d, d, d, 0, 90);
    path.AddArc(rect.X, rect.GetBottom() - d, d, d, 90, 90);
    path.CloseFigure();
}

void rounded_box(Graphics& graphics, const RectF& rect, float radius,
                 const Color& fill, const Color& outline = Color(0, 0, 0, 0)) {
    GraphicsPath path;
    rounded_path(path, rect, radius);
    if (fill.GetAlpha()) {
        SolidBrush brush(fill);
        graphics.FillPath(&brush, &path);
    }
    if (outline.GetAlpha()) {
        Pen pen(outline, static_cast<REAL>(px(1)));
        graphics.DrawPath(&pen, &path);
    }
}

HFONT make_font(int height, int weight, const wchar_t* face = L"Microsoft YaHei UI") {
    return CreateFontW(-px(height), 0, 0, 0, weight, FALSE, FALSE, FALSE,
                       DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                       CLEARTYPE_QUALITY, DEFAULT_PITCH, face);
}

void create_fonts() {
    state->reset_fonts();
    state->heading = make_font(22, FW_BOLD);
    state->body = make_font(13, FW_NORMAL);
    state->strong = make_font(13, FW_BOLD);
    state->chrome = make_font(13, FW_SEMIBOLD, L"Segoe UI");
    state->versionFont = make_font(12, FW_NORMAL, L"Segoe UI");
    state->edit = make_font(12, FW_NORMAL, L"Segoe UI");
}

void draw_text(HDC dc, const wchar_t* text, RECT rect, HFONT font, COLORREF ink, UINT flags) {
    HGDIOBJ previous = font ? SelectObject(dc, font) : nullptr;
    const int mode = SetBkMode(dc, TRANSPARENT);
    const auto oldColor = SetTextColor(dc, ink);
    DrawTextW(dc, text, -1, &rect, flags);
    SetTextColor(dc, oldColor);
    SetBkMode(dc, mode);
    if (previous) SelectObject(dc, previous);
}

std::wstring window_text(HWND window) {
    const int length = GetWindowTextLengthW(window);
    std::wstring text(static_cast<size_t>(length) + 1, L'\0');
    text.resize(GetWindowTextW(window, text.data(), length + 1));
    return text;
}

void draw_card(Graphics& graphics, const RectF& card) {
    GraphicsPath path;
    rounded_path(path, card, static_cast<REAL>(px(12)));
    const GraphicsState restore = graphics.Save();
    graphics.SetClip(&path);
    SolidBrush base(color(kPanel));
    graphics.FillRectangle(&base, card);

    if (auto* image = state->image.get()) {
        const float imageWidth = static_cast<float>(image->GetWidth());
        const float imageHeight = static_cast<float>(image->GetHeight());
        const float scale = std::max(card.Width / imageWidth, card.Height / imageHeight);
        const float w = imageWidth * scale, h = imageHeight * scale;
        const float position = state->welcome ? 0.42f : 0.44f;
        const RectF target(card.X - (w - card.Width) / 2, card.Y - (h - card.Height) * position, w, h);
        graphics.SetInterpolationMode(InterpolationModeHighQualityBicubic);
        graphics.DrawImage(image, target);

        if (state->welcome) {
            LinearGradientBrush tint(card, color(kGround, 26), color(kGround), LinearGradientModeVertical);
            Color colors[] = {color(kGround, 26), color(kGround, 26), color(kGround, 134),
                              color(kGround, 235), color(kGround)};
            REAL stops[] = {0, 0.39f, 0.61f, 0.84f, 1};
            tint.SetInterpolationColors(colors, stops, 5);
            graphics.FillRectangle(&tint, card);
        } else {
            LinearGradientBrush tint(card, color(kPanel), color(kPanel, 217), LinearGradientModeHorizontal);
            Color colors[] = {color(kPanel), color(kPanel), color(kPanel, 244), color(kPanel, 217)};
            REAL stops[] = {0, 0.10f, 0.45f, 1};
            tint.SetInterpolationColors(colors, stops, 4);
            graphics.FillRectangle(&tint, card);
        }
    }
    graphics.Restore(restore);

    Pen border(color(kLine), static_cast<REAL>(px(1)));
    graphics.DrawPath(&border, &path);
}

void draw_success(Graphics& graphics) {
    const RectF rect(static_cast<REAL>(px(45)), static_cast<REAL>(px(90)),
                     static_cast<REAL>(px(34)), static_cast<REAL>(px(34)));
    rounded_box(graphics, rect, static_cast<REAL>(px(9)), Color(29, 54, 51), Color(52, 92, 81));
    Pen check(Color(120, 214, 170), static_cast<REAL>(px(2)));
    const Point points[] = {{px(54), px(107)}, {px(60), px(113)}, {px(70), px(102)}};
    graphics.DrawLines(&check, points, 3);
}

bool prepare_background(HDC target) {
    if (!state->dirty && state->canvas) return true;
    RECT client{};
    GetClientRect(state->root, &client);
    if (client.right <= 0 || client.bottom <= 0) return false;
    state->reset_canvas();
    state->canvas = CreateCompatibleDC(target);
    state->backdrop = CreateCompatibleBitmap(target, client.right, client.bottom);
    if (!state->canvas || !state->backdrop) return false;
    state->previousBitmap = SelectObject(state->canvas, state->backdrop);

    const int footer = client.bottom - px(kFooterHeight);
    {
        Graphics graphics(state->canvas);
        graphics.SetSmoothingMode(SmoothingModeAntiAlias);
        graphics.Clear(color(kGround));
        SolidBrush panel(color(kPanel));
        graphics.FillRectangle(&panel, 0, 0, static_cast<int>(client.right), px(kChromeHeight));
        graphics.FillRectangle(&panel, 0, footer, static_cast<int>(client.right), px(kFooterHeight));
        Pen separator(color(kHairline), static_cast<REAL>(px(1)));
        graphics.DrawLine(&separator, 0, px(kChromeHeight), static_cast<int>(client.right), px(kChromeHeight));
        graphics.DrawLine(&separator, 0, footer, static_cast<int>(client.right), footer);

        if (client.right > px(46) && footer > px(90)) {
            const RectF card(static_cast<REAL>(px(23)), static_cast<REAL>(px(69)),
                             static_cast<REAL>(client.right - px(46)), static_cast<REAL>(footer - px(90)));
            draw_card(graphics, card);
            if (state->success) draw_success(graphics);
        }
        if (state->icon) {
            graphics.SetInterpolationMode(InterpolationModeHighQualityBicubic);
            graphics.DrawImage(state->icon.get(), px(14), px(13), px(21), px(21));
        }
        rounded_box(graphics, RectF(0.5f, 0.5f, client.right - 1.0f, client.bottom - 1.0f),
                    static_cast<REAL>(px(15)), Color(0, 0, 0, 0), color(kLine));
    }

    constexpr UINT textFlags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    RECT title{px(44), 0, client.right - px(50), px(kChromeHeight)};
    draw_text(state->canvas, kProduct, title, state->chrome, kTextColor, textFlags);
    if (!state->version.empty()) {
        HGDIOBJ previous = SelectObject(state->canvas, state->chrome);
        SIZE titleSize{};
        GetTextExtentPoint32W(state->canvas, kProduct, static_cast<int>(std::size(kProduct) - 1), &titleSize);
        if (previous) SelectObject(state->canvas, previous);
        title.left += titleSize.cx + px(12);
        draw_text(state->canvas, state->version.c_str(), title, state->versionFont, kMuted, textFlags);
    }
    state->dirty = false;
    return true;
}

void copy_background(HWND window, HDC dc, const RECT& rect, bool includeNonClient = false) {
    if (prepare_background(dc)) {
        POINT origin{0, 0};
        if (includeNonClient) {
            RECT windowRect{};
            GetWindowRect(window, &windowRect);
            origin = {windowRect.left, windowRect.top};
            ScreenToClient(state->root, &origin);
        } else {
            MapWindowPoints(window, state->root, &origin, 1);
        }
        BitBlt(dc, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top,
               state->canvas, origin.x + rect.left, origin.y + rect.top, SRCCOPY);
    } else {
        FillRect(dc, &rect, GetSysColorBrush(COLOR_WINDOW));
    }
}

bool mouse_in(HWND window) {
    POINT cursor{};
    return GetCursorPos(&cursor) && WindowFromPoint(cursor) == window;
}

bool focus_visible(HWND window) {
    return GetFocus() == window && !(SendMessageW(window, WM_QUERYUISTATE, 0, 0) & UISF_HIDEFOCUS);
}

bool system_close(UINT message, WPARAM key, LPARAM flags) {
    if (message != WM_SYSKEYDOWN || key != VK_F4 || !(HIWORD(flags) & KF_ALTDOWN)) return false;
    if (!(HIWORD(flags) & KF_REPEAT)) PostMessageW(state->root, WM_CLOSE, 0, 0);
    return true;
}

UINT label_flags(HWND window) {
    return SendMessageW(window, WM_QUERYUISTATE, 0, 0) & UISF_HIDEACCEL ? DT_HIDEPREFIX : 0;
}

void draw_button(HWND window, HDC dc, RECT rect, skin::ButtonStyle style) {
    using skin::ButtonStyle;
    const bool enabled = IsWindowEnabled(window) != FALSE;
    const bool hover = enabled && mouse_in(window);
    const bool pressed = enabled && (SendMessageW(window, BM_GETSTATE, 0, 0) & BST_PUSHED);
    const bool focus = enabled && focus_visible(window);
    const bool primary = style == ButtonStyle::Primary || style == ButtonStyle::Next;
    const bool close = style == ButtonStyle::Close;
    const bool ghost = close || style == ButtonStyle::Ghost || style == ButtonStyle::Back || style == ButtonStyle::Details;
    Color fill(0, 0, 0, 0), border(0, 0, 0, 0);
    COLORREF ink = kTextColor;
    if (primary) {
        fill = color(!enabled ? RGB(59, 72, 106) : pressed ? RGB(111, 144, 235) : hover ? RGB(158, 181, 255) : kAccent);
        ink = enabled ? kAccentInk : kMuted;
    } else if (ghost) {
        fill = color(kLevel, hover || focus || pressed ? 215 : 0);
        ink = enabled && hover ? kTextColor : enabled ? kBody : kMuted;
    } else {
        fill = color(!enabled ? kPanel : pressed ? kGround : hover ? RGB(43, 50, 68) : kLevel);
        border = color(kLine);
        ink = enabled ? kTextColor : kMuted;
    }
    if (focus) border = color(primary ? kAccentInk : kAccent);

    const auto w = static_cast<REAL>(rect.right), h = static_cast<REAL>(rect.bottom);
    const REAL cx = w / 2, cy = h / 2;
    const bool arrow = style == ButtonStyle::Back || style == ButtonStyle::Next || style == ButtonStyle::Details;
    auto text = window_text(window);
    if (text.empty() && GetParent(window) == state->root && GetDlgCtrlID(window) == IDCANCEL) {
        text = state->chinese ? L"\u53D6\u6D88" : L"Cancel";
    }
    const auto font = primary ? state->strong : state->body;
    RECT label = rect;
    UINT align = DT_CENTER;
    if (arrow) {
        const auto previous = SelectObject(dc, font);
        RECT measure{};
        DrawTextW(dc, text.c_str(), -1, &measure, DT_CALCRECT | DT_SINGLELINE | label_flags(window));
        if (previous) SelectObject(dc, previous);
        const int total = std::min(static_cast<int>(measure.right) + px(15), static_cast<int>(rect.right));
        label.left = style == ButtonStyle::Next ? (rect.right - total) / 2 : px(2);
        label.right = std::min(label.left + total, rect.right);
        if (style == ButtonStyle::Back) label.left += px(15);
        else label.right -= px(15);
        align = DT_LEFT;
    }

    {
        Graphics graphics(dc);
        graphics.SetSmoothingMode(SmoothingModeAntiAlias);
        rounded_box(graphics, RectF(0.5f, 0.5f, w - 1, h - 1), static_cast<REAL>(px(8)), fill, border);
        Pen pen(color(ink), static_cast<REAL>(px(1)) * 1.25f);
        if (close) {
            const auto radius = static_cast<REAL>(px(5));
            graphics.DrawLine(&pen, cx - radius, cy - radius, cx + radius, cy + radius);
            graphics.DrawLine(&pen, cx - radius, cy + radius, cx + radius, cy - radius);
        } else if (arrow) {
            const auto d = static_cast<REAL>(px(3));
            const auto x = static_cast<REAL>(style == ButtonStyle::Back ? label.left - px(10) : label.right + px(8));
            PointF chevron[] = {{x - d, cy - d}, {x, cy}, {x - d, cy + d}};
            if (style == ButtonStyle::Back) {
                chevron[0].X = chevron[2].X = x + d;
            } else if (style == ButtonStyle::Details) {
                chevron[0] = {x - d, cy - d / 2};
                chevron[1] = {x, cy + d / 2};
                chevron[2] = {x + d, cy - d / 2};
            }
            graphics.DrawLines(&pen, chevron, 3);
        }
    }
    if (!close) {
        draw_text(dc, text.c_str(), label, font, ink,
                  align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | label_flags(window));
    }
}

void draw_checkbox(HWND window, HDC dc, RECT rect) {
    const bool enabled = IsWindowEnabled(window) != FALSE;
    const auto checked = SendMessageW(window, BM_GETCHECK, 0, 0);
    const auto type = GetWindowLongPtrW(window, GWL_STYLE) & BS_TYPEMASK;
    const bool radio = type == BS_RADIOBUTTON || type == BS_AUTORADIOBUTTON;
    const int size = px(15), top = (rect.bottom - size) / 2;
    const bool hover = enabled && mouse_in(window);
    const auto tickColor = color(enabled ? kAccentInk : kBody);
    {
        Graphics graphics(dc);
        graphics.SetSmoothingMode(SmoothingModeAntiAlias);
        const RectF indicator(0.5f, top + 0.5f, size - 1.0f, size - 1.0f);
        auto outline = color(hover || focus_visible(window) ? kAccent : kMuted);
        Pen pen(tickColor, static_cast<REAL>(px(2)));
        if (radio) {
            SolidBrush background(color(kField));
            Pen border(outline, static_cast<REAL>(px(1)));
            graphics.FillEllipse(&background, indicator);
            graphics.DrawEllipse(&border, indicator);
            if (checked == BST_CHECKED) {
                const int inset = px(4);
                SolidBrush dot(color(enabled ? kAccent : kMuted));
                graphics.FillEllipse(&dot, inset, top + inset, size - 2 * inset, size - 2 * inset);
            }
        } else {
            rounded_box(graphics, indicator, static_cast<REAL>(px(3)),
                        color(checked ? (enabled ? kAccent : kMuted) : kField), outline);
        }
        if (!radio && checked == BST_CHECKED) {
            const Point tick[] = {{px(3), top + px(7)}, {px(6), top + px(10)}, {px(12), top + px(4)}};
            graphics.DrawLines(&pen, tick, 3);
        } else if (checked == BST_INDETERMINATE) {
            graphics.DrawLine(&pen, px(4), top + px(7), px(11), top + px(7));
        }
    }
    rect.left += size + px(8);
    draw_text(dc, window_text(window).c_str(), rect, state->body, enabled ? kBody : kMuted,
              DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | label_flags(window));
    if (focus_visible(window)) DrawFocusRect(dc, &rect);
}

void draw_progress(HWND window, HDC dc, const RECT& rect) {
    if (!rect.right || !rect.bottom) return;
    PBRANGE range{};
    SendMessageW(window, PBM_GETRANGE, 0, reinterpret_cast<LPARAM>(&range));
    const auto position = static_cast<LONG>(SendMessageW(window, PBM_GETPOS, 0, 0));
    const double fraction = range.iHigh > range.iLow
        ? std::clamp((static_cast<double>(position) - range.iLow) / (static_cast<double>(range.iHigh) - range.iLow), 0.0, 1.0)
        : 0.0;
    const auto w = static_cast<REAL>(rect.right), h = static_cast<REAL>(rect.bottom);
    Graphics graphics(dc);
    graphics.SetSmoothingMode(SmoothingModeAntiAlias);
    rounded_box(graphics, RectF(0, 0, w, h), h / 2, Color(43, 52, 73));
    const auto filled = static_cast<REAL>(w * fraction);
    if (filled > 0) {
        const RectF progress(0, 0, filled, h);
        GraphicsPath path;
        rounded_path(path, progress, h / 2);
        LinearGradientBrush gradient(progress, Color(117, 153, 252), Color(169, 149, 248), LinearGradientModeHorizontal);
        graphics.FillPath(&gradient, &path);
    }
}

void draw_static(HWND window, HDC dc, RECT rect, skin::TextStyle style) {
    using skin::TextStyle;
    const auto nativeStyle = GetWindowLongPtrW(window, GWL_STYLE);
    UINT flags = DT_WORDBREAK | DT_END_ELLIPSIS;
    if (nativeStyle & SS_NOPREFIX) flags |= DT_NOPREFIX;
    else flags |= label_flags(window);
    switch (nativeStyle & SS_TYPEMASK) {
        case SS_CENTER: flags |= DT_CENTER; break;
        case SS_RIGHT: flags |= DT_RIGHT; break;
        default: flags |= DT_LEFT; break;
    }
    if (nativeStyle & SS_CENTERIMAGE) {
        flags &= ~DT_WORDBREAK;
        flags |= DT_SINGLELINE | DT_VCENTER;
    }
    auto font = state->body;
    COLORREF ink = state->welcome ? RGB(220, 226, 239) : kBody;
    switch (style) {
        case TextStyle::Heading: font = state->heading; ink = kTextColor; break;
        case TextStyle::Muted: font = state->versionFont; ink = kMuted; break;
        case TextStyle::Strong: font = state->strong; ink = kTextColor; break;
        case TextStyle::Body: break;
    }
    draw_text(dc, window_text(window).c_str(), rect, font, ink, flags);
}

void draw_control(HWND window, HDC dc, const RECT& rect, UINT_PTR id, DWORD_PTR style) {
    copy_background(window, dc, rect);
    switch (id) {
        case kButton: draw_button(window, dc, rect, static_cast<skin::ButtonStyle>(style)); break;
        case kCheckbox: draw_checkbox(window, dc, rect); break;
        case kProgress: draw_progress(window, dc, rect); break;
        case kText: draw_static(window, dc, rect, static_cast<skin::TextStyle>(style)); break;
    }
}

void paint_control(HWND window, HDC destination, const RECT& rect, UINT_PTR id, DWORD_PTR style) {
    if (id != kButton && id != kCheckbox) {
        draw_control(window, destination, rect, id, style);
        return;
    }
    HDC buffer = CreateCompatibleDC(destination);
    HBITMAP bitmap = CreateCompatibleBitmap(destination, rect.right, rect.bottom);
    if (buffer && bitmap) {
        HGDIOBJ old = SelectObject(buffer, bitmap);
        draw_control(window, buffer, rect, id, style);
        BitBlt(destination, 0, 0, rect.right, rect.bottom, buffer, 0, 0, SRCCOPY);
        SelectObject(buffer, old);
    } else {
        draw_control(window, destination, rect, id, style);
    }
    if (bitmap) DeleteObject(bitmap);
    if (buffer) DeleteDC(buffer);
}

LRESULT CALLBACK control_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam,
                             UINT_PTR id, DWORD_PTR style) {
    if (message == WM_NCDESTROY) RemoveWindowSubclass(window, control_proc, id);
    if (!state) return DefSubclassProc(window, message, wParam, lParam);
    if (system_close(message, wParam, lParam)) return 0;
    if (id == kButton && style == static_cast<DWORD_PTR>(skin::ButtonStyle::Back)) {
        // The dialog manager changes the default pushbutton type during page transitions.
        // Retain the keyboard semantics, but keep native drawing disabled for this HWND.
        if (message == BM_SETSTYLE) {
            state->backIsDefault = (wParam & BS_TYPEMASK) == BS_DEFPUSHBUTTON;
            wParam = (wParam & ~static_cast<WPARAM>(BS_TYPEMASK)) | BS_OWNERDRAW;
        } else if (message == WM_STYLECHANGING && static_cast<int>(wParam) == GWL_STYLE) {
            auto& change = *reinterpret_cast<STYLESTRUCT*>(lParam);
            change.styleNew = (change.styleNew & ~BS_TYPEMASK) | BS_OWNERDRAW | WS_CLIPSIBLINGS;
        } else if (message == WM_GETDLGCODE) {
            const auto code = DefSubclassProc(window, message, wParam, lParam);
            return (code & ~(DLGC_DEFPUSHBUTTON | DLGC_UNDEFPUSHBUTTON)) | DLGC_BUTTON |
                   (state->backIsDefault ? DLGC_DEFPUSHBUTTON : DLGC_UNDEFPUSHBUTTON);
        }
    }
    if (message == WM_NCHITTEST && id == kChrome) return HTTRANSPARENT;
    if (message == WM_ERASEBKGND) return TRUE;
    if (message == WM_PAINT || message == WM_PRINTCLIENT) {
        PAINTSTRUCT paint{};
        HDC dc = message == WM_PAINT ? BeginPaint(window, &paint) : reinterpret_cast<HDC>(wParam);
        RECT rect{};
        GetClientRect(window, &rect);
        if (dc && rect.right && rect.bottom) paint_control(window, dc, rect, id, style);
        if (message == WM_PAINT) EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_MOUSEMOVE && (id == kButton || id == kCheckbox)) {
        TRACKMOUSEEVENT track{sizeof(track), TME_LEAVE, window, 0};
        TrackMouseEvent(&track);
    }
    const LRESULT result = DefSubclassProc(window, message, wParam, lParam);
    switch (message) {
        case BM_SETSTATE: case BM_SETCHECK: case BM_SETSTYLE:
        case WM_MOUSEMOVE: case WM_MOUSELEAVE: case WM_CAPTURECHANGED:
        case WM_SETFOCUS: case WM_KILLFOCUS: case WM_ENABLE: case WM_SETTEXT:
        case WM_UPDATEUISTATE: case WM_SHOWWINDOW: case WM_WINDOWPOSCHANGED:
        case PBM_SETPOS: case PBM_SETSTEP: case PBM_STEPIT: case PBM_DELTAPOS:
        case PBM_SETRANGE: case PBM_SETRANGE32:
            InvalidateRect(window, nullptr, FALSE);
            break;
    }
    return result;
}

LRESULT CALLBACK edit_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam,
                          UINT_PTR id, DWORD_PTR) {
    if (message == WM_NCDESTROY) RemoveWindowSubclass(window, edit_proc, id);
    if (!state) return DefSubclassProc(window, message, wParam, lParam);
    if (system_close(message, wParam, lParam)) return 0;
    if (message == WM_NCCALCSIZE) {
        auto& rect = wParam ? reinterpret_cast<NCCALCSIZE_PARAMS*>(lParam)->rgrc[0]
                           : *reinterpret_cast<RECT*>(lParam);
        const int padding = std::max(px(3), static_cast<int>((rect.bottom - rect.top - px(16)) / 2));
        InflateRect(&rect, -px(10), -padding);
        return 0;
    }
    if (message == WM_NCPAINT) {
        HDC dc = GetWindowDC(window);
        if (dc) {
            RECT rect{}, client{};
            GetWindowRect(window, &rect);
            GetClientRect(window, &client);
            MapWindowPoints(window, nullptr, reinterpret_cast<POINT*>(&client), 2);
            OffsetRect(&client, -rect.left, -rect.top);
            OffsetRect(&rect, -rect.left, -rect.top);
            ExcludeClipRect(dc, client.left, client.top, client.right, client.bottom);
            copy_background(window, dc, rect, true);
            {
                Graphics graphics(dc);
                graphics.SetSmoothingMode(SmoothingModeAntiAlias);
                rounded_box(graphics, RectF(0.5f, 0.5f, rect.right - 1.0f, rect.bottom - 1.0f),
                            static_cast<REAL>(px(8)), color(kField),
                            color(GetFocus() == window ? kAccent : RGB(61, 73, 97)));
            }
            ReleaseDC(window, dc);
        }
        return 0;
    }
    const auto result = DefSubclassProc(window, message, wParam, lParam);
    if (message == WM_SETFOCUS || message == WM_KILLFOCUS || message == WM_ENABLE) {
        RedrawWindow(window, nullptr, nullptr, RDW_INVALIDATE | RDW_FRAME);
    }
    return result;
}

LRESULT CALLBACK page_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam,
                          UINT_PTR id, DWORD_PTR) {
    if (message == WM_NCDESTROY) RemoveWindowSubclass(window, page_proc, id);
    if (!state) return DefSubclassProc(window, message, wParam, lParam);
    if (system_close(message, wParam, lParam)) return 0;
    if (message == WM_WINDOWPOSCHANGING) {
        const auto result = DefSubclassProc(window, message, wParam, lParam);
        auto& position = *reinterpret_cast<WINDOWPOS*>(lParam);
        if (!(position.flags & SWP_NOMOVE)) {
            position.x = 0;
            position.y = px(kChromeHeight);
        }
        if (!(position.flags & SWP_NOSIZE)) {
            position.cx = px(kWidth);
            position.cy = px(kHeight - kFooterHeight) - px(kChromeHeight);
        }
        return result;
    }
    if (message == WM_ERASEBKGND) return TRUE;
    if (message == WM_PAINT || message == WM_PRINTCLIENT) {
        PAINTSTRUCT paint{};
        HDC dc = message == WM_PAINT ? BeginPaint(window, &paint) : reinterpret_cast<HDC>(wParam);
        RECT rect{};
        GetClientRect(window, &rect);
        if (dc) copy_background(window, dc, rect);
        if (message == WM_PAINT) EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_CTLCOLOREDIT || message == WM_CTLCOLORSTATIC) {
        DWORD_PTR unused = 0;
        if (GetWindowSubclass(reinterpret_cast<HWND>(lParam), edit_proc, kEdit, &unused)) {
            auto dc = reinterpret_cast<HDC>(wParam);
            SetTextColor(dc, kTextColor);
            SetBkColor(dc, kField);
            return reinterpret_cast<LRESULT>(state->editBrush);
        }
    }
    if (message == WM_SHOWWINDOW || message == WM_NCDESTROY) {
        PostMessageW(state->root, kLayoutMessage, 0, 0);
    }
    return DefSubclassProc(window, message, wParam, lParam);
}

HWND visible_page(HWND parent) {
    for (HWND child = GetWindow(parent, GW_CHILD); child; child = GetWindow(child, GW_HWNDNEXT)) {
        wchar_t name[16]{};
        if ((GetWindowLongPtrW(child, GWL_STYLE) & WS_VISIBLE) && GetClassNameW(child, name, 16)
            && wcscmp(name, L"#32770") == 0) {
            return child;
        }
    }
    return nullptr;
}

void update_page(bool force = false) {
    const HWND page = visible_page(state->root);
    if (page && (force || page != state->page)) skin::layout_page(page);
    if (!page) state->page = nullptr;
}

void position_chrome(HWND window) {
    RECT client{};
    GetClientRect(window, &client);
    if (state->titleBar) SetWindowPos(state->titleBar, HWND_TOP, 0, 0, client.right, px(kChromeHeight) + 1, SWP_NOACTIVATE);
    if (state->close) SetWindowPos(state->close, HWND_TOP, client.right - px(43), px(10), px(29), px(27), SWP_NOACTIVATE);
    if (const auto back = GetDlgItem(window, kNativeBackId)) {
        SetWindowPos(back, nullptr, px(22), px(314), px(90), px(37), SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

void hide_legacy_surfaces(HWND window) {
    for (HWND child = GetWindow(window, GW_CHILD); child; child = GetWindow(child, GW_HWNDNEXT)) {
        if (child == state->titleBar) continue;
        wchar_t name[16]{};
        if (GetClassNameW(child, name, 16) && _wcsicmp(name, WC_STATICW) == 0) ShowWindow(child, SW_HIDE);
    }
}

void update_shape(HWND window) {
    RECT client{};
    GetClientRect(window, &client);
    HRGN region = CreateRoundRectRgn(0, 0, client.right + 1, client.bottom + 1, px(30), px(30));
    if (region && !SetWindowRgn(window, region, TRUE)) DeleteObject(region);
    position_chrome(window);
}

LRESULT CALLBACK root_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam,
                          UINT_PTR id, DWORD_PTR) {
    if (system_close(message, wParam, lParam)) return 0;
    switch (message) {
        case WM_NCCALCSIZE:
        case WM_NCPAINT:
            return 0;
        case WM_NCACTIVATE:
            return TRUE;
        case WM_STYLECHANGING: {
            const int kind = static_cast<int>(wParam);
            auto& change = *reinterpret_cast<STYLESTRUCT*>(lParam);
            if (kind == GWL_STYLE) change.styleNew = (change.styleNew & ~kNativeFrame) | WS_CLIPCHILDREN;
            if (kind == GWL_EXSTYLE) change.styleNew &= ~kNativeEdges;
            break;
        }
        case WM_NCHITTEST: {
            POINT point{GET_X_LPARAM(lParam), GET_Y_LPARAM(lParam)};
            RECT close{};
            if (state->close) GetWindowRect(state->close, &close);
            if (PtInRect(&close, point)) return HTCLIENT;
            ScreenToClient(window, &point);
            RECT client{};
            GetClientRect(window, &client);
            if (PtInRect(&client, point)) return point.y < px(kChromeHeight) ? HTCAPTION : HTCLIENT;
            return HTNOWHERE;
        }
        case WM_ERASEBKGND:
            return TRUE;
        case WM_PAINT: {
            PAINTSTRUCT paint{};
            HDC dc = BeginPaint(window, &paint);
            if (dc) copy_background(window, dc, paint.rcPaint);
            EndPaint(window, &paint);
            return 0;
        }
        case WM_DRAWITEM: {
            const auto* item = reinterpret_cast<const DRAWITEMSTRUCT*>(lParam);
            if (item && item->CtlType == ODT_BUTTON && item->CtlID == kNativeBackId &&
                item->hwndItem == GetDlgItem(window, kNativeBackId)) {
                paint_control(item->hwndItem, item->hDC, item->rcItem, kButton,
                              static_cast<DWORD_PTR>(skin::ButtonStyle::Back));
                return TRUE;
            }
            break;
        }
        case WM_COMMAND:
            if (pages::footer_command(window, state->page, wParam, lParam)) return 0;
            if (LOWORD(wParam) == kCloseId && reinterpret_cast<HWND>(lParam) == state->close) {
                SendMessageW(window, WM_CLOSE, 0, 0);
                return 0;
            }
            break;
        case WM_SIZE:
            state->dirty = true;
            update_shape(window);
            PostMessageW(window, kLayoutMessage, TRUE, 0);
            break;
        case WM_DPICHANGED: {
            const RECT& next = *reinterpret_cast<const RECT*>(lParam);
            state->dpi = HIWORD(wParam);
            create_fonts();
            state->dirty = true;
            SetWindowPos(window, nullptr, next.left, next.top, px(kWidth), px(kHeight), SWP_NOZORDER | SWP_NOACTIVATE);
            return 0;
        }
        case WM_SHOWWINDOW:
        case WM_PARENTNOTIFY:
            PostMessageW(window, kLayoutMessage, 0, 0);
            break;
        case kLayoutMessage:
            update_page(wParam != 0);
            return 0;
        case WM_TIMER:
            if (wParam == kPageTimer) {
                update_page();
                if (state->page) pages::refresh(window, state->page);
                return 0;
            }
            break;
        case WM_NCDESTROY: {
            KillTimer(window, kPageTimer);
            RemoveWindowSubclass(window, root_proc, id);
            auto* finished = state;
            state = nullptr;
            delete finished;
            return DefSubclassProc(window, message, wParam, lParam);
        }
    }
    return DefSubclassProc(window, message, wParam, lParam);
}

void install_control(HWND window, UINT_PTR id, DWORD_PTR style = 0) {
    if (!state || !IsWindow(window)) return;
    SetWindowSubclass(window, control_proc, id, style);
    InvalidateRect(window, nullptr, FALSE);
}

void repaint_background() {
    state->dirty = true;
    RedrawWindow(state->root, nullptr, nullptr, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

std::unique_ptr<Bitmap> load_bitmap(const std::wstring& filename) {
    if (filename.empty()) return {};
    std::unique_ptr<Bitmap> image(Bitmap::FromFile(filename.c_str()));
    if (!image || image->GetLastStatus() != Ok || !image->GetWidth() || !image->GetHeight()) return {};
    return image;
}

// The x86 Unicode NSIS stack stores the first script argument at the head.
struct NsisStack {
    NsisStack* next;
    wchar_t text[1];
};

std::wstring pop_argument(NsisStack** stack, int stringSize) {
    if (!stack || !*stack || stringSize <= 0) return {};
    auto* item = *stack;
    const auto size = wcsnlen_s(item->text, stringSize);
    std::wstring text(item->text, size);
    *stack = item->next;
    GlobalFree(item);
    return text;
}

}  // namespace

namespace skin {

HWND window() { return state ? state->root : nullptr; }
Metrics metrics() { return {state ? state->dpi : 96}; }

void set_welcome(bool welcome) {
    if (!state || state->welcome == welcome) return;
    state->welcome = welcome;
    repaint_background();
}

void set_success(bool success) {
    if (!state || state->success == success) return;
    state->success = success;
    repaint_background();
}

void set_version(const wchar_t* version) {
    if (!state) return;
    state->version = version ? version : L"";
    if (std::count(state->version.begin(), state->version.end(), L'.') == 3 &&
        state->version.size() >= 2 && state->version.compare(state->version.size() - 2, 2, L".0") == 0) {
        state->version.resize(state->version.size() - 2);
    }
    repaint_background();
}

void style_button(HWND button, ButtonStyle style) {
    if (!IsWindow(button)) return;
    install_control(button, kButton, static_cast<DWORD_PTR>(style));
    auto flags = GetWindowLongPtrW(button, GWL_STYLE) | WS_CLIPSIBLINGS;
    if (style == ButtonStyle::Back) flags = (flags & ~BS_TYPEMASK) | BS_OWNERDRAW;
    if (flags != GetWindowLongPtrW(button, GWL_STYLE)) SetWindowLongPtrW(button, GWL_STYLE, flags);
}
void style_text(HWND text, TextStyle style) { install_control(text, kText, static_cast<DWORD_PTR>(style)); }
void style_progress(HWND progress) { install_control(progress, kProgress); }
void style_checkbox(HWND checkbox) { install_control(checkbox, kCheckbox); }

void style_dialog(HWND page) {
    if (!state || !IsWindow(page)) return;
    SetWindowLongPtrW(page, GWL_STYLE, GetWindowLongPtrW(page, GWL_STYLE) | WS_CLIPCHILDREN | WS_CLIPSIBLINGS);
    SetWindowSubclass(page, page_proc, kPage, 0);
    InvalidateRect(page, nullptr, FALSE);
}

void style_edit(HWND edit) {
    if (!state || !IsWindow(edit)) return;
    SetWindowTheme(edit, L"", L"");
    SetWindowSubclass(edit, edit_proc, kEdit, 0);
    SendMessageW(edit, WM_SETFONT, reinterpret_cast<WPARAM>(state->edit), TRUE);
    SetWindowPos(edit, nullptr, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
}

void layout_page(HWND page) {
    if (!state || state->layingOut || !IsWindow(page)) return;
    state->layingOut = true;
    state->page = page;
    style_dialog(page);
    pages::layout(state->root, page);
    hide_legacy_surfaces(state->root);
    position_chrome(state->root);
    state->layingOut = false;
    RedrawWindow(state->root, nullptr, nullptr, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

}  // namespace skin

extern "C" void __cdecl Attach(HWND parent, int stringSize, wchar_t*, NsisStack** stack, void*) {
    const auto background = pop_argument(stack, stringSize);
    const auto icon = pop_argument(stack, stringSize);
    const auto version = pop_argument(stack, stringSize);
    if (state || !IsWindow(parent)) return;
    HIGHCONTRASTW contrast{sizeof(contrast)};
    if (SystemParametersInfoW(SPI_GETHIGHCONTRAST, sizeof(contrast), &contrast, 0) &&
        (contrast.dwFlags & HCF_HIGHCONTRASTON)) return;

    auto startup = std::make_unique<SkinState>();
    GdiplusStartupInput input;
    if (GdiplusStartup(&startup->gdiplus, &input, nullptr) != Ok) return;
    startup->root = parent;
    startup->image = load_bitmap(background);
    startup->icon = load_bitmap(icon);
    startup->editBrush = CreateSolidBrush(kField);
    startup->dpi = static_cast<int>(GetDpiForWindow(parent));
    if (!startup->dpi) startup->dpi = 96;
    if (!SetWindowSubclass(parent, root_proc, kRoot, 0)) return;
    state = startup.release();
    create_fonts();
    skin::set_version(version.c_str());

    SetWindowLongPtrW(parent, GWL_STYLE, (GetWindowLongPtrW(parent, GWL_STYLE) & ~kNativeFrame) | WS_CLIPCHILDREN);
    SetWindowLongPtrW(parent, GWL_EXSTYLE, GetWindowLongPtrW(parent, GWL_EXSTYLE) & ~kNativeEdges);
    const auto caption = window_text(parent);
    state->chinese = std::any_of(caption.begin(), caption.end(), [](wchar_t ch) {
        return ch >= L'\u4E00' && ch <= L'\u9FFF';
    });
    if (const auto back = GetDlgItem(parent, kNativeBackId)) {
        skin::style_button(back, skin::ButtonStyle::Back);
        SetWindowTextW(back, state->chinese ? L"上一步" : L"Back");
    }
    state->titleBar = CreateWindowExW(0, WC_STATICW, L"", WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                                     0, 0, 0, 0, parent, nullptr, GetModuleHandleW(nullptr), nullptr);
    install_control(state->titleBar, kChrome);
    state->close = CreateWindowExW(0, WC_BUTTONW, state->chinese ? L"\u5173\u95ED" : L"Close",
                                  WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON, 0, 0, 0, 0, parent,
                                  reinterpret_cast<HMENU>(kCloseId), GetModuleHandleW(nullptr), nullptr);
    skin::style_button(state->close, skin::ButtonStyle::Close);
    hide_legacy_surfaces(parent);

    RECT current{}, work{};
    GetWindowRect(parent, &current);
    MONITORINFO monitor{sizeof(monitor)};
    if (GetMonitorInfoW(MonitorFromWindow(parent, MONITOR_DEFAULTTONEAREST), &monitor)) work = monitor.rcWork;
    else SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    const int left = std::clamp(static_cast<int>((current.left + current.right - px(kWidth)) / 2),
                                static_cast<int>(work.left), std::max(static_cast<int>(work.left), static_cast<int>(work.right) - px(kWidth)));
    const int top = std::clamp(static_cast<int>((current.top + current.bottom - px(kHeight)) / 2),
                               static_cast<int>(work.top), std::max(static_cast<int>(work.top), static_cast<int>(work.bottom) - px(kHeight)));
    SetWindowPos(parent, nullptr, left, top, px(kWidth), px(kHeight), SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    update_shape(parent);
    SetTimer(parent, kPageTimer, 120, nullptr);
    PostMessageW(parent, kLayoutMessage, 0, 0);
}
