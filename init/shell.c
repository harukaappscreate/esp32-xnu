/* Minimal freestanding PID 1 interactive shell for XNU on ESP32-S3.
 *
 * Copyright (c) 2026 haruka_apps. MIT License.
 *
 * Zero external libraries, zero dyld, written specifically for esp32-xnu.
 * Uses direct Darwin AArch64 syscalls (open, read, write, sysctl, sysctlbyname).
 */

#include "synth.h"

typedef unsigned char u8;
typedef unsigned int u32;
typedef unsigned long usize;
typedef long isize;
typedef unsigned long long u64;

extern int sys_open(const char *path, int flags, int mode);
extern isize sys_read(int fd, void *buf, usize len);
extern isize sys_write(int fd, const void *buf, usize len);
extern int sys_sysctl(int *name, u32 namelen, void *oldp, usize *oldlenp, void *newp, usize newlen);
extern int sys_sysctlbyname(const char *name, usize namelen, void *oldp, usize *oldlenp, void *newp, usize newlen);

#define O_RDWR         2
#define CTL_KERN       1
#define KERN_OSTYPE    1
#define KERN_OSRELEASE 2
#define KERN_VERSION   4
#define CTL_HW         6
#define HW_USERMEM     6
#define HW_PAGESIZE    7
#define HW_MEMSIZE     24

#define LINE_MAX 128

static usize c_strlen(const char *s) {
    usize n = 0;
    while (s[n] != '\0') {
        n++;
    }
    return n;
}

static int c_streq(const char *a, const char *b) {
    usize i = 0;
    while (a[i] != '\0' && b[i] != '\0') {
        if (a[i] != b[i]) {
            return 0;
        }
        i++;
    }
    return a[i] == b[i];
}

static void write_buf(int fd, const char *s, usize len) {
    usize off = 0;
    while (off < len) {
        isize r = sys_write(fd, s + off, len - off);
        if (r <= 0) {
            break;
        }
        off += (usize)r;
    }
}

static void write_str(int fd, const char *s) {
    write_buf(fd, s, c_strlen(s));
}

static void write_u64(int fd, u64 v) {
    char tmp[24];
    usize n = 0;
    if (v == 0) {
        write_buf(fd, "0", 1);
        return;
    }
    while (v > 0 && n < sizeof(tmp)) {
        tmp[n++] = (char)('0' + (v % 10));
        v /= 10;
    }
    char out[24];
    for (usize i = 0; i < n; i++) {
        out[i] = tmp[n - 1 - i];
    }
    write_buf(fd, out, n);
}

static int get_sysctl_str(int mib0, int mib1, char *buf, usize cap) {
    int name[2] = { mib0, mib1 };
    usize len = cap - 1;
    if (sys_sysctl(name, 2, buf, &len, (void *)0, 0) != 0) {
        return -1;
    }
    if (len >= cap) {
        len = cap - 1;
    }
    buf[len] = '\0';
    while (len > 0 && (buf[len - 1] == '\0' || buf[len - 1] == '\n' || buf[len - 1] == '\r')) {
        buf[--len] = '\0';
    }
    return 0;
}

static int get_sysctl_u64(int mib0, int mib1, u64 *out) {
    int name[2] = { mib0, mib1 };
    u64 val64 = 0;
    usize len = sizeof(val64);
    if (sys_sysctl(name, 2, &val64, &len, (void *)0, 0) != 0) {
        return -1;
    }
    if (len == 4) {
        *out = (u64)(*(u32 *)&val64);
        return 0;
    }
    if (len == 8) {
        *out = val64;
        return 0;
    }
    return -1;
}

static int get_sysctlbyname_u64(const char *key, u64 *out) {
    u64 val64 = 0;
    usize len = sizeof(val64);
    if (sys_sysctlbyname(key, c_strlen(key), &val64, &len, (void *)0, 0) != 0) {
        return -1;
    }
    if (len == 4) {
        *out = (u64)(*(u32 *)&val64);
        return 0;
    }
    if (len == 8) {
        *out = val64;
        return 0;
    }
    return -1;
}

static void cmd_hello(int fd) {
    char rel[64];
    write_str(fd, "hello, haruka_apps. I am Darwin ");
    if (get_sysctl_str(CTL_KERN, KERN_OSRELEASE, rel, sizeof(rel)) == 0 && rel[0] != '\0') {
        write_str(fd, rel);
    } else {
        write_str(fd, "not available");
    }
    write_str(fd, " on ESP32-S3.\n");
    synth_speak_hello(fd);
}

static void cmd_uname(int fd) {
    char buf[192];
    if (get_sysctl_str(CTL_KERN, KERN_OSTYPE, buf, sizeof(buf)) == 0 && buf[0] != '\0') {
        write_str(fd, buf);
    } else {
        write_str(fd, "not available");
    }
    write_str(fd, " ");
    if (get_sysctl_str(CTL_KERN, KERN_OSRELEASE, buf, sizeof(buf)) == 0 && buf[0] != '\0') {
        write_str(fd, buf);
    } else {
        write_str(fd, "not available");
    }
    write_str(fd, "\n");
    if (get_sysctl_str(CTL_KERN, KERN_VERSION, buf, sizeof(buf)) == 0 && buf[0] != '\0') {
        write_str(fd, buf);
    } else {
        write_str(fd, "not available");
    }
    write_str(fd, "\n");
}

static void cmd_mem(int fd) {
    u64 memsize = 0;
    u64 pagesize = 0;
    u64 usermem = 0;
    u64 wired_pages = 0;
    u64 avail_pages = 0;
    int has_ps = (get_sysctl_u64(CTL_HW, HW_PAGESIZE, &pagesize) == 0 && pagesize > 0);

    write_str(fd, "free: ");
    if (get_sysctlbyname_u64("kern.memorystatus_available_pages", &avail_pages) == 0) {
        if (has_ps) {
            write_u64(fd, (avail_pages * pagesize) / 1024);
            write_str(fd, " KiB (");
            write_u64(fd, avail_pages);
            write_str(fd, " pages)\n");
        } else {
            write_u64(fd, avail_pages);
            write_str(fd, " pages\n");
        }
    } else {
        write_str(fd, "not available\n");
    }

    write_str(fd, "total: ");
    if (get_sysctl_u64(CTL_HW, HW_MEMSIZE, &memsize) == 0) {
        write_u64(fd, memsize / 1024);
        write_str(fd, " KiB\n");
    } else {
        write_str(fd, "not available\n");
    }

    write_str(fd, "usermem: ");
    if (get_sysctl_u64(CTL_HW, HW_USERMEM, &usermem) == 0) {
        write_u64(fd, usermem / 1024);
        write_str(fd, " KiB\n");
    } else {
        write_str(fd, "not available\n");
    }

    write_str(fd, "wired: ");
    if (get_sysctlbyname_u64("vm.page_wire_count", &wired_pages) == 0 && has_ps) {
        write_u64(fd, (wired_pages * pagesize) / 1024);
        write_str(fd, " KiB (");
        write_u64(fd, wired_pages);
        write_str(fd, " pages)\n");
    } else {
        write_str(fd, "not available\n");
    }
}

static void handle_line(int fd, char *line) {
    // Trim leading spaces/tabs.
    while (*line == ' ' || *line == '\t') {
        line++;
    }
    usize len = c_strlen(line);
    while (len > 0 && (line[len - 1] == ' ' || line[len - 1] == '\t' ||
                       line[len - 1] == '\r' || line[len - 1] == '\n')) {
        line[--len] = '\0';
    }
    if (len == 0) {
        return;
    }
    if (c_streq(line, "hello")) {
        cmd_hello(fd);
    } else if (c_streq(line, "help")) {
        write_str(fd, "commands: hello, help, uname, mem, say <romaji>\n");
    } else if (c_streq(line, "uname")) {
        cmd_uname(fd);
    } else if (c_streq(line, "mem")) {
        cmd_mem(fd);
    } else if (c_streq(line, "say")) {
        write_str(fd, "usage: say <romaji>\n");
    } else if (line[0] == 's' && line[1] == 'a' && line[2] == 'y' &&
               (line[3] == ' ' || line[3] == '\t')) {
        char *arg = line + 4;
        while (*arg == ' ' || *arg == '\t') {
            arg++;
        }
        if (*arg == '\0') {
            write_str(fd, "usage: say <romaji>\n");
        } else {
            write_str(fd, "saying: ");
            write_str(fd, arg);
            write_str(fd, "\n");
            synth_speak_romaji(fd, arg);
        }
    } else {
        write_str(fd, "unknown: ");
        write_str(fd, line);
        write_str(fd, "\n");
    }
}

void shell_main(void) {
    int fd = sys_open("/dev/console", O_RDWR, 0);
    if (fd < 0) {
        fd = 1;
    }

    write_str(fd, "hello from haruka_apps\n");

    char line[LINE_MAX];
    usize len = 0;

    for (;;) {
        write_str(fd, "> ");
        len = 0;
        for (;;) {
            u8 ch = 0;
            isize r = sys_read(fd, &ch, 1);
            if (r <= 0) {
                continue;
            }
            if (ch == '\r' || ch == '\n') {
                break;
            }
            if (ch == 0x08 || ch == 0x7F) {
                if (len > 0) {
                    len--;
                }
                continue;
            }
            if (ch >= 0x20 && ch < 0x7F && len + 1 < LINE_MAX) {
                line[len++] = (char)ch;
            }
        }
        line[len] = '\0';
        handle_line(fd, line);
    }
}
