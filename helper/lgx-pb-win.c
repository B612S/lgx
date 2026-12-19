/* lgx-pb-win — Windows clipboard bridge for the lgx client.
 *
 * The macOS helper (lgx-pb.swift) owns NSPasteboard and speaks a length-framed
 * protocol with the Rust client. This helper implements the same protocol on
 * top of the Win32 clipboard:
 *
 *   u32 big-endian payload length, u8 kind, payload
 *
 * Kinds: 1 = UTF-8 text, 2 = rich payload (u32 LE html length, HTML, plain
 * fallback), 3 = file record (u32 LE name length, name, u64 LE size, bytes)
 * and 4 = publish the current clipboard immediately (empty payload).
 *
 * The clipboard has no change notification that carries data, so the helper
 * polls GetClipboardSequenceNumber() every 100 ms. Writes from the client
 * record the sequence number so they do not bounce back as a new offer.
 *
 * Build (MSYS2 or a cross toolchain):
 *   gcc -O2 -Wall -Wextra -o lgx-pb.exe helper/lgx-pb-win.c \
 *       -lshell32 -lole32 -luser32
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
#include <shlobj.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#define MAX_FILE_BYTES (16ULL * 1024 * 1024)
#define MAX_RECORD_BYTES (32 * 1024 * 1024)

static CRITICAL_SECTION g_lock;
static DWORD g_last_sequence;

static void logmsg(const wchar_t *what) {
    fwprintf(stderr, L"lgx-pb: %ls\n", what);
}

/* ---- byte helpers ---------------------------------------------------- */

static int read_exact(HANDLE h, void *buf, size_t len) {
    unsigned char *p = (unsigned char *)buf;
    while (len > 0) {
        DWORD got = 0;
        if (!ReadFile(h, p, (DWORD)len, &got, NULL) || got == 0) {
            return 0;
        }
        p += got;
        len -= got;
    }
    return 1;
}

static int write_exact(HANDLE h, const void *buf, size_t len) {
    const unsigned char *p = (const unsigned char *)buf;
    while (len > 0) {
        DWORD put = 0;
        if (!WriteFile(h, p, (DWORD)len, &put, NULL) || put == 0) {
            return 0;
        }
        p += put;
        len -= put;
    }
    return 1;
}

static unsigned read_be32(const unsigned char *p) {
    return ((unsigned)p[0] << 24) | ((unsigned)p[1] << 16) | ((unsigned)p[2] << 8) | p[3];
}

static unsigned read_le32(const unsigned char *p) {
    return (unsigned)p[0] | ((unsigned)p[1] << 8) | ((unsigned)p[2] << 16) | ((unsigned)p[3] << 24);
}

static void write_le32(unsigned char *p, unsigned v) {
    p[0] = (unsigned char)(v & 0xff);
    p[1] = (unsigned char)((v >> 8) & 0xff);
    p[2] = (unsigned char)((v >> 16) & 0xff);
    p[3] = (unsigned char)((v >> 24) & 0xff);
}

static void write_le64(unsigned char *p, unsigned long long v) {
    for (int i = 0; i < 8; i++) {
        p[i] = (unsigned char)((v >> (8 * i)) & 0xff);
    }
}

static unsigned long long read_le64(const unsigned char *p) {
    unsigned long long v = 0;
    for (int i = 0; i < 8; i++) {
        v |= (unsigned long long)p[i] << (8 * i);
    }
    return v;
}

static void emit_frame(unsigned char kind, const unsigned char *payload, size_t len) {
    unsigned char head[4];
    head[0] = (unsigned char)((len >> 24) & 0xff);
    head[1] = (unsigned char)((len >> 16) & 0xff);
    head[2] = (unsigned char)((len >> 8) & 0xff);
    head[3] = (unsigned char)(len & 0xff);
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    unsigned char k = kind;
    if (!write_exact(out, head, 4) || !write_exact(out, &k, 1) ||
        (len > 0 && !write_exact(out, payload, len))) {
        ExitProcess(0);
    }
}

/* ---- UTF-8 <-> UTF-16 ------------------------------------------------- */

static wchar_t *utf8_to_wide(const unsigned char *text, size_t len, int *chars_out) {
    int need = MultiByteToWideChar(CP_UTF8, 0, (const char *)text, (int)len, NULL, 0);
    if (need <= 0) {
        return NULL;
    }
    wchar_t *out = (wchar_t *)calloc((size_t)need + 1, sizeof(wchar_t));
    if (!out) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, 0, (const char *)text, (int)len, out, need) <= 0) {
        free(out);
        return NULL;
    }
    if (chars_out) {
        *chars_out = need;
    }
    return out;
}

static char *wide_to_utf8(const wchar_t *text, int chars, size_t *len_out) {
    int need = WideCharToMultiByte(CP_UTF8, 0, text, chars, NULL, 0, NULL, NULL);
    if (need < 0) {
        return NULL;
    }
    char *out = (char *)malloc((size_t)need + 1);
    if (!out) {
        return NULL;
    }
    if (need > 0 &&
        WideCharToMultiByte(CP_UTF8, 0, text, chars, out, need, NULL, NULL) <= 0) {
        free(out);
        return NULL;
    }
    out[need] = 0;
    if (len_out) {
        *len_out = (size_t)need;
    }
    return out;
}

/* ---- clipboard helpers ------------------------------------------------ */

static int open_clipboard(void) {
    for (int i = 0; i < 30; i++) {
        if (OpenClipboard(NULL)) {
            return 1;
        }
        Sleep(10);
    }
    return 0;
}

static HGLOBAL alloc_global(size_t bytes, const void *data) {
    HGLOBAL h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
    if (!h) {
        return NULL;
    }
    if (bytes > 0) {
        void *p = GlobalLock(h);
        if (!p) {
            GlobalFree(h);
            return NULL;
        }
        if (data) {
            memcpy(p, data, bytes);
        }
        GlobalUnlock(h);
    }
    return h;
}

/* Copy a UTF-8 payload into CF_UNICODETEXT. The caller must hold the
 * clipboard open and has already called EmptyClipboard. */
static void put_text(const unsigned char *utf8, size_t len) {
    wchar_t *wide = utf8_to_wide(utf8, len, NULL);
    if (!wide) {
        return;
    }
    size_t bytes = (wcslen(wide) + 1) * sizeof(wchar_t);
    HGLOBAL h = alloc_global(bytes, wide);
    if (h) {
        SetClipboardData(CF_UNICODETEXT, h);
    }
    free(wide);
}

static unsigned long long file_size_of(const wchar_t *path) {
    WIN32_FILE_ATTRIBUTE_DATA info;
    if (!GetFileAttributesExW(path, GetFileExInfoStandard, &info)) {
        return ~0ULL;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) {
        return ~0ULL;
    }
    return ((unsigned long long)info.nFileSizeHigh << 32) | info.nFileSizeLow;
}

static int put_html(const unsigned char *html, size_t html_len, const unsigned char *plain,
                    size_t plain_len) {
    /* CF_HTML is UTF-8 with a small ASCII header whose offsets are byte
     * offsets from the start of the data. StartHTML/EndHTML cover the whole
     * document and StartFragment/EndFragment cover the HTML fragment; we
     * publish the HTML as the fragment. */
    char probe[256];
    const char *fmt =
        "Version:0.9\r\nStartHTML:%010u\r\nEndHTML:%010u\r\n"
        "StartFragment:%010u\r\nEndFragment:%010u\r\n";
    int header_len = snprintf(probe, sizeof(probe), fmt, 0u, 0u, 0u, 0u);
    if (header_len <= 0) {
        return 0;
    }
    char header[256];
    snprintf(header, sizeof(header), fmt, (unsigned)header_len,
             (unsigned)(header_len + html_len), (unsigned)header_len,
             (unsigned)(header_len + html_len));
    size_t total = (size_t)header_len + html_len;
    unsigned char *data = (unsigned char *)malloc(total);
    if (!data) {
        return 0;
    }
    memcpy(data, header, (size_t)header_len);
    if (html_len > 0) {
        memcpy(data + header_len, html, html_len);
    }
    UINT format = RegisterClipboardFormatW(L"HTML Format");
    HGLOBAL h = alloc_global(total, data);
    free(data);
    if (!h) {
        return 0;
    }
    int ok = 0;
    if (format != 0 && SetClipboardData(format, h)) {
        ok = 1;
    } else {
        GlobalFree(h);
    }
    if (plain_len > 0) {
        put_text(plain, plain_len);
    }
    return ok;
}

static wchar_t *cache_directory(void) {
    wchar_t base[MAX_PATH];
    DWORD n = GetEnvironmentVariableW(L"LOCALAPPDATA", base, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        n = GetTempPathW(MAX_PATH, base);
        if (n == 0) {
            return NULL;
        }
    }
    size_t len = wcslen(base) + 32;
    wchar_t *dir = (wchar_t *)calloc(len, sizeof(wchar_t));
    if (!dir) {
        return NULL;
    }
    snwprintf(dir, len, L"%ls\\lgx\\clipboard", base);
    return dir;
}

static int ensure_dir(const wchar_t *path) {
    wchar_t tmp[MAX_PATH * 4];
    if (wcslen(path) >= sizeof(tmp) / sizeof(tmp[0])) {
        return 0;
    }
    wcscpy(tmp, path);
    for (wchar_t *p = tmp + 1; *p; p++) {
        if (*p == L'\\') {
            *p = 0;
            CreateDirectoryW(tmp, NULL);
            *p = L'\\';
        }
    }
    if (!CreateDirectoryW(tmp, NULL) && GetLastError() != ERROR_ALREADY_EXISTS) {
        return 0;
    }
    return 1;
}

/* Sanitize a record name to a single basename and return a new string. */
static wchar_t *base_name(const wchar_t *name) {
    const wchar_t *base = name;
    for (const wchar_t *p = name; *p; p++) {
        if (*p == L'/' || *p == L'\\') {
            base = p + 1;
        }
    }
    if (*base == 0 || wcscmp(base, L".") == 0 || wcscmp(base, L"..") == 0) {
        return NULL;
    }
    return _wcsdup(base);
}

static int put_file(const wchar_t *name, const unsigned char *data, size_t len) {
    wchar_t *root = cache_directory();
    if (!root) {
        return 0;
    }
    wchar_t dir[MAX_PATH * 4];
    snwprintf(dir, sizeof(dir) / sizeof(dir[0]), L"%ls\\clip-%llu-%lu", root,
              (unsigned long long)GetTickCount64(), GetCurrentProcessId());
    free(root);
    if (!ensure_dir(dir)) {
        return 0;
    }
    wchar_t *base = base_name(name);
    if (!base) {
        return 0;
    }
    wchar_t path[MAX_PATH * 4];
    snwprintf(path, sizeof(path) / sizeof(path[0]), L"%ls\\%ls", dir, base);
    free(base);
    HANDLE file = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS,
                              FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) {
        return 0;
    }
    size_t left = len;
    const unsigned char *p = data;
    int ok = 1;
    while (left > 0) {
        DWORD put = 0;
        if (!WriteFile(file, p, (DWORD)left, &put, NULL) || put == 0) {
            ok = 0;
            break;
        }
        p += put;
        left -= put;
    }
    CloseHandle(file);
    if (!ok) {
        return 0;
    }

    size_t chars = wcslen(path) + 2;
    size_t bytes = sizeof(DROPFILES) + chars * sizeof(wchar_t);
    HGLOBAL h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
    if (!h) {
        return 0;
    }
    DROPFILES *df = (DROPFILES *)GlobalLock(h);
    if (!df) {
        GlobalFree(h);
        return 0;
    }
    df->pFiles = sizeof(DROPFILES);
    df->fWide = TRUE;
    wchar_t *dest = (wchar_t *)((unsigned char *)df + sizeof(DROPFILES));
    memcpy(dest, path, (wcslen(path) + 1) * sizeof(wchar_t));
    dest[wcslen(path) + 1] = 0;
    GlobalUnlock(h);
    if (!SetClipboardData(CF_HDROP, h)) {
        GlobalFree(h);
        return 0;
    }
    return 1;
}

/* ---- outgoing offers -------------------------------------------------- */

static void publish_file(void) {
    HDROP drop = (HDROP)GetClipboardData(CF_HDROP);
    if (!drop) {
        return;
    }
    UINT count = DragQueryFileW(drop, 0xFFFFFFFF, NULL, 0);
    if (count != 1) {
        return;
    }
    UINT need = DragQueryFileW(drop, 0, NULL, 0);
    if (need == 0 || need > 32767) {
        return;
    }
    wchar_t *path = (wchar_t *)calloc((size_t)need + 1, sizeof(wchar_t));
    if (!path) {
        return;
    }
    if (DragQueryFileW(drop, 0, path, need + 1) == 0) {
        free(path);
        return;
    }
    unsigned long long size = file_size_of(path);
    if (size == 0 || size > MAX_FILE_BYTES) {
        free(path);
        return;
    }
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING,
                              FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) {
        free(path);
        return;
    }
    unsigned char *data = (unsigned char *)malloc((size_t)size);
    if (!data) {
        CloseHandle(file);
        free(path);
        return;
    }
    size_t got_total = 0;
    int ok = 1;
    while (got_total < (size_t)size) {
        DWORD got = 0;
        if (!ReadFile(file, data + got_total, (DWORD)((size_t)size - got_total), &got, NULL) ||
            got == 0) {
            ok = 0;
            break;
        }
        got_total += got;
    }
    CloseHandle(file);
    if (!ok) {
        free(data);
        free(path);
        return;
    }
    const wchar_t *base = path;
    for (const wchar_t *p = path; *p; p++) {
        if (*p == L'/' || *p == L'\\') {
            base = p + 1;
        }
    }
    size_t name_chars = wcslen(base);
    size_t name_bytes = 0;
    char *name = wide_to_utf8(base, (int)name_chars, &name_bytes);
    if (!name || name_bytes == 0 || name_bytes > 255) {
        free(name);
        free(data);
        free(path);
        return;
    }
    size_t record_len = 4 + name_bytes + 8 + (size_t)size;
    unsigned char *record = (unsigned char *)malloc(record_len);
    if (record) {
        write_le32(record, (unsigned)name_bytes);
        memcpy(record + 4, name, name_bytes);
        write_le64(record + 4 + name_bytes, (unsigned long long)size);
        memcpy(record + 12 + name_bytes, data, (size_t)size);
        emit_frame(3, record, record_len);
        free(record);
    }
    free(name);
    free(data);
    free(path);
}

static void publish_html(void) {
    UINT format = RegisterClipboardFormatW(L"HTML Format");
    if (format == 0) {
        return;
    }
    HGLOBAL h = GetClipboardData(format);
    if (!h) {
        return;
    }
    const unsigned char *data = (const unsigned char *)GlobalLock(h);
    if (!data) {
        return;
    }
    SIZE_T len = GlobalSize(h);
    size_t start = 0;
    size_t end = len;
    /* Parse StartFragment/EndFragment from the ASCII header. */
    size_t scan = len < 1024 ? len : 1024;
    for (size_t i = 0; i + 14 < scan; i++) {
        if (memcmp(data + i, "StartFragment:", 14) == 0) {
            start = strtoull((const char *)data + i + 14, NULL, 10);
        } else if (memcmp(data + i, "EndFragment:", 12) == 0) {
            end = (size_t)strtoull((const char *)data + i + 12, NULL, 10);
        }
    }
    if (start > len || end > len || end <= start) {
        start = 0;
        end = len;
    }
    size_t html_len = end - start;
    const unsigned char *html = data + start;

    wchar_t *plain_w = NULL;
    HANDLE th = GetClipboardData(CF_UNICODETEXT);
    if (th) {
        const wchar_t *plain = (const wchar_t *)GlobalLock(th);
        if (plain) {
            plain_w = _wcsdup(plain);
            GlobalUnlock(th);
        }
    }
    size_t plain_bytes = 0;
    char *plain = plain_w ? wide_to_utf8(plain_w, (int)wcslen(plain_w), &plain_bytes) : NULL;
    free(plain_w);

    size_t payload_len = 4 + html_len + plain_bytes;
    unsigned char *payload = (unsigned char *)malloc(payload_len);
    if (payload) {
        write_le32(payload, (unsigned)html_len);
        if (html_len > 0) {
            memcpy(payload + 4, html, html_len);
        }
        if (plain_bytes > 0) {
            memcpy(payload + 4 + html_len, plain, plain_bytes);
        }
        emit_frame(2, payload, payload_len);
        free(payload);
    }
    free(plain);
    GlobalUnlock(h);
}

static void publish_text(void) {
    HANDLE h = GetClipboardData(CF_UNICODETEXT);
    if (!h) {
        return;
    }
    const wchar_t *text = (const wchar_t *)GlobalLock(h);
    if (!text) {
        return;
    }
    size_t bytes = 0;
    char *utf8 = wide_to_utf8(text, (int)wcslen(text), &bytes);
    GlobalUnlock(h);
    if (utf8 && bytes > 0) {
        emit_frame(1, (const unsigned char *)utf8, bytes);
    }
    free(utf8);
}

/* Read the current clipboard and emit one offer. The clipboard must be open
 * and the caller must hold g_lock. Returns 1 when something was emitted. */
static int publish_current(int force) {
    (void)force;
    if (!open_clipboard()) {
        return 0;
    }
    int emitted = 0;
    if (IsClipboardFormatAvailable(CF_HDROP)) {
        publish_file();
        emitted = 1;
    } else {
        UINT html_format = RegisterClipboardFormatW(L"HTML Format");
        if (html_format != 0 && IsClipboardFormatAvailable(html_format)) {
            publish_html();
            emitted = 1;
        } else if (IsClipboardFormatAvailable(CF_UNICODETEXT)) {
            publish_text();
            emitted = 1;
        }
    }
    CloseClipboard();
    return emitted;
}

/* ---- incoming frames -------------------------------------------------- */

static int decode_file_record(const unsigned char *payload, size_t len, wchar_t **name_out,
                              unsigned char **data_out, size_t *data_len_out) {
    if (len < 12) {
        return 0;
    }
    unsigned name_len = read_le32(payload);
    if (name_len == 0 || name_len > 255 || len < 12 + (size_t)name_len) {
        return 0;
    }
    unsigned long long size = read_le64(payload + 4 + name_len);
    if (size > MAX_FILE_BYTES || (size_t)size != len - 12 - (size_t)name_len) {
        return 0;
    }
    wchar_t *name = utf8_to_wide(payload + 4, name_len, NULL);
    if (!name) {
        return 0;
    }
    unsigned char *data = (unsigned char *)malloc((size_t)size ? (size_t)size : 1);
    if (!data) {
        free(name);
        return 0;
    }
    if (size > 0) {
        memcpy(data, payload + 12 + name_len, (size_t)size);
    }
    *name_out = name;
    *data_out = data;
    *data_len_out = (size_t)size;
    return 1;
}

static void apply_frame(unsigned char kind, const unsigned char *payload, size_t len) {
    if (!open_clipboard()) {
        return;
    }
    if (kind == 1) {
        EmptyClipboard();
        put_text(payload, len);
    } else if (kind == 2) {
        if (len >= 4) {
            unsigned html_len = read_le32(payload);
            if (html_len <= len - 4) {
                EmptyClipboard();
                put_html(payload + 4, html_len, payload + 4 + html_len, len - 4 - html_len);
            }
        }
    } else if (kind == 3) {
        wchar_t *name = NULL;
        unsigned char *data = NULL;
        size_t data_len = 0;
        if (decode_file_record(payload, len, &name, &data, &data_len)) {
            EmptyClipboard();
            if (!put_file(name, data, data_len)) {
                logmsg(L"could not publish the clipboard file");
            }
            free(name);
            free(data);
        }
    }
    CloseClipboard();
}

static DWORD WINAPI reader_thread(void *unused) {
    (void)unused;
    HANDLE in = GetStdHandle(STD_INPUT_HANDLE);
    unsigned char lenbuf[4];
    while (1) {
        if (!read_exact(in, lenbuf, 4)) {
            break;
        }
        unsigned len = read_be32(lenbuf);
        if (len > MAX_RECORD_BYTES) {
            break;
        }
        unsigned char kind = 0;
        if (!read_exact(in, &kind, 1)) {
            break;
        }
        unsigned char *payload = (unsigned char *)malloc(len ? len : 1);
        if (!payload) {
            break;
        }
        if (len > 0 && !read_exact(in, payload, len)) {
            free(payload);
            break;
        }
        EnterCriticalSection(&g_lock);
        if (kind == 4) {
            publish_current(1);
        } else {
            apply_frame(kind, payload, len);
        }
        g_last_sequence = GetClipboardSequenceNumber();
        LeaveCriticalSection(&g_lock);
        free(payload);
    }
    ExitProcess(0);
    return 0;
}

int main(void) {
    InitializeCriticalSection(&g_lock);
    g_last_sequence = GetClipboardSequenceNumber();

    HANDLE reader = CreateThread(NULL, 0, reader_thread, NULL, 0, NULL);
    if (reader) {
        CloseHandle(reader);
    } else {
        logmsg(L"cannot start the clipboard reader thread");
        return 1;
    }

    for (;;) {
        Sleep(100);
        EnterCriticalSection(&g_lock);
        DWORD seq = GetClipboardSequenceNumber();
        if (seq != g_last_sequence) {
            g_last_sequence = seq;
            publish_current(0);
        }
        LeaveCriticalSection(&g_lock);
    }
}
