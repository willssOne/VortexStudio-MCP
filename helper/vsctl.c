// Drives Vortex Studio's windows from inside the same Wine prefix. Input goes
// through Wine's own input queue, so the desktop's real pointer and keyboard
// focus stay where they are.
//
//   vsctl list
//   vsctl click  <studio|playtest> <x> <y> [left|right|middle]
//   vsctl drag   <studio|playtest> <x1> <y1> <x2> <y2> [left|right|middle]
//   vsctl look   <studio|playtest> <dx> <dy>       right drag by relative motion
//   vsctl scroll <studio|playtest> <x> <y> <notches>
//   vsctl key    <studio|playtest> <key[+key...]> [milliseconds held]
//   vsctl text   <studio|playtest> <string>
//   vsctl dialog <windows path>                    fills and confirms a file dialog
//
// Coordinates are client pixels, the same as in a screenshot of the window.
#include <windows.h>
#include <shellapi.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

static HWND target;
static int want_playtest;

static BOOL CALLBACK pick(HWND w, LPARAM list) {
    char title[256] = "";
    GetWindowTextA(w, title, sizeof title);
    if (!IsWindowVisible(w) || !strstr(title, "Vortex Studio")) return TRUE;
    if (list) {
        RECT r;
        GetClientRect(w, &r);
        printf("%s\t%ld\t%ld\n", title, r.right, r.bottom);
    } else if ((strstr(title, "Playtest") != NULL) == want_playtest) {
        target = w;
        return FALSE;
    }
    return TRUE;
}

// Wine stacks the editor and playtest on one virtual screen, so the target has
// to be on top there. The real desktop is not affected.
static void raise_target(void) {
    DWORD other = GetWindowThreadProcessId(GetForegroundWindow(), NULL);
    BOOL attached = other && AttachThreadInput(GetCurrentThreadId(), other, TRUE);
    SetWindowPos(target, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
    SetForegroundWindow(target);
    if (attached) AttachThreadInput(GetCurrentThreadId(), other, FALSE);
    Sleep(150);
}

static void release_target(void) {
    if (target) SetWindowPos(target, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

static void mouse(DWORD flags, LONG dx, LONG dy, DWORD data) {
    INPUT in = { .type = INPUT_MOUSE };
    in.mi.dx = dx;
    in.mi.dy = dy;
    in.mi.mouseData = data;
    in.mi.dwFlags = flags;
    SendInput(1, &in, sizeof in);
}

static void move_to(POINT p) {
    int left = GetSystemMetrics(SM_XVIRTUALSCREEN), top = GetSystemMetrics(SM_YVIRTUALSCREEN);
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
          MulDiv(p.x - left, 65535, GetSystemMetrics(SM_CXVIRTUALSCREEN) - 1),
          MulDiv(p.y - top, 65535, GetSystemMetrics(SM_CYVIRTUALSCREEN) - 1), 0);
}

// moves Wine's pointer to a client position of the target, if nothing covers it
static int point_at(int x, int y) {
    POINT p = { x, y };
    RECT r;
    GetClientRect(target, &r);
    if (x < 0 || y < 0 || x >= r.right || y >= r.bottom) {
        fprintf(stderr, "%d,%d is outside the %ldx%ld window\n", x, y, r.right, r.bottom);
        return 0;
    }
    ClientToScreen(target, &p);
    HWND hit = GetAncestor(WindowFromPoint(p), GA_ROOT);
    if (hit != target) {
        char title[128] = "";
        GetWindowTextA(hit, title, sizeof title);
        fprintf(stderr, "another window (\"%s\") covers %d,%d\n", title, x, y);
        return 0;
    }
    // twice with a pause: egui needs a hover frame before a press counts
    move_to(p);
    Sleep(150);
    move_to(p);
    return 1;
}

static void button(const wchar_t *name, int up) {
    DWORD flag = !wcscmp(name, L"right")    ? (up ? MOUSEEVENTF_RIGHTUP : MOUSEEVENTF_RIGHTDOWN)
                 : !wcscmp(name, L"middle") ? (up ? MOUSEEVENTF_MIDDLEUP : MOUSEEVENTF_MIDDLEDOWN)
                                            : (up ? MOUSEEVENTF_LEFTUP : MOUSEEVENTF_LEFTDOWN);
    mouse(flag, 0, 0, 0);
}

static const struct { const wchar_t *name; int vk; } KEYS[] = {
    { L"space", VK_SPACE }, { L"enter", VK_RETURN }, { L"escape", VK_ESCAPE }, { L"tab", VK_TAB },
    { L"backspace", VK_BACK }, { L"delete", VK_DELETE }, { L"shift", VK_SHIFT }, { L"ctrl", VK_CONTROL },
    { L"alt", VK_MENU }, { L"up", VK_UP }, { L"down", VK_DOWN },
    { L"left", VK_LEFT }, { L"right", VK_RIGHT },
};

static int vk_of(const wchar_t *name) {
    if (wcslen(name) == 1) {
        SHORT s = VkKeyScanW(name[0]);
        return s == -1 ? 0 : s & 0xff;
    }
    for (size_t i = 0; i < sizeof KEYS / sizeof *KEYS; i++)
        if (!_wcsicmp(name, KEYS[i].name)) return KEYS[i].vk;
    if ((name[0] == L'f' || name[0] == L'F') && _wtoi(name + 1) >= 1 && _wtoi(name + 1) <= 12)
        return VK_F1 + _wtoi(name + 1) - 1;
    return 0;
}

static void key(int vk, int up) {
    INPUT in = { .type = INPUT_KEYBOARD };
    in.ki.wVk = vk;
    in.ki.wScan = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
    if (vk >= VK_PRIOR && vk <= VK_DELETE) in.ki.dwFlags = KEYEVENTF_EXTENDEDKEY;
    if (up) in.ki.dwFlags |= KEYEVENTF_KEYUP;
    SendInput(1, &in, sizeof in);
}

static int hold_keys(wchar_t *names, int held) {
    int keys[8], n = 0;
    wchar_t *state = NULL;
    for (wchar_t *k = wcstok(names, L"+", &state); k && n < 8; k = wcstok(NULL, L"+", &state)) {
        // a character that needs shift on this layout
        if (wcslen(k) == 1 && ((VkKeyScanW(k[0]) >> 8) & 0xff) == 1 && n < 7) keys[n++] = VK_SHIFT;
        if (!(keys[n] = vk_of(k))) {
            fprintf(stderr, "unknown key: %ls\n", k);
            return 2;
        }
        n++;
    }
    if (!n) return 2;
    raise_target();
    for (int i = 0; i < n; i++) key(keys[i], 0);
    Sleep(held < 30 ? 30 : held > 15000 ? 15000 : held);
    while (n--) key(keys[n], 1);
    return 0;
}

static void type_text(const wchar_t *text) {
    raise_target();
    for (const wchar_t *c = text; *c; c++) {
        SHORT s = VkKeyScanW(*c == L'\n' ? L'\r' : *c);
        if (s == -1 || (s >> 8) > 1) { // needs AltGr or isn't on the layout
            INPUT in = { .type = INPUT_KEYBOARD };
            in.ki.wScan = *c;
            in.ki.dwFlags = KEYEVENTF_UNICODE;
            SendInput(1, &in, sizeof in);
            in.ki.dwFlags |= KEYEVENTF_KEYUP;
            SendInput(1, &in, sizeof in);
        } else {
            if (s >> 8) key(VK_SHIFT, 0);
            key(s & 0xff, 0);
            key(s & 0xff, 1);
            if (s >> 8) key(VK_SHIFT, 1);
        }
        Sleep(25);
    }
}

// The Export and Import file dialogs are ordinary Wine dialogs, so they are
// filled in directly instead of typed into.
static HWND name_box;
static BOOL CALLBACK find_edit(HWND w, LPARAM unused) {
    char cls[32] = "";
    GetClassNameA(w, cls, sizeof cls);
    if (!strcmp(cls, "Edit") && IsWindowVisible(w)) {
        name_box = w;
        return FALSE;
    }
    return TRUE;
}

static int fill_dialog(const wchar_t *path) {
    HWND dlg = NULL;
    for (int i = 0; i < 150 && !dlg; i++) {
        dlg = FindWindowW(L"#32770", NULL);
        if (!dlg) Sleep(100);
    }
    if (!dlg) {
        fprintf(stderr, "no file dialog appeared\n");
        return 3;
    }
    // a new dialog builds its controls over a few frames
    for (int i = 0; i < 40 && !name_box; i++) {
        Sleep(150);
        EnumChildWindows(dlg, find_edit, 0);
    }
    if (!name_box) {
        PostMessageW(dlg, WM_COMMAND, IDCANCEL, 0);
        fprintf(stderr, "the dialog has no file name box\n");
        return 1;
    }
    SendMessageW(name_box, WM_SETTEXT, 0, (LPARAM)path);
    // tell the dialog the name changed, then press its button
    PostMessageW(GetParent(name_box), WM_COMMAND, MAKEWPARAM(GetDlgCtrlID(name_box), EN_CHANGE), (LPARAM)name_box);
    Sleep(100);
    PostMessageW(GetDlgItem(dlg, IDOK), BM_CLICK, 0, 0);
    for (int i = 0; i < 80 && IsWindow(dlg); i++) Sleep(100);
    if (IsWindow(dlg)) {
        HWND top = GetLastActivePopup(dlg);
        if (top != dlg) PostMessageW(top, WM_CLOSE, 0, 0);
        PostMessageW(dlg, WM_COMMAND, IDCANCEL, 0);
        fprintf(stderr, "the file dialog refused that path\n");
        return 1;
    }
    return 0;
}

int main(void) {
    SetProcessDPIAware();
    int argc;
    wchar_t **argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (argc >= 2 && !wcscmp(argv[1], L"list")) {
        EnumWindows(pick, 1);
        return 0;
    }
    if (argc == 3 && !wcscmp(argv[1], L"dialog")) return fill_dialog(argv[2]);
    if (argc < 4) return 2;

    const wchar_t *cmd = argv[1];
    want_playtest = !wcscmp(argv[2], L"playtest");
    EnumWindows(pick, 0);
    if (!target) {
        fprintf(stderr, "the %ls window isn't open\n", argv[2]);
        return 1;
    }

    atexit(release_target);
    if (!wcscmp(cmd, L"key")) return hold_keys(argv[3], argc > 4 ? _wtoi(argv[4]) : 60);
    if (!wcscmp(cmd, L"text")) {
        type_text(argv[3]);
        return 0;
    }
    raise_target();
    if (!wcscmp(cmd, L"click") && argc >= 5) {
        const wchar_t *b = argc > 5 ? argv[5] : L"left";
        if (!point_at(_wtoi(argv[3]), _wtoi(argv[4]))) return 1;
        button(b, 0);
        Sleep(120);
        button(b, 1);
    } else if (!wcscmp(cmd, L"drag") && argc >= 7) {
        const wchar_t *b = argc > 7 ? argv[7] : L"left";
        int x1 = _wtoi(argv[3]), y1 = _wtoi(argv[4]), x2 = _wtoi(argv[5]), y2 = _wtoi(argv[6]);
        if (!point_at(x1, y1)) return 1;
        button(b, 0);
        Sleep(120);
        for (int i = 1; i <= 20; i++) {
            POINT p = { x1 + (x2 - x1) * i / 20, y1 + (y2 - y1) * i / 20 };
            ClientToScreen(target, &p);
            move_to(p);
            Sleep(30);
        }
        Sleep(120);
        button(b, 1);
    } else if (!wcscmp(cmd, L"look") && argc >= 5) {
        RECT r;
        GetClientRect(target, &r);
        int dx = _wtoi(argv[3]), dy = _wtoi(argv[4]);
        if (!point_at(r.right / 2, r.bottom / 2)) return 1;
        button(L"right", 0);
        Sleep(200);
        for (int i = 0; i < 20; i++) {
            mouse(MOUSEEVENTF_MOVE, dx * (i + 1) / 20 - dx * i / 20, dy * (i + 1) / 20 - dy * i / 20, 0);
            Sleep(30);
        }
        Sleep(120);
        button(L"right", 1);
    } else if (!wcscmp(cmd, L"scroll") && argc >= 6) {
        if (!point_at(_wtoi(argv[3]), _wtoi(argv[4]))) return 1;
        int n = _wtoi(argv[5]), step = n < 0 ? -1 : 1;
        for (int i = 0; i != n && i != 50 * step; i += step) {
            mouse(MOUSEEVENTF_WHEEL, 0, 0, (DWORD)(step * WHEEL_DELTA));
            Sleep(60);
        }
    } else {
        return 2;
    }
    Sleep(100);
    return 0;
}
