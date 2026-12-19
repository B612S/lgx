/* lgx-resize — Win32 display-mode dialog for the lgx client.
 *
 * Exits with 0 (change), 1 (change and save) or 2 (cancel), matching the
 * Linux Qt helper.
 *
 * Build:
 *   gcc -O2 -Wall -Wextra -municode -mwindows -o lgx-resize.exe \
 *       helper/lgx-resize-win.c -lshell32 -luser32 -lgdi32
 */

#define WIN32_LEAN_AND_MEAN
#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#include <windows.h>
#include <shellapi.h>
#include <stdio.h>
#include <string.h>

#define ID_CHANGE 100
#define ID_CHANGE_SAVE 101
#define ID_CANCEL 102

static int g_exit = 2;

static LRESULT CALLBACK wnd_proc(HWND hwnd, UINT msg, WPARAM wparam, LPARAM lparam) {
    switch (msg) {
    case WM_COMMAND:
        switch (LOWORD(wparam)) {
        case ID_CHANGE:
            g_exit = 0;
            DestroyWindow(hwnd);
            return 0;
        case ID_CHANGE_SAVE:
            g_exit = 1;
            DestroyWindow(hwnd);
            return 0;
        case ID_CANCEL:
            g_exit = 2;
            DestroyWindow(hwnd);
            return 0;
        }
        break;
    case WM_CLOSE:
        g_exit = 2;
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(g_exit);
        return 0;
    }
    return DefWindowProcW(hwnd, msg, wparam, lparam);
}

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE previous, PWSTR cmdline, int show) {
    (void)previous;
    (void)cmdline;
    (void)show;
    wchar_t name[128] = L"";
    wchar_t old_mode[128] = L"";
    wchar_t new_mode[128] = L"";
    int argc = 0;
    LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    for (int i = 1; i + 1 < argc; i++) {
        if (wcscmp(argv[i], L"--name") == 0) {
            wcsncpy(name, argv[i + 1], 127);
        } else if (wcscmp(argv[i], L"--old") == 0) {
            wcsncpy(old_mode, argv[i + 1], 127);
        } else if (wcscmp(argv[i], L"--new") == 0) {
            wcsncpy(new_mode, argv[i + 1], 127);
        }
    }
    if (argv) {
        LocalFree(argv);
    }

    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = wnd_proc;
    wc.hInstance = instance;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.hbrBackground = (HBRUSH)(COLOR_WINDOW + 1);
    wc.lpszClassName = L"lgxResizeWindow";
    RegisterClassW(&wc);

    RECT rect = {0, 0, 520, 210};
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
    HDC dc = GetDC(hwnd);
    int dpi = dc ? GetDeviceCaps(dc, LOGPIXELSY) : 96;
    if (dc) {
        ReleaseDC(hwnd, dc);
    }
    HFONT body = CreateFontW(-MulDiv(9, dpi, 72), 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                             DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                             CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    wchar_t message[512];
    swprintf(message, sizeof(message) / sizeof(message[0]),
             L"Display parameters changed\r\n\r\n%ls \u2192 %ls\r\n\r\nResize the window to the new mode?",
             old_mode, new_mode);
    HWND text = CreateWindowExW(0, L"STATIC", message,
                                WS_CHILD | WS_VISIBLE | SS_LEFT | SS_NOPREFIX, 20, 18, 470, 100,
                                hwnd, NULL, NULL, NULL);
    HWND change = CreateWindowExW(0, L"BUTTON", L"Change",
                                  WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON | WS_TABSTOP, 170,
                                  132, 90, 28, hwnd, (HMENU)ID_CHANGE, NULL, NULL);
    HWND save = CreateWindowExW(0, L"BUTTON", L"Change and save",
                                WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON | WS_TABSTOP, 270, 132,
                                130, 28, hwnd, (HMENU)ID_CHANGE_SAVE, NULL, NULL);
    HWND cancel = CreateWindowExW(0, L"BUTTON", L"Cancel",
                                  WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON | WS_TABSTOP, 410,
                                  132, 90, 28, hwnd, (HMENU)ID_CANCEL, NULL, NULL);
    if (body) {
        SendMessageW(text, WM_SETFONT, (WPARAM)body, TRUE);
        SendMessageW(change, WM_SETFONT, (WPARAM)body, TRUE);
        SendMessageW(save, WM_SETFONT, (WPARAM)body, TRUE);
        SendMessageW(cancel, WM_SETFONT, (WPARAM)body, TRUE);
    }
    int sw = GetSystemMetrics(SM_CXSCREEN);
    int sh = GetSystemMetrics(SM_CYSCREEN);
    SetWindowPos(hwnd, HWND_TOPMOST, (sw - (rect.right - rect.left)) / 2,
                 (sh - (rect.bottom - rect.top)) / 2, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
    ShowWindow(hwnd, SW_SHOWNORMAL);
    UpdateWindow(hwnd);

    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    return (int)msg.wParam;
}
