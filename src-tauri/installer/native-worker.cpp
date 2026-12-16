#include "native-worker.h"

#include <knownfolders.h>
#include <objbase.h>
#include <sddl.h>
#include <shellapi.h>
#include <shlobj.h>
#include <shobjidl.h>
#include <propkey.h>
#include <propsys.h>

#include <cwchar>
#include <cwctype>
#include <memory>
#include <string_view>

namespace setup {
namespace {

constexpr wchar_t appKey[] = L"Software\\toumingqaq\\miside-wallpaper-engine";
constexpr wchar_t uninstallRoot[] = L"Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
constexpr wchar_t workerFile[] = L"MiSideWorker.exe";
constexpr wchar_t legacyUninstaller[] = L"uninstall.exe";

struct HandleCloser { void operator()(void* h) const { CloseHandle(h); } };
struct LocalCloser { void operator()(void* p) const { LocalFree(p); } };
using Handle = std::unique_ptr<void, HandleCloser>;
using LocalMemory = std::unique_ptr<void, LocalCloser>;

bool equal(std::wstring_view a, std::wstring_view b) {
    return a.size() == b.size() && _wcsnicmp(a.data(), b.data(), a.size()) == 0;
}

std::wstring registryString(HKEY root, const std::wstring& key, const wchar_t* name,
                            DWORD view = RRF_SUBKEY_WOW6432KEY) {
    wchar_t value[32768];
    DWORD bytes = sizeof(value);
    if (RegGetValueW(root, key.c_str(), name, RRF_RT_REG_SZ | view,
                     nullptr, value, &bytes) != ERROR_SUCCESS) return {};
    std::wstring result(value);
    if (result.size() >= 2 && result.front() == L'"' && result.back() == L'"') {
        return result.substr(1, result.size() - 2);
    }
    return result;
}

bool hasLegacyMsi() {
    const auto key = std::wstring(uninstallRoot);
    for (const DWORD view : {KEY_WOW64_32KEY, KEY_WOW64_64KEY}) {
        HKEY raw = nullptr;
        if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, key.c_str(), 0, KEY_READ | view, &raw) != ERROR_SUCCESS) continue;
        bool found = false;
        for (DWORD index = 0;; ++index) {
            wchar_t subkey[256];
            DWORD length = ARRAYSIZE(subkey);
            const auto status = RegEnumKeyExW(raw, index, subkey, &length, nullptr, nullptr, nullptr, nullptr);
            if (status != ERROR_SUCCESS) break;
            const auto path = join(key, subkey);
            const auto flag = view == KEY_WOW64_32KEY ? RRF_SUBKEY_WOW6432KEY : RRF_SUBKEY_WOW6464KEY;
            if (!equal(registryString(HKEY_LOCAL_MACHINE, path, L"DisplayName", flag), product) ||
                !equal(registryString(HKEY_LOCAL_MACHINE, path, L"Publisher", flag), L"toumingqaq")) continue;
            const auto command = registryString(HKEY_LOCAL_MACHINE, path, L"UninstallString", flag);
            found = command.size() >= 7 && equal(std::wstring_view(command).substr(0, 7), L"msiexec");
            if (found) break;
        }
        RegCloseKey(raw);
        if (found) return true;
    }
    return false;
}

// Identify switch boundaries without rebuilding Windows quoting. /D and _?=
// are NSIS exceptions: the entire raw tail is the path, including spaces.
std::wstring_view nextToken(std::wstring_view& raw) {
    const auto first = raw.find_first_not_of(L" \t");
    if (first == std::wstring_view::npos) { raw = {}; return {}; }
    raw.remove_prefix(first);
    bool quoted = false;
    size_t backslashes = 0;
    size_t end = 0;
    for (; end < raw.size(); ++end) {
        const wchar_t ch = raw[end];
        if (ch == L'"' && backslashes % 2 == 0) quoted = !quoted;
        if (!quoted && (ch == L' ' || ch == L'\t')) break;
        backslashes = ch == L'\\' ? backslashes + 1 : 0;
    }
    const auto token = raw.substr(0, end);
    raw.remove_prefix(end);
    return token;
}

DWORD privateDirectory(std::wstring& result) {
    wchar_t temp[MAX_PATH + 1];
    const DWORD length = GetTempPathW(ARRAYSIZE(temp), temp);
    if (!length) return GetLastError();
    if (length >= ARRAYSIZE(temp)) return ERROR_FILENAME_EXCED_RANGE;

    HANDLE rawToken = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &rawToken)) return GetLastError();
    Handle token(rawToken);
    DWORD bytes = 0;
    GetTokenInformation(token.get(), TokenUser, nullptr, 0, &bytes);
    if (!bytes) return GetLastError();
    std::vector<BYTE> user(bytes);
    if (!GetTokenInformation(token.get(), TokenUser, user.data(), bytes, &bytes)) return GetLastError();
    wchar_t* rawSid = nullptr;
    if (!ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER*>(user.data())->User.Sid, &rawSid)) return GetLastError();
    LocalMemory sid(rawSid);
    const std::wstring acl = std::wstring(L"D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;") + rawSid + L")";
    PSECURITY_DESCRIPTOR rawSecurity = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(acl.c_str(), SDDL_REVISION_1, &rawSecurity, nullptr)) {
        return GetLastError();
    }
    LocalMemory descriptor(rawSecurity);
    SECURITY_ATTRIBUTES attributes{sizeof(attributes), descriptor.get(), FALSE};

    GUID id{};
    if (FAILED(CoCreateGuid(&id))) return ERROR_GEN_FAILURE;
    wchar_t guid[40];
    StringFromGUID2(id, guid, ARRAYSIZE(guid));
    const auto folder = join(temp, std::wstring(L"MiSideSetup-") + guid);
    if (!CreateDirectoryW(folder.c_str(), &attributes)) return GetLastError();
    result = folder;
    return ERROR_SUCCESS;
}

DWORD startProcess(const std::wstring& file, const std::wstring& arguments, HANDLE& process,
                   const std::wstring& workingDirectory = {}) {
    std::wstring command = L"\"" + file + L"\" " + arguments;
    STARTUPINFOW startup{sizeof(startup)};
    startup.dwFlags = STARTF_USESHOWWINDOW;
    startup.wShowWindow = SW_HIDE;
    PROCESS_INFORMATION info{};
    const auto directory = workingDirectory.empty() ? parentOf(file) : workingDirectory;
    if (!CreateProcessW(file.c_str(), command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
                        nullptr, directory.c_str(), &startup, &info)) return GetLastError();
    CloseHandle(info.hThread);
    process = info.hProcess;
    return ERROR_SUCCESS;
}

DWORD extractWorker(const std::wstring& path) {
    const auto resource = FindResourceW(nullptr, MAKEINTRESOURCEW(103), RT_RCDATA);
    if (!resource) return GetLastError();
    const DWORD size = SizeofResource(nullptr, resource);
    const auto data = LockResource(LoadResource(nullptr, resource));
    if (!data || !size) return ERROR_RESOURCE_DATA_NOT_FOUND;
    Handle file(CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr));
    if (file.get() == INVALID_HANDLE_VALUE) { file.release(); return GetLastError(); }
    DWORD written = 0;
    if (!WriteFile(file.get(), data, size, &written, nullptr)) return GetLastError();
    return written == size ? ERROR_SUCCESS : ERROR_WRITE_FAULT;
}

void removeWorkerFiles(const std::wstring& folder) {
    for (const auto* name : {workerFile, legacyUninstaller, L"progress.txt", L"gate", L"cancel"}) {
        DeleteFileW(join(folder, name).c_str());
    }
}

} // namespace

std::wstring join(const std::wstring& directory, const std::wstring& name) {
    return directory + (!directory.empty() && directory.back() == L'\\' ? L"" : L"\\") + name;
}

std::wstring parentOf(const std::wstring& path) {
    const auto slash = path.find_last_of(L"\\/");
    if (slash == std::wstring::npos) return {};
    return path.substr(0, slash == 2 && path[1] == L':' ? 3 : slash);
}

std::wstring modulePath() {
    std::wstring path(32768, L'\0');
    const DWORD length = GetModuleFileNameW(nullptr, path.data(), static_cast<DWORD>(path.size()));
    path.resize(length < path.size() ? length : 0);
    return path;
}

std::wstring knownFolder(REFKNOWNFOLDERID folder) {
    wchar_t* value = nullptr;
    if (FAILED(SHGetKnownFolderPath(folder, KF_FLAG_DONT_VERIFY, nullptr, &value))) return {};
    std::wstring result(value);
    CoTaskMemFree(value);
    return result;
}

Options parseOptions() {
    Options options;
    std::wstring_view raw(GetCommandLineW());
    nextToken(raw);
    while (!raw.empty()) {
        auto token = nextToken(raw);
        if (token.empty()) break;
        const bool installPath = token.size() >= 3 && equal(token.substr(0, 3), L"/D=");
        const bool uninstallPath = token.size() >= 3 && token.substr(0, 3) == L"_?=";
        if (installPath || uninstallPath) {
            options.directory = std::wstring(token.substr(3)) + std::wstring(raw);
            if (options.directory.size() >= 2 && options.directory.front() == L'"' && options.directory.back() == L'"') {
                options.directory = options.directory.substr(1, options.directory.size() - 2);
            }
            break;
        }
        if (equal(token, L"/S")) { options.silent = true; continue; }
        if (equal(token, L"/P")) { options.passive = true; continue; }
        if (equal(token, L"/UPDATE")) { options.update = true; continue; }
        if (equal(token, L"/NS")) { options.noShortcuts = true; continue; }
        if (equal(token, L"/R")) { options.run = true; continue; }
        if (equal(token, L"/MISIDEDELETE")) { options.deleteData = true; continue; }
        if (token.starts_with(L"/MISIDE-RELAY=")) {
            options.relayParent = wcstoul(std::wstring(token.substr(14)).c_str(), nullptr, 10);
            continue;
        }
        // Preserve Tauri's quoted /ARGS value. Internal worker flags are never forwarded.
        if (equal(token, L"/ARGS")) {
            options.forwarded.append(L" /ARGS ");
            options.forwarded.append(nextToken(raw));
        } else if (token.size() >= 6 && equal(token.substr(0, 6), L"/ARGS=")) {
            options.forwarded.append(L" /ARGS ");
            options.forwarded.append(token.substr(6));
        }
    }
    return options;
}

Installation previousInstallation() {
    const auto key = join(uninstallRoot, product);
    Installation info;
    info.version = registryString(HKEY_CURRENT_USER, key, L"DisplayVersion");
    info.directory = registryString(HKEY_CURRENT_USER, appKey, nullptr);
    if (info.directory.empty()) info.directory = registryString(HKEY_CURRENT_USER, key, L"InstallLocation");
    const auto uninstaller = registryString(HKEY_CURRENT_USER, key, L"UninstallString");
    if (info.directory.empty() && !uninstaller.empty()) info.directory = parentOf(uninstaller);
    info.installed = !uninstaller.empty() || !info.version.empty() ||
        (!info.directory.empty() && GetFileAttributesW(join(info.directory, appFile).c_str()) != INVALID_FILE_ATTRIBUTES);
    info.legacyMsi = hasLegacyMsi();
    if (info.directory.empty()) {
        const auto local = knownFolder(FOLDERID_LocalAppData);
        if (!local.empty()) info.directory = join(local, product);
    }
    return info;
}

bool canonicalDirectory(std::wstring& path) {
    if (path.size() < 4 || path.size() > 240 || path.find_first_of(L"\"<>|?*\r\n\t") != std::wstring::npos) return false;
    const bool drive = iswalpha(path[0]) && path[1] == L':' && (path[2] == L'\\' || path[2] == L'/');
    const bool unc = path.starts_with(L"\\\\") && !path.starts_with(L"\\\\.\\");
    if ((!drive && !unc) || path.find(L':', drive ? 2 : 0) != std::wstring::npos) return false;
    wchar_t full[MAX_PATH];
    const DWORD length = GetFullPathNameW(path.c_str(), ARRAYSIZE(full), full, nullptr);
    if (!length || length >= ARRAYSIZE(full)) return false;
    std::wstring canonical(full, length);
    while (!canonical.empty() && canonical.back() == L'\\') canonical.pop_back();
    if (canonical.size() < 4 || (unc && (canonical.find(L'\\', 2) == std::wstring::npos ||
        canonical.find(L'\\', canonical.find(L'\\', 2) + 1) == std::wstring::npos))) return false;
    const DWORD attributes = GetFileAttributesW(canonical.c_str());
    if (attributes != INVALID_FILE_ATTRIBUTES && !(attributes & FILE_ATTRIBUTE_DIRECTORY)) return false;
    path = std::move(canonical);
    return true;
}

DWORD relayUninstaller(const Options& options) {
    std::wstring folder;
    const DWORD created = privateDirectory(folder);
    if (created != ERROR_SUCCESS) return created;
    const auto self = modulePath();
    const auto installed = parentOf(self);
    const auto relay = join(folder, uninstallFile);
    const auto worker = join(folder, legacyUninstaller);
    DWORD error = ERROR_SUCCESS;
    if (!CopyFileW(self.c_str(), relay.c_str(), TRUE) ||
        !CopyFileW(join(installed, legacyUninstaller).c_str(), worker.c_str(), TRUE)) {
        error = GetLastError();
    } else {
        const auto flags = std::wstring(options.silent ? L" /S" : L"") + (options.passive ? L" /P" : L"") +
            (options.update ? L" /UPDATE" : L"") + (options.deleteData ? L" /MISIDEDELETE" : L"");
        HANDLE child = nullptr;
        error = startProcess(relay, L"/MISIDE-RELAY=" + std::to_wstring(GetCurrentProcessId()) + flags + L" _?=" + installed, child);
        if (!error) CloseHandle(child);
    }
    if (error) {
        removeWorkerFiles(folder);
        DeleteFileW(relay.c_str());
        RemoveDirectoryW(folder.c_str());
    }
    return error;
}

void cleanUninstallRelay() {
    const auto folder = parentOf(modulePath());
    const auto name = folder.substr(parentOf(folder).size() + 1);
    if (!name.starts_with(L"MiSideSetup-{") || !name.ends_with(L'}')) return;
    removeWorkerFiles(folder);

    // Windows keeps the running image mapped until this process exits.
    wchar_t system[MAX_PATH];
    const UINT length = GetSystemDirectoryW(system, ARRAYSIZE(system));
    if (!length || length >= ARRAYSIZE(system)) return;
    const auto file = join(system, L"WindowsPowerShell\\v1.0\\powershell.exe");
    const auto args = std::wstring(L"-NoLogo -NoProfile -NonInteractive -Command \"") +
        L"$folder = [Environment]::CurrentDirectory; [Environment]::CurrentDirectory = [IO.Path]::GetDirectoryName($folder); Wait-Process -Id " + std::to_wstring(GetCurrentProcessId()) +
        L" -Timeout 30 -ErrorAction SilentlyContinue; "
        L"[IO.File]::Delete([IO.Path]::Combine($folder, 'MiSideUninstall.exe')); [IO.Directory]::Delete($folder)\"";
    HANDLE child = nullptr;
    if (startProcess(file, args, child, folder) == ERROR_SUCCESS) CloseHandle(child);
}

DWORD desktopShortcut(const std::wstring& directory) {
    const auto desktop = knownFolder(FOLDERID_Desktop);
    if (desktop.empty()) return ERROR_PATH_NOT_FOUND;
    IShellLinkW* link = nullptr;
    HRESULT hr = CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&link));
    if (FAILED(hr)) return hr;
    hr = link->SetPath(join(directory, appFile).c_str());
    if (SUCCEEDED(hr)) hr = link->SetWorkingDirectory(directory.c_str());
    IPropertyStore* properties = nullptr;
    if (SUCCEEDED(hr) && SUCCEEDED(link->QueryInterface(IID_PPV_ARGS(&properties)))) {
        PROPVARIANT id{};
        id.vt = VT_LPWSTR;
        wchar_t appId[] = L"com.toumingqaq.miside-wallpaper-engine";
        id.pwszVal = appId;
        hr = properties->SetValue(PKEY_AppUserModel_ID, id);
        if (SUCCEEDED(hr)) hr = properties->Commit();
        properties->Release();
    }
    IPersistFile* file = nullptr;
    if (SUCCEEDED(hr)) hr = link->QueryInterface(IID_PPV_ARGS(&file));
    if (SUCCEEDED(hr)) {
        hr = file->Save(join(desktop, std::wstring(product) + L".lnk").c_str(), TRUE);
        file->Release();
    }
    link->Release();
    return SUCCEEDED(hr) ? ERROR_SUCCESS : hr;
}

DWORD launchApplication(const std::wstring& directory) {
    const auto file = join(directory, appFile);
    SHELLEXECUTEINFOW execute{sizeof(execute)};
    execute.fMask = SEE_MASK_FLAG_NO_UI;
    execute.lpFile = file.c_str();
    execute.lpDirectory = directory.c_str();
    execute.nShow = SW_SHOWNORMAL;
    return ShellExecuteExW(&execute) ? ERROR_SUCCESS : GetLastError();
}

bool createMarker(const std::wstring& path, DWORD& error) {
    HANDLE marker = CreateFileW(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ, nullptr, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (marker == INVALID_HANDLE_VALUE) { error = GetLastError(); return false; }
    CloseHandle(marker);
    error = ERROR_SUCCESS;
    return true;
}

Worker::~Worker() {
    if (process) CloseHandle(process);
    if (!ownsFolder || folder.empty()) return;
    removeWorkerFiles(folder);
    RemoveDirectoryW(folder.c_str());
}

DWORD Worker::start(const Options& options, const std::wstring& directory, bool visible, bool deleteData) {
    if (process) { CloseHandle(process); process = nullptr; }
    std::wstring args = L"/S";
    if (visible) args += L" /MISIDEUI";
    if (options.passive) args += L" /P";
    if (options.update) args += L" /UPDATE";
#ifdef MISIDE_UNINSTALL
    // The worker is adjacent to the relayed frontend. Keep it for a retry.
    folder = parentOf(modulePath());
    for (const auto* marker : {L"progress.txt", L"gate", L"cancel"}) DeleteFileW(join(folder, marker).c_str());
    if (deleteData && !options.update) args += L" /MISIDEDELETE";
    return startProcess(join(folder, legacyUninstaller), args + L" _?=" + directory, process);
#else
    (void)deleteData;
    if (!folder.empty()) removeWorkerFiles(folder);
    if (folder.empty()) {
        const DWORD error = privateDirectory(folder);
        if (error) return error;
        ownsFolder = true;
    }
    if (const DWORD error = extractWorker(join(folder, workerFile)); error) return error;
    if (options.noShortcuts) args += L" /NS";
    if (options.run) args += L" /R";
    args += options.forwarded;
    return startProcess(join(folder, workerFile), args + L" /D=" + directory, process);
#endif
}

bool Worker::finished(DWORD& result) const {
    if (!process || WaitForSingleObject(process, 0) != WAIT_OBJECT_0) return false;
    if (!GetExitCodeProcess(process, &result)) result = GetLastError();
    return true;
}

bool Worker::requestCancel(DWORD& error) const {
    if (folder.empty() || !createMarker(join(folder, L"gate"), error)) return false;
    // Gate ownership is the cancellation decision. The second file lets the
    // worker notice a request at an earlier checkpoint if it is still safe.
    DWORD ignored;
    createMarker(join(folder, L"cancel"), ignored);
    return true;
}

std::vector<Stage> Worker::stages() const {
    std::vector<Stage> result;
    if (folder.empty()) return result;
    HANDLE raw = CreateFileW(join(folder, L"progress.txt").c_str(), GENERIC_READ,
                             FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                             nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (raw == INVALID_HANDLE_VALUE) return result;
    Handle log(raw);
    char bytes[1024];
    DWORD count = 0;
    if (!ReadFile(log.get(), bytes, sizeof(bytes), &count, nullptr)) return result;
    const std::string_view lines(bytes, count);
    size_t begin = 0;
    while (begin < lines.size()) {
        const auto end = lines.find('\n', begin);
        if (end == std::string_view::npos) break;
        auto line = lines.substr(begin, end - begin);
        if (line.ends_with('\r')) line.remove_suffix(1);
        if (line.size() == 2 && line[0] >= '0' && line[0] <= '9' && line[1] == '0') {
            result.push_back(static_cast<Stage>((line[0] - '0') * 10));
        }
        begin = end + 1;
    }
    return result;
}

} // namespace setup
