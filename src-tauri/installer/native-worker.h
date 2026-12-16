#pragma once

#include <windows.h>
#include <shlobj.h>

#include <string>
#include <vector>

namespace setup {

constexpr wchar_t product[] = L"miside-wallpaper-engine";
constexpr wchar_t appFile[] = L"miside-wallpaper-engine.exe";
constexpr wchar_t uninstallFile[] = L"MiSideUninstall.exe";
constexpr DWORD canceled = ERROR_CANCELLED;

enum class Stage : int { preparing = 10, webviewPreparing = 20, webviewInstalling = 30,
                         installing = 40, uninstalling = 50, succeeded = 90 };

struct Options {
    bool silent = false;
    bool passive = false;
    bool update = false;
    bool noShortcuts = false;
    bool run = false;
    bool deleteData = false;
    DWORD relayParent = 0;
    std::wstring forwarded;
    std::wstring directory;
};

struct Installation {
    std::wstring directory;
    std::wstring version;
    bool installed = false;
    bool legacyMsi = false;
};

Options parseOptions();
Installation previousInstallation();
std::wstring knownFolder(REFKNOWNFOLDERID folder);
std::wstring modulePath();
std::wstring join(const std::wstring& directory, const std::wstring& name);
std::wstring parentOf(const std::wstring& path);
bool canonicalDirectory(std::wstring& path);
DWORD relayUninstaller(const Options& options);
void cleanUninstallRelay();
DWORD desktopShortcut(const std::wstring& directory);
DWORD launchApplication(const std::wstring& directory);
bool createMarker(const std::wstring& path, DWORD& error);

class Worker {
public:
    Worker() = default;
    Worker(const Worker&) = delete;
    Worker& operator=(const Worker&) = delete;
    ~Worker();

    DWORD start(const Options& options, const std::wstring& directory, bool visible, bool deleteData);
    bool finished(DWORD& result) const;
    bool requestCancel(DWORD& error) const;
    std::vector<Stage> stages() const;

private:
    std::wstring folder;
    HANDLE process = nullptr;
    bool ownsFolder = false;
};

} // namespace setup
