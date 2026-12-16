#include "skin.h"

#include <commctrl.h>
#include <cwchar>
#include <string>
#include <vector>

namespace {

// NSIS exehead resource IDs and the documented Modern UI outer controls.
constexpr int kBack = 3;
constexpr int kUninstallDirectory = 1000;
constexpr int kBrowse = 1001;
constexpr int kProgress = 1004;
constexpr int kIntro = 1006;
constexpr int kDetailsList = 1016;
constexpr int kInstallDirectory = 1019;
constexpr int kDirectoryGroup = 1020;
constexpr int kSpaceRequired = 1023;
constexpr int kSpaceAvailable = 1024;
constexpr int kDetailsButton = 1027;
constexpr int kUninstallFrom = 1029;
constexpr int kPageIcon = 1031;
constexpr int kCustomImage = 1200;
constexpr int kCustomTitle = 1201;
constexpr int kCustomText = 1202;
// Our child controls are scoped to the current page and destroyed with it.
constexpr int kHeading = 3100;
constexpr int kFieldLabel = 3101;
constexpr int kFooterNote = 3102;
constexpr int kPercentage = 3103;
constexpr int kFooterDetails = 3104;
constexpr int kPageTop = 47;
constexpr int kPageBottom = 300;

std::wstring text(HWND control) {
    const int length = GetWindowTextLengthW(control);
    std::wstring value(length + 1, L'\0');
    value.resize(GetWindowTextW(control, value.data(), length + 1));
    return value;
}

bool has_class(HWND control, const wchar_t* expected) {
    wchar_t name[64]{};
    return GetClassNameW(control, name, 64) && _wcsicmp(name, expected) == 0;
}

bool chinese(HWND parent) {
    for (const auto ch : text(parent)) {
        if (ch >= L'\x4e00' && ch <= L'\x9fff') return true;
    }
    return false;
}

const wchar_t* local(HWND parent, const wchar_t* zh, const wchar_t* en) {
    return chinese(parent) ? zh : en;
}

void write(HWND control, const wchar_t* value) {
    if (control && text(control) != value) SetWindowTextW(control, value);
}

void place(HWND control, int x, int y, int width, int height) {
    if (!control) return;
    const auto m = skin::metrics();
    SetWindowPos(control, nullptr, m.px(x), m.px(y), m.px(width), m.px(height),
                 SWP_NOZORDER | SWP_NOACTIVATE);
}

void place_child(HWND control, int x, int y, int width, int height) {
    place(control, x, y - kPageTop, width, height);
}

void hide(HWND control) {
    if (control) ShowWindow(control, SW_HIDE);
}

void hide(HWND page, int id) {
    hide(GetDlgItem(page, id));
}

void hide_native_chrome(HWND parent) {
    // Modern UI still toggles these decorations as pages open and close.
    for (const auto id : {1028, 1034, 1035, 1036, 1037, 1038, 1039, 1045, 1046, 1256}) {
        const auto control = GetDlgItem(parent, id);
        if (IsWindowVisible(control)) hide(control);
    }
}

void label(HWND control, skin::TextStyle style, int x, int y, int width, int height) {
    if (!control) return;
    skin::style_text(control, style);
    place_child(control, x, y, width, height);
}

HWND make_label(HWND page, int id, const wchar_t* value, skin::TextStyle style,
                int x, int y, int width, int height) {
    HWND control = GetDlgItem(page, id);
    if (!control) {
        control = CreateWindowExW(0, L"STATIC", value, WS_CHILD | WS_VISIBLE | SS_NOPREFIX,
                                  0, 0, 0, 0, page, reinterpret_cast<HMENU>(static_cast<INT_PTR>(id)),
                                  nullptr, nullptr);
    }
    write(control, value);
    label(control, style, x, y, width, height);
    return control;
}

bool bitmap_control(HWND control) {
    return has_class(control, L"Static") && (GetWindowLongPtrW(control, GWL_STYLE) & SS_TYPEMASK) == SS_BITMAP;
}

std::vector<HWND> choices(HWND page) {
    std::vector<HWND> result;
    for (auto child = GetWindow(page, GW_CHILD); child; child = GetWindow(child, GW_HWNDNEXT)) {
        if (!has_class(child, L"Button") || !(GetWindowLongPtrW(child, GWL_STYLE) & WS_VISIBLE)) continue;
        const auto type = GetWindowLongPtrW(child, GWL_STYLE) & BS_TYPEMASK;
        if (type == BS_CHECKBOX || type == BS_AUTOCHECKBOX || type == BS_RADIOBUTTON || type == BS_AUTORADIOBUTTON) {
            result.push_back(child);
        }
    }
    return result;
}

void place_choices(const std::vector<HWND>& controls, int y) {
    for (auto button : controls) {
        skin::style_checkbox(button);
        place_child(button, 45, y, 490, 25);
        y += 30;
    }
}

void navigation(HWND parent, const wchar_t* action, skin::ButtonStyle primary, bool footer_cancel) {
    const auto next = GetDlgItem(parent, IDOK);
    const auto cancel = GetDlgItem(parent, IDCANCEL);
    const auto back = GetDlgItem(parent, kBack);
    if (action && next) write(next, action);
    skin::style_button(next, primary);
    place(next, 469, 314, 87, 37);
    skin::style_button(cancel, skin::ButtonStyle::Secondary);
    write(cancel, local(parent, L"取消", L"Cancel"));
    place(cancel, 382, 314, 78, 37);
    if (!footer_cancel) hide(cancel);
    skin::style_button(back, skin::ButtonStyle::Back);
    write(back, local(parent, L"上一步", L"Back"));
    place(back, 22, 314, 90, 37);
}

void welcome(HWND parent, HWND page) {
    skin::set_welcome(true);
    hide(page, kCustomImage);
    label(GetDlgItem(page, kCustomTitle), skin::TextStyle::Heading, 45, 202, 492, 30);
    label(GetDlgItem(page, kCustomText), skin::TextStyle::Strong, 45, 237, 492, 29);
    navigation(parent, local(parent, L"下一步", L"Next"), skin::ButtonStyle::Next, true);
}

void finish(HWND parent, HWND page, const std::vector<HWND>& buttons) {
    skin::set_success(true);
    hide(page, kCustomImage);
    label(GetDlgItem(page, kCustomTitle), skin::TextStyle::Heading, 89, 91, 446, 33);
    label(GetDlgItem(page, kCustomText), skin::TextStyle::Body, 45, 134, 490, 24);
    place_choices(buttons, 166);
    navigation(parent, local(parent, L"完成", L"Finish"), skin::ButtonStyle::Primary, false);
}

void directory(HWND parent, HWND page) {
    make_label(page, kHeading, local(parent, L"选择安装位置", L"Choose an install location"),
               skin::TextStyle::Heading, 45, 92, 490, 30);
    const auto intro = GetDlgItem(page, kIntro);
    write(intro, local(parent, L"使用默认位置，或选择另一个文件夹。", L"Use the default location or choose another folder."));
    label(intro, skin::TextStyle::Body, 45, 126, 490, 24);
    make_label(page, kFieldLabel, local(parent, L"安装目录", L"Install folder"),
               skin::TextStyle::Body, 45, 162, 490, 24);
    hide(page, kDirectoryGroup);
    const auto install_dir = GetDlgItem(page, kInstallDirectory);
    skin::style_edit(install_dir);
    place_child(install_dir, 45, 194, 413, 39);
    const auto browse = GetDlgItem(page, kBrowse);
    write(browse, local(parent, L"浏览…", L"Browse…"));
    skin::style_button(browse, skin::ButtonStyle::Secondary);
    place_child(browse, 466, 194, 69, 39);
    make_label(page, kFooterNote, local(parent, L"仅为当前 Windows 用户安装", L"Install for the current Windows user"),
               skin::TextStyle::Muted, 45, 241, 490, 19);
    label(GetDlgItem(page, kSpaceRequired), skin::TextStyle::Muted, 45, 259, 220, 17);
    label(GetDlgItem(page, kSpaceAvailable), skin::TextStyle::Muted, 268, 259, 267, 17);
    navigation(parent, local(parent, L"安装", L"Install"), skin::ButtonStyle::Primary, true);
}

void maintenance(HWND parent, HWND page, const std::vector<HWND>& buttons) {
    make_label(page, kHeading, local(parent, L"管理现有安装", L"Manage your installation"),
               skin::TextStyle::Heading, 45, 92, 490, 30);
    const auto description = GetDlgItem(page, kCustomImage);
    label(description, skin::TextStyle::Body, 45, 129, 490, 61);
    place_choices(buttons, 196);
    navigation(parent, local(parent, L"下一步", L"Next"), skin::ButtonStyle::Next, true);
}

void removal(HWND parent, HWND page, const std::vector<HWND>& buttons) {
    make_label(page, kHeading, local(parent, L"卸载 MiSide Wallpaper", L"Uninstall MiSide Wallpaper"),
               skin::TextStyle::Heading, 45, 92, 490, 30);
    label(GetDlgItem(page, kIntro), skin::TextStyle::Body, 45, 128, 490, 43);
    label(GetDlgItem(page, kUninstallFrom), skin::TextStyle::Body, 45, 172, 490, 21);
    const auto location = GetDlgItem(page, kUninstallDirectory);
    skin::style_edit(location);
    place_child(location, 45, 194, 490, 39);
    place_choices(buttons, 241);
    navigation(parent, local(parent, L"卸载", L"Uninstall"), skin::ButtonStyle::Primary, true);
}

bool removing(HWND parent) {
    const auto title = text(parent);
    return title.find(L"卸载") != std::wstring::npos || title.find(L"Uninstall") != std::wstring::npos;
}

void progress(HWND parent, HWND page, HWND bar) {
    const auto heading = removing(parent)
        ? local(parent, L"正在卸载 MiSide Wallpaper", L"Uninstalling MiSide Wallpaper")
        : local(parent, L"正在安装 MiSide Wallpaper", L"Installing MiSide Wallpaper");
    make_label(page, kHeading, heading, skin::TextStyle::Heading, 45, 98, 490, 31);
    make_label(page, kPercentage, L"", skin::TextStyle::Strong, 493, 157, 43, 22);
    label(GetDlgItem(page, kIntro), skin::TextStyle::Body, 45, 157, 441, 23);
    skin::style_progress(bar);
    place_child(bar, 45, 186, 490, 9);
    // NSIS keeps control of the original details button and its visibility.
    // The footer has its own button so the page HWND never covers navigation.
    const auto details = GetDlgItem(page, kDetailsButton);
    place(details, 0, 0, 0, 0);
    if (details) {
        auto footer = GetDlgItem(parent, kFooterDetails);
        if (!footer) {
            footer = CreateWindowExW(0, WC_BUTTONW, local(parent, L"查看安装详情", L"View details"),
                                     WS_CHILD | WS_TABSTOP | BS_PUSHBUTTON, 0, 0, 0, 0, parent,
                                     reinterpret_cast<HMENU>(static_cast<INT_PTR>(kFooterDetails)),
                                     nullptr, nullptr);
        }
        skin::style_button(footer, skin::ButtonStyle::Details);
        place(footer, 22, 314, 143, 37);
    }
    const auto list = GetDlgItem(page, kDetailsList);
    ListView_SetBkColor(list, RGB(18, 22, 32));
    ListView_SetTextBkColor(list, RGB(18, 22, 32));
    ListView_SetTextColor(list, RGB(171, 179, 197));
    place_child(list, 45, 206, 490, 65);
    // Let NSIS choose the primary action once the section succeeds or fails.
    navigation(parent, nullptr, skin::ButtonStyle::Primary, true);
}

}  // namespace

namespace pages {

void layout(HWND parent, HWND page) {
    const auto m = skin::metrics();
    hide_native_chrome(parent);
    // Keep the page's paint region disjoint from the title bar and footer.
    hide(parent, kFooterDetails);
    SetWindowPos(page, HWND_BOTTOM, 0, m.px(kPageTop), m.px(580), m.px(kPageBottom) - m.px(kPageTop), SWP_NOACTIVATE);
    skin::style_dialog(page);
    skin::set_welcome(false);
    skin::set_success(false);
    hide(page, kPageIcon);

    const auto options = choices(page);
    if (auto bar = GetDlgItem(page, kProgress); has_class(bar, PROGRESS_CLASSW)) {
        progress(parent, page, bar);
    } else if (has_class(GetDlgItem(page, kInstallDirectory), L"Edit")) {
        directory(parent, page);
    } else if (has_class(GetDlgItem(page, kUninstallDirectory), L"Edit")) {
        removal(parent, page, options);
    } else if (bitmap_control(GetDlgItem(page, kCustomImage))) {
        if (options.empty()) welcome(parent, page);
        else finish(parent, page, options);
    } else if (has_class(GetDlgItem(page, kCustomImage), L"Static") && !options.empty()) {
        maintenance(parent, page, options);
    }
    refresh(parent, page);
}

void refresh(HWND parent, HWND page) {
    hide_native_chrome(parent);
    auto bar = GetDlgItem(page, kProgress);
    auto percent_label = GetDlgItem(page, kPercentage);
    if (!percent_label || !has_class(bar, PROGRESS_CLASSW)) return;
    PBRANGE range{};
    SendMessageW(bar, PBM_GETRANGE, TRUE, reinterpret_cast<LPARAM>(&range));
    const auto pos = static_cast<int>(SendMessageW(bar, PBM_GETPOS, 0, 0));
    if (range.iHigh > range.iLow) {
        const auto percent = MulDiv(pos - range.iLow, 100, range.iHigh - range.iLow);
        write(percent_label, (std::to_wstring(percent) + L"%").c_str());
    }

    const auto next = GetDlgItem(parent, IDOK);
    const auto cancel = GetDlgItem(parent, IDCANCEL);
    for (auto control : {next, cancel}) {
        if (control && IsWindowEnabled(control) != IsWindowVisible(control)) {
            ShowWindow(control, IsWindowEnabled(control) ? SW_SHOWNA : SW_HIDE);
        }
    }

    const auto footer = GetDlgItem(parent, kFooterDetails);
    const auto details = GetDlgItem(page, kDetailsButton);
    if (footer) {
        const bool show = details && IsWindowVisible(details) && IsWindowEnabled(details);
        if (show != (IsWindowVisible(footer) != FALSE)) ShowWindow(footer, show ? SW_SHOWNA : SW_HIDE);
    }
}

bool footer_command(HWND parent, HWND page, WPARAM command, LPARAM control) {
    if (LOWORD(command) != kFooterDetails || HIWORD(command) != BN_CLICKED ||
        reinterpret_cast<HWND>(control) != GetDlgItem(parent, kFooterDetails)) return false;
    if (!IsWindow(page)) return true;

    const auto button = GetDlgItem(page, kDetailsButton);
    if (button && IsWindowVisible(button) && IsWindowEnabled(button)) {
        SendMessageW(page, WM_COMMAND, MAKEWPARAM(kDetailsButton, BN_CLICKED), reinterpret_cast<LPARAM>(button));
        if (IsWindow(page)) refresh(parent, page);
    }
    return true;
}

}  // namespace pages
