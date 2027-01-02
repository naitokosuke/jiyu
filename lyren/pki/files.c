#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

#define FAILED 0x80000000u

static int path_of(char *text, const uint8_t *data, size_t len) {
    if (len == 0 || len >= PATH_MAX || memchr(data, 0, len)) return 0;
    memcpy(text, data, len);
    text[len] = 0;
    return 1;
}

static uint32_t failure(void) { return errno > 0 ? (uint32_t)errno : (uint32_t)EIO; }

static uint32_t opened(int fd) { return fd >= 0 ? (uint32_t)fd : FAILED | failure(); }

uint32_t jiyu_fs_pid(void) { return (uint32_t)getpid(); }

uint32_t jiyu_fs_serial(void) {
    static _Atomic uint32_t writes;
    return writes++;
}

uint32_t jiyu_fs_mkdir(uint32_t mode, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    if (!path_of(text, path, len)) return ENAMETOOLONG;
    return mkdir(text, (mode_t)mode) == 0 ? 0 : failure();
}

uint32_t jiyu_fs_chmod(uint32_t mode, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    if (!path_of(text, path, len)) return ENAMETOOLONG;
    return chmod(text, (mode_t)mode) == 0 ? 0 : failure();
}

uint32_t jiyu_fs_kind(uint32_t unused, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    struct stat found;
    (void)unused;
    if (!path_of(text, path, len) || stat(text, &found) != 0) return 0;
    return S_ISREG(found.st_mode) ? 1 : S_ISDIR(found.st_mode) ? 2 : 3;
}

uint32_t jiyu_fs_mode(uint32_t unused, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    struct stat found;
    (void)unused;
    if (!path_of(text, path, len) || stat(text, &found) != 0) return FAILED | failure();
    return (uint32_t)(found.st_mode & 0777);
}

uint32_t jiyu_fs_open(uint32_t how, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    if (!path_of(text, path, len)) return FAILED | ENAMETOOLONG;
    int fd = -1;
    switch (how) {
    case 0:
        fd = open(text, O_RDONLY | O_CLOEXEC);
        break;
    case 1:
        fd = open(text, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        break;
    case 2:
        fd = open(text, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
        break;
    case 3:
        fd = open(text, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (fd >= 0 && fchmod(fd, 0600) != 0) {
            int kept = errno;
            close(fd);
            unlink(text);
            errno = kept;
            fd = -1;
        }
        break;
    default:
        errno = EINVAL;
        break;
    }
    return opened(fd);
}

uint32_t jiyu_fs_write(uint32_t fd, const uint8_t *data, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t wrote = write((int)fd, data + done, len - done);
        if (wrote < 0 && errno == EINTR) continue;
        if (wrote <= 0) return failure();
        done += (size_t)wrote;
    }
    return 0;
}

uint32_t jiyu_fs_read(uint8_t *out, size_t room, uint32_t fd) {
    size_t done = 0;
    for (;;) {
        uint8_t beyond;
        ssize_t got = done < room ? read((int)fd, out + done, room - done) : read((int)fd, &beyond, 1);
        if (got < 0 && errno == EINTR) continue;
        if (got < 0) return FAILED | failure();
        if (got == 0) return (uint32_t)done;
        if (done >= room) return FAILED | EFBIG;
        done += (size_t)got;
    }
}

uint32_t jiyu_fs_sync(uint32_t fd) { return fsync((int)fd) == 0 ? 0 : failure(); }

uint32_t jiyu_fs_close(uint32_t fd) { return close((int)fd) == 0 ? 0 : failure(); }

uint32_t jiyu_fs_flock(uint32_t fd, uint32_t shared) {
    while (flock((int)fd, shared ? LOCK_SH : LOCK_EX) != 0) {
        if (errno != EINTR) return failure();
    }
    return 0;
}

uint32_t jiyu_fs_unlink(uint32_t unused, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    (void)unused;
    if (!path_of(text, path, len)) return ENAMETOOLONG;
    return unlink(text) == 0 ? 0 : failure();
}

uint32_t jiyu_fs_rename(const uint8_t *from, size_t from_len, const uint8_t *to, size_t to_len) {
    char source[PATH_MAX];
    char target[PATH_MAX];
    if (!path_of(source, from, from_len) || !path_of(target, to, to_len)) return ENAMETOOLONG;
    return rename(source, target) == 0 ? 0 : failure();
}

uint32_t jiyu_fs_reason(uint8_t *out, size_t room, uint32_t code) {
    char text[256];
    if (strerror_r((int)code, text, sizeof text) != 0) return 0;
    size_t len = strlen(text);
    if (len > room) return 0;
    memcpy(out, text, len);
    return (uint32_t)len;
}

uint32_t jiyu_fs_rmdir(uint32_t unused, const uint8_t *path, size_t len) {
    char text[PATH_MAX];
    (void)unused;
    if (!path_of(text, path, len)) return ENAMETOOLONG;
    return rmdir(text) == 0 ? 0 : failure();
}

uint32_t jiyu_fs_scratch(uint8_t *out, size_t room, uint32_t unused) {
    char text[PATH_MAX];
    const char *base = getenv("TMPDIR");
    (void)unused;
    int len = snprintf(text, sizeof text, "%s/jiyu-lyren.XXXXXXXX", base && *base ? base : "/tmp");
    if (len <= 0 || (size_t)len >= sizeof text || (size_t)len > room || !mkdtemp(text)) return 0;
    memcpy(out, text, (size_t)len);
    return (uint32_t)len;
}
