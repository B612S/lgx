/* lgx-reconnect — Win32 reconnect dialog for the lgx client.
 *
 * The main client is SDL/Vulkan and does not show this window itself. The
 * helper stays visible while the client retries, reads `attempt N` and
 * `remaining S` lines on stdin from the parent and exits with 2 when the user
 * cancels or closes the window.
 *
 * Build:
 *   gcc -O2 -Wall -Wextra -municode -mwindows -o lgx-reconnect.exe \
 *       helper/lgx-reconnect-win.c -lcomctl32 -lshell32 -luser32 -lgdi32
 */

#define WIN32_LEAN_AND_MEAN
#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#include <windows.h>
#include <commctrl.h>
#include <shellapi.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define ID_CANCEL 2
#define WM_UPDATE_STATUS (WM_APP + 1)
#define MAX_ATTEMPTS 10

static HWND g_status;
static int g_attempt = 1;
static int g_remaining = -1;
static CRITICAL_SECTION g_lock;

static void format_status(wchar_t *out, size_t count) {
    EnterCriticalSection(&g_lock);
    int attempt = g_attempt;
    int remaining = g_remaining;
    LeaveCriticalSection(&g_lock);
    if (remaining > 0) {
        swprintf(out, count, L"Reconnecting\u2026 attempt %d/%d \u2014 retrying in %d s",
                 attempt, MAX_ATTEMPTS, remaining);
    } else if (remaining == 0) {
        swprintf(out, count, L"Reconnecting\u2026 attempt %d/%d \u2014 connecting\u2026",
                 attempt, MAX_ATTEMPTS);
    } else {
        swprintf(out, count, L"Reconnecting\u2026 attempt %d/%d", attempt, MAX_ATTEMPTS);
    }
}

static void refresh_status(void) {
    if (!g_status) {
        return;
    }
    wchar_t text[256];
    format_status(text, sizeof(text) / sizeof(text[0]));
    SetWindowTextW(g_status, text);
}

static LRESULT CALLBACK wnd_proc(HWND hwnd, UINT msg, WPARAM wparam, LPARAM lparam) {
    switch (msg) {
    case WM_CREATE: {
        HDC dc = GetDC(hwnd);
        int dpi = dc ? GetDeviceCaps(dc, LOGPIXELSY) : 96;
        if (dc) {
            ReleaseDC(hwnd, dc);
        }
        HFONT body = CreateFontW(-MulDiv(9, dpi, 72), 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                                 DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                                 CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
        HFONT title_font = CreateFontW(-MulDiv(12, dpi, 72), 0, 0, 0, FW_BOLD, FALSE, FALSE,
                                       FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                                       CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH,
                                       L"Segoe UI");
        HWND title = CreateWindowExW(0, L"STATIC", L"Connection lost",
                                     WS_CHILD | WS_VISIBLE, 20, 18, 400, 24, hwnd, NULL, NULL,
                                     NULL);
        g_status = CreateWindowExW(0, L"STATIC", L"", WS_CHILD | WS_VISIBLE, 20, 48, 400, 40,
                                   hwnd, NULL, NULL, NULL);
        HWND progress = CreateWindowExW(0, PROGRESS_CLASSW, NULL,
                                        WS_CHILD | WS_VISIBLE | PBS_MARQUEE, 20, 94, 400, 20,
                                        hwnd, NULL, NULL, NULL);
        HWND cancel = CreateWindowExW(0, L"BUTTON", L"Cancel",
                                      WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON | WS_TABSTOP,
                                      350, 122, 70, 28, hwnd, (HMENU)ID_CANCEL, NULL, NULL);
        SendMessageW(title, WM_SETFONT, (WPARAM)title_font, TRUE);
        SendMessageW(g_status, WM_SETFONT, (WPARAM)body, TRUE);
        SendMessageW(cancel, WM_SETFONT, (WPARAM)body, TRUE);
        SendMessageW(progress, PBM_SETMARQUEE, TRUE, 50);
        refresh_status();
        return 0;
    }
    case WM_UPDATE_STATUS:
        refresh_status();
        return 0;
    case WM_COMMAND:
        if (LOWORD(wparam) == ID_CANCEL) {
            DestroyWindow(hwnd);
            return 0;
        }
        break;
    case WM_CLOSE:
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(2);
        return 0;
    }
    return DefWindowProcW(hwnd, msg, wparam, lparam);
}

static DWORD WINAPI stdin_thread(void *param) {
    HWND hwnd = (HWND)param;
    HANDLE in = GetStdHandle(STD_INPUT_HANDLE);
    char line[256];
    size_t used = 0;
    for (;;) {
        char ch;
        DWORD got = 0;
        if (!ReadFile(in, &ch, 1, &got, NULL) || got == 0) {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            return 0;
        }
        if (ch == '\r') {
            continue;
        }
        if (ch != '\n') {
            if (used + 1 < sizeof(line)) {
                line[used++] = ch;
            }
            continue;
        }
        line[used] = 0;
        used = 0;
        int value = 0;
        if (sscanf(line, "attempt %d", &value) == 1 && value > 0) {
            EnterCriticalSection(&g_lock);
            g_attempt = value;
            g_remaining = -1;
            LeaveCriticalSection(&g_lock);
            PostMessageW(hwnd, WM_UPDATE_STATUS, 0, 0);
        } else if (sscanf(line, "remaining %d", &value) == 1 && value >= 0) {
            EnterCriticalSection(&g_lock);
            g_remaining = value;
            LeaveCriticalSection(&g_lock);
            PostMessageW(hwnd, WM_UPDATE_STATUS, 0, 0);
        }
    }
}

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE previous, PWSTR cmdline, int show) {
    (void)previous;
    (void)cmdline;
    (void)show;
    wchar_t name[128] = L"";
    int attempt = 1;
    int argc = 0;
    LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    for (int i = 1; i + 1 < argc; i++) {
        if (wcscmp(argv[i], L"--name") == 0) {
            wcsncpy(name, argv[i + 1], 127);
        } else if (wcscmp(argv[i], L"--attempt") == 0) {
            attempt = _wtoi(argv[i + 1]);
        }
    }
    if (argv) {
        LocalFree(argv);
    }
    if (attempt < 1) {
        attempt = 1;
    }
    g_attempt = attempt;
    InitializeCriticalSection(&g_lock);
    INITCOMMONCONTROLSEX icc = {sizeof(icc), ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES};
    InitCommonControlsEx(&icc);

    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = wnd_proc;
    wc.hInstance = instance;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.hbrBackground = (HBRUSH)(COLOR_WINDOW + 1);
    wc.lpszClassName = L"lgxReconnectWindow";
    RegisterClassW(&wc);

    RECT rect = {0, 0, 440, 160};
    DWORD style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    AdjustWindowRectEx(&rect, style, FALSE, 0);
    wchar_t title[160];
    swprintf(title, sizeof(title) / sizeof(title[0]), L"lgx \u2014 %ls", name);
    HWND hwnd = CreateWindowExW(WS_EX_TOPMOST, wc.lpszClassName, title, style,
                                CW_USEDEFAULT, CW_USEDEFAULT, rect.right - rect.left,
                                rect.bottom - rect.top, NULL, NULL, instance, NULL);
    if (!hwnd) {
        return 2;
    }
    int sw = GetSystemMetrics(SM_CXSCREEN);
    int sh = GetSystemMetrics(SM_CYSCREEN);
    SetWindowPos(hwnd, HWND_TOPMOST, (sw - (rect.right - rect.left)) / 2,
                 (sh - (rect.bottom - rect.top)) / 2, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
    ShowWindow(hwnd, SW_SHOWNORMAL);
    UpdateWindow(hwnd);

    HANDLE reader = CreateThread(NULL, 0, stdin_thread, hwnd, 0, NULL);
    if (reader) {
        CloseHandle(reader);
    }

    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    return 2;
}
