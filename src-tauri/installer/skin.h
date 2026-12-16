#pragma once

#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

namespace skin {

struct Metrics {
    int dpi;
    int px(int logical) const { return MulDiv(logical, dpi, 96); }
};

enum class ButtonStyle { Primary, Secondary, Ghost, Close, Back, Next, Details };
enum class TextStyle { Heading, Body, Muted, Strong };

HWND window();
Metrics metrics();
void set_welcome(bool welcome);
void set_success(bool success);
void set_version(const wchar_t* version);
void style_button(HWND button, ButtonStyle style);
void style_text(HWND text, TextStyle style);
void style_dialog(HWND page);
void style_edit(HWND edit);
void style_progress(HWND progress);
void style_checkbox(HWND checkbox);
void layout_page(HWND page);

}  // namespace skin

namespace pages {
void layout(HWND parent, HWND page);
void refresh(HWND parent, HWND page);
bool footer_command(HWND parent, HWND page, WPARAM command, LPARAM control);
}
