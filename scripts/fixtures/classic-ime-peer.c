/* CI-only real input-method-v2 peer. Never grabs the keyboard. */
#include <stdbool.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wayland-client.h>
#include "input-method-v2.h"

static struct wl_seat *seat;
static struct zwp_input_method_manager_v2 *manager;
static struct zwp_input_method_v2 *method;
static bool pending, active, unavailable;
static uint32_t serial;
static uint32_t held_serial;
static bool held;
static void activate(void *d, struct zwp_input_method_v2 *m) { (void)d; (void)m; pending = true; }
static void deactivate(void *d, struct zwp_input_method_v2 *m) { (void)d; (void)m; pending = false; }
static void surrounding(void *d, struct zwp_input_method_v2 *m, const char *s, uint32_t c, uint32_t a) {
    (void)d; (void)m; (void)s; (void)c; (void)a;
}
static void cause(void *d, struct zwp_input_method_v2 *m, uint32_t c) {
    (void)d; (void)m;
    printf("text-change-cause=%u\n", c);
}
static void content(void *d, struct zwp_input_method_v2 *m, uint32_t h, uint32_t p) {
    (void)d; (void)m; (void)h; (void)p;
}
static void done(void *d, struct zwp_input_method_v2 *m) {
    (void)d; (void)m; ++serial; active = pending;
    printf("active=%d serial=%u\n", active, serial);
}
static void unavailable_event(void *d, struct zwp_input_method_v2 *m) { (void)d; (void)m; unavailable = true; }
static const struct zwp_input_method_v2_listener method_events = {
    .activate = activate, .deactivate = deactivate, .surrounding_text = surrounding,
    .text_change_cause = cause, .content_type = content, .done = done,
    .unavailable = unavailable_event,
};
static void global(void *data, struct wl_registry *r, uint32_t n, const char *i, uint32_t ver) {
    (void)data; (void)ver;
    if (!seat && !strcmp(i, "wl_seat")) seat = wl_registry_bind(r, n, &wl_seat_interface, 1);
    if (!manager && !strcmp(i, "zwp_input_method_manager_v2"))
        manager = wl_registry_bind(r, n, &zwp_input_method_manager_v2_interface, 1);
}
static void remove_global(void *data, struct wl_registry *r, uint32_t n) {
    (void)data; (void)r; (void)n;
}
int main(int argc, char **argv) {
    const char *root = getenv("RSHELL_LAB_DIR"), *rt = getenv("XDG_RUNTIME_DIR");
    const char *ci = getenv("GITHUB_ACTIONS"), *runner = getenv("RUNNER_ENVIRONMENT");
    char expected[256], fifo[256];
    if (argc != 1 || !root || strncmp(root, "/tmp/rs-ui-", 11) || strchr(root + 11, '/') ||
        !rt || !ci || strcmp(ci, "true") || !runner || strcmp(runner, "github-hosted") ||
        snprintf(expected, sizeof expected, "%s/r", root) >= (int)sizeof expected ||
        strcmp(expected, rt) || getenv("WAYLAND_SOCKET") ||
        snprintf(fifo, sizeof fifo, "%s/classic-ime.commands", root) >= (int)sizeof fifo) return 2;
    (void)argv; setvbuf(stdout, NULL, _IOLBF, 0);
    struct wl_display *d = wl_display_connect(NULL);
    if (!d) return 3;
    struct wl_registry *r = wl_display_get_registry(d);
    const struct wl_registry_listener reg = {global, remove_global};
    wl_registry_add_listener(r, &reg, NULL);
    if (wl_display_roundtrip(d) < 0 || !seat || !manager) {
        fprintf(stderr, "private compositor lacks input-method-v2 or a seat\n"); return 4;
    }
    method = zwp_input_method_manager_v2_get_input_method(manager, seat);
    zwp_input_method_v2_add_listener(method, &method_events, NULL);
    if (wl_display_roundtrip(d) < 0 || unavailable) return 5;
    puts("classic-ime-peer ready");
    FILE *f = fopen(fifo, "r");
    if (!f) return 6;
    setvbuf(f, NULL, _IONBF, 0);
    char cmd[64];
    for (;;) {
        struct pollfd fds[] = {{wl_display_get_fd(d), POLLIN, 0}, {fileno(f), POLLIN, 0}};
        if (poll(fds, 2, 8000) <= 0) return 11;
        if (fds[0].revents && wl_display_dispatch(d) < 0) return 12;
        if (!fds[1].revents) continue;
        if (!fgets(cmd, sizeof cmd, f)) break;
        if (wl_display_roundtrip(d) < 0 || unavailable) return 7;
        if (!strcmp(cmd, "quit\n")) break;
        if (!active && !strcmp(cmd, "inactive\n")) { puts("inactive confirmed"); continue; }
        if (!active) return 8;
        if (!strcmp(cmd, "hold-epoch\n")) {
            held_serial = serial;
            held = true;
            printf("held epoch=%u\n", held_serial);
            continue;
        }
        // Delayed response from the input-method peer across a normal
        // text-input change. This command exists only in the authenticated
        // private lab fixture.
        if (!strcmp(cmd, "delayed-commit\n")) {
            if (!held || serial == held_serial) return 13;
            uint32_t current_serial = serial;
            zwp_input_method_v2_commit_string(method, "discarded-epoch");
            zwp_input_method_v2_commit(method, held_serial);
            if (wl_display_roundtrip(d) < 0) return 10;
            printf("sent delayed epoch old=%u current=%u\n", held_serial, current_serial);
            held = false;
            continue;
        }
        if (!strcmp(cmd, "preedit\n")) zwp_input_method_v2_set_preedit_string(method, "т", 2, 2);
        else if (!strcmp(cmd, "unicode\n")) zwp_input_method_v2_commit_string(method, "т");
        else if (!strcmp(cmd, "replace\n")) {
            zwp_input_method_v2_delete_surrounding_text(method, 2, 0);
            zwp_input_method_v2_commit_string(method, "telegram");
        } else return 9;
        zwp_input_method_v2_commit(method, serial);
        if (wl_display_roundtrip(d) < 0) return 10;
    }
    fclose(f); wl_display_disconnect(d); return 0;
}
