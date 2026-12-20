/* One pair on an authenticated, disposable Wayland QA fixture only.
 * Build: cc -std=c11 -O2 -Wall -Wextra -Werror paired-keyboard.c -o paired-keyboard \
 *          -l:libwayland-client.so.0 -l:libxkbcommon.so.0
 * No Wayland server or app code is needed by this producer. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

/* Public client ABI (libwayland-client-core.h and wayland-util.h). Keep the
 * fallback small: the version-1 protocol messages below are the only ones
 * sent. Use the actual official headers when they are installed. */
#if __has_include(<wayland-client.h>)
#include <wayland-client.h>
#define PAIRED_HEADERS 1
#else
struct wl_proxy;
struct wl_display;
struct wl_interface;
struct wl_message {
    const char *name, *signature;
    const struct wl_interface **types;
};
struct wl_interface {
    const char *name;
    int version, method_count;
    const struct wl_message *methods;
    int event_count;
    const struct wl_message *events;
};
extern const struct wl_interface wl_registry_interface, wl_seat_interface;
extern struct wl_display *wl_display_connect_to_fd(int);
extern int wl_display_roundtrip(struct wl_display *);
extern int wl_display_flush(struct wl_display *);
extern void wl_display_disconnect(struct wl_display *);
extern int wl_proxy_add_listener(struct wl_proxy *, void (**)(void), void *);
extern struct wl_proxy *wl_proxy_marshal_flags(struct wl_proxy *, uint32_t,
    const struct wl_interface *, uint32_t, uint32_t, ...);
#endif
#if __has_include(<xkbcommon/xkbcommon.h>)
#include <xkbcommon/xkbcommon.h>
#else
struct xkb_context;
struct xkb_keymap;
typedef uint32_t xkb_keysym_t;
extern struct xkb_context *xkb_context_new(int);
extern void xkb_context_unref(struct xkb_context *);
extern struct xkb_keymap *xkb_keymap_new_from_string(struct xkb_context *,
    const char *, int, int);
extern int xkb_keymap_key_get_syms_by_level(struct xkb_keymap *, uint32_t,
    uint32_t, uint32_t, const xkb_keysym_t **);
extern void xkb_keymap_unref(struct xkb_keymap *);
#define XKB_CONTEXT_NO_FLAGS 0
#define XKB_KEYMAP_FORMAT_TEXT_V1 1
#define XKB_KEYMAP_COMPILE_NO_FLAGS 0
#endif

enum { KEY_F10 = 68, KEY_T = 20, MAX_OFFSET_US = 300000 };
static const struct wl_interface vk_interface;
static const struct wl_interface *const_create_types[] = {
    &wl_seat_interface, &vk_interface,
};
static const struct wl_message vk_methods[] = {
    {"keymap", "uhu", NULL}, {"key", "uuu", NULL},
    {"modifiers", "uuuu", NULL}, {"destroy", "", NULL},
};
static const struct wl_message manager_methods[] = {
    {"create_virtual_keyboard", "on", const_create_types},
};
static const struct wl_interface vk_interface = {
    "zwp_virtual_keyboard_v1", 1, 4, vk_methods, 0, NULL,
};
static const struct wl_interface manager_interface = {
    "zwp_virtual_keyboard_manager_v1", 1, 1, manager_methods, 0, NULL,
};

/* No includes from system XKB data; keys are XKB codes (evdev + 8), no
 * modifiers. Validate both the keymap and the actual symbols before use. */
static const char keymap[] =
    "xkb_keymap {\n"
    " xkb_keycodes \"paired\" { minimum=8; maximum=255; <AD05>=28; <FK10>=76; };\n"
    " xkb_types \"paired\" { type \"ONE_LEVEL\" { modifiers=None; map[None]=Level1; level_name[Level1]=\"Any\"; }; };\n"
    " xkb_compatibility \"paired\" {};\n"
    " xkb_symbols \"paired\" { key <AD05> { type=\"ONE_LEVEL\", [ t ] }; key <FK10> { type=\"ONE_LEVEL\", [ F10 ] }; };\n"
    "};\n";

static void fail(const char *reason) {
    fprintf(stderr, "paired-keyboard: %s\n", reason);
    exit(1);
}

static bool env_is(const char *name, const char *value) {
    const char *got = getenv(name);
    return got && !strcmp(got, value);
}

static bool number(const char *s, uint64_t bound, uint64_t *value) {
    if (!s || !*s) return false;
    *value = 0;
    for (; *s; ++s) {
        if (*s < '0' || *s > '9') return false;
        uint64_t digit = (unsigned)(*s - '0');
        if (digit > bound || *value > (bound - digit) / 10) return false;
        *value = *value * 10 + digit;
    }
    return true;
}

static bool private_dir(const char *name, uid_t uid) {
    struct stat s;
    char actual[PATH_MAX];
    return realpath(name, actual) && !strcmp(actual, name) &&
        !lstat(name, &s) && S_ISDIR(s.st_mode) &&
        s.st_uid == uid && (s.st_mode & 07777) == 0700;
}

static int connected_fixture(void) {
    uid_t uid = geteuid();
    if (!uid || uid != getuid() || getgid() != getegid() ||
        !env_is("GITHUB_ACTIONS", "true") ||
        !env_is("RUNNER_ENVIRONMENT", "github-hosted") ||
        getenv("WAYLAND_SOCKET"))
        fail("requires the private GitHub-hosted fixture as an ordinary runner user");
    const char *root = getenv("RSHELL_LAB_DIR");
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    const char *display = getenv("WAYLAND_DISPLAY");
    uint64_t peer_pid, ignored;
    if (!number(getenv("RSHELL_QA_PAIRED_KEYBOARD_PID"), INT_MAX, &peer_pid) ||
        peer_pid <= 1 || !root || strncmp(root, "/tmp/rs-ui-", 11) ||
        !root[11] || strchr(root + 11, '/') || !runtime || !display ||
        strncmp(display, "wayland-", 8) || strlen(display + 8) > 16 ||
        !number(display + 8, UINT64_MAX, &ignored))
        fail("missing private fixture identity");
    char expected[PATH_MAX];
    int n = snprintf(expected, sizeof(expected), "%s/r", root);
    if (n < 0 || (size_t)n >= sizeof(expected) || strcmp(runtime, expected) ||
        !private_dir(root, uid) || !private_dir(runtime, uid))
        fail("refuses a live or noncanonical Wayland runtime");
    struct sockaddr_un socket_name = {.sun_family = AF_UNIX};
    n = snprintf(socket_name.sun_path, sizeof(socket_name.sun_path), "%s/%s", runtime, display);
    struct stat s;
    if (n < 0 || (size_t)n >= sizeof(socket_name.sun_path) ||
        lstat(socket_name.sun_path, &s) || !S_ISSOCK(s.st_mode) || s.st_uid != uid)
        fail("missing owned Wayland socket");
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0 || connect(fd, (const struct sockaddr *)&socket_name, sizeof(socket_name)))
        fail("cannot reach the private Wayland socket");
    struct ucred actual;
    socklen_t len = sizeof(actual);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &actual, &len) ||
        len != sizeof(actual) || actual.uid != uid || actual.pid != (pid_t)peer_pid)
        fail("Wayland fixture peer PID/UID mismatch");
    char proc[64], executable[PATH_MAX];
    snprintf(proc, sizeof(proc), "/proc/%" PRIu64 "/exe", peer_pid);
    ssize_t executable_len = readlink(proc, executable, sizeof(executable) - 1);
    if (executable_len <= 0 || (size_t)executable_len >= sizeof(executable) - 1)
        fail("cannot verify the Wayland fixture executable");
    executable[executable_len] = '\0';
    const char *base = strrchr(executable, '/');
    if (!base || (strcmp(base+1, "sway") && strcmp(base+1, ".sway-wrapped")))
        fail("Wayland fixture peer is not Sway");
    return fd;
}

static bool keymap_matches(void) {
    bool verified = false;
    const xkb_keysym_t *symbols = NULL;
    struct xkb_context *ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    if (!ctx) return false;
    struct xkb_keymap *map = xkb_keymap_new_from_string(
        ctx, keymap, XKB_KEYMAP_FORMAT_TEXT_V1, XKB_KEYMAP_COMPILE_NO_FLAGS);
    if (map) {
        verified = xkb_keymap_key_get_syms_by_level(map, KEY_F10+8, 0, 0, &symbols) == 1 &&
            symbols[0] == 0xffc7u &&
            xkb_keymap_key_get_syms_by_level(map, KEY_T+8, 0, 0, &symbols) == 1 &&
            symbols[0] == (xkb_keysym_t)'t';
        xkb_keymap_unref(map);
    }
    xkb_context_unref(ctx);
    return verified;
}

struct globals {
    struct wl_proxy *manager, *seat;
    bool duplicate;
};
#ifndef PAIRED_HEADERS
struct wl_registry;
#endif
static void global(void *opaque, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    struct globals *state = opaque;
    const struct wl_interface *type = NULL;
    struct wl_proxy **slot = NULL;
    if (!strcmp(interface, manager_interface.name)) {
        type = &manager_interface; slot = &state->manager;
    } else if (!strcmp(interface, wl_seat_interface.name)) {
        type = &wl_seat_interface; slot = &state->seat;
    }
    if (!slot || version < 1) return;
    if (*slot) { state->duplicate = true; return; }
    *slot = wl_proxy_marshal_flags((struct wl_proxy *)registry, 0, type, 1, 0,
                                  name, type->name, (uint32_t)1, NULL);
}
static void global_remove(void *opaque, struct wl_registry *registry, uint32_t name) {
    (void)registry;
    (void)name;
    ((struct globals *)opaque)->duplicate = true;
}

static uint64_t monotonic(void) {
    struct timespec value;
    if (clock_gettime(CLOCK_MONOTONIC, &value) || value.tv_sec < 0)
        fail("cannot read CLOCK_MONOTONIC");
    return (uint64_t)value.tv_sec * UINT64_C(1000000000) + (unsigned)value.tv_nsec;
}

static void pair(struct wl_proxy *keyboard, uint32_t stamp, uint32_t key) {
    wl_proxy_marshal_flags(keyboard, 1, NULL, 1, 0, stamp, key, (uint32_t)1);
    wl_proxy_marshal_flags(keyboard, 1, NULL, 1, 0, stamp, key, (uint32_t)0);
}

int main(int argc, char **argv) {
    uint64_t offset_us;
    const char *offset = argc == 2 ? argv[1] :
        argc == 3 && !strcmp(argv[1], "--offset-us") ? argv[2] : NULL;
    if (!number(offset, MAX_OFFSET_US, &offset_us)) {
        fprintf(stderr, "usage: paired-keyboard [--offset-us] OFFSET_US (0..%d)\n", MAX_OFFSET_US);
        return 2;
    }
    alarm(5); /* Bound malicious/broken fixture roundtrips as well as flushes. */
    struct wl_display *display = wl_display_connect_to_fd(connected_fixture());
    if (!display) fail("cannot open the authenticated Wayland client");
    if (!keymap_matches()) fail("paired keymap has incorrect evdev/XKB symbols");
    struct wl_proxy *registry = wl_proxy_marshal_flags((struct wl_proxy *)display, 1,
                                                       &wl_registry_interface, 1, 0, NULL);
    static void (*listener[])(void) = {
        (void (*)(void))global, (void (*)(void))global_remove,
    };
    struct globals state = {0};
    if (!registry || wl_proxy_add_listener(registry, listener, &state) ||
        wl_display_roundtrip(display) < 0 || !state.seat || !state.manager || state.duplicate)
        fail("fixture needs exactly one seat and one virtual keyboard manager");
    struct wl_proxy *keyboard = wl_proxy_marshal_flags(state.manager, 0, &vk_interface, 1, 0,
                                                       state.seat, NULL);
    int map_fd = memfd_create("rshell-qa-pair-keymap", MFD_CLOEXEC);
    if (!keyboard || map_fd < 0 || write(map_fd, keymap, sizeof(keymap)) != (ssize_t)sizeof(keymap) ||
        lseek(map_fd, 0, SEEK_SET) != 0)
        fail("cannot prepare the single pair keymap");
    wl_proxy_marshal_flags(keyboard, 0, NULL, 1, 0, (uint32_t)1, map_fd, (uint32_t)sizeof(keymap));
    close(map_fd);
    if (wl_display_roundtrip(display) < 0 || state.duplicate)
        fail("the private compositor rejected the keyboard setup");

    uint64_t f10_ns = monotonic();
    uint32_t f10_stamp = (uint32_t)(f10_ns / UINT64_C(1000000));
    pair(keyboard, f10_stamp, KEY_F10);
    if (wl_display_flush(display) < 0) fail("cannot flush F10");
    uint64_t deadline = f10_ns + offset_us * 1000;
    struct timespec at = {(time_t)(deadline / UINT64_C(1000000000)),
                          (long)(deadline % UINT64_C(1000000000))};
    int rc;
    do { rc = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &at, NULL); } while (rc == EINTR);
    if (rc) fail("cannot pace the second key");
    uint64_t t_ns = monotonic();
    if (t_ns < deadline || t_ns - f10_ns > UINT64_C(450000000))
        fail("the test pair missed its bounded observation window");
    uint32_t t_stamp = (uint32_t)(t_ns / UINT64_C(1000000));
    pair(keyboard, t_stamp, KEY_T);
    if (wl_display_flush(display) < 0) fail("cannot flush the first letter");
    /* This receipt barrier is deliberately after both writes. No dispatch,
     * frame callback, focus, or menu wait occurs between the two key pulses. */
    if (wl_display_roundtrip(display) < 0) fail("the compositor did not accept the key pair");
    wl_display_disconnect(display);
    printf("qa-pair f10_ns=%" PRIu64 " f10_stamp=%" PRIu32
           " t_ns=%" PRIu64 " t_stamp=%" PRIu32 " offset_us=%" PRIu64 "\n",
           f10_ns, f10_stamp, t_ns, t_stamp, offset_us);
    return 0;
}
