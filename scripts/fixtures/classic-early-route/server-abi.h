#ifndef RSHELL_QA_SERVER_ABI_H
#define RSHELL_QA_SERVER_ABI_H
#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

/* CI builds against the real Wayland development headers. The local protocol
 * pilot can also link the installed libwayland-server ABI without a -dev
 * package. These declarations are only the public ABI the fixture exercises. */
#if __has_include(<wayland-server-core.h>)
#include <wayland-server-core.h>
#include <wayland-server-protocol.h>
#else
struct wl_display;
struct wl_resource;
struct wl_client;
struct wl_object;
struct wl_event_loop;
struct wl_protocol_logger;
struct wl_array { size_t size, alloc; void *data; };
struct wl_interface;
struct wl_message {
    const char *name;
    const char *signature;
    const struct wl_interface **types;
};
struct wl_interface {
    const char *name;
    int version;
    int method_count;
    const struct wl_message *methods;
    int event_count;
    const struct wl_message *events;
};
union wl_argument {
    int32_t i;
    uint32_t u;
    int32_t f;
    const char *s;
    struct wl_object *o;
    uint32_t n;
    struct wl_array *a;
    int32_t h;
};
enum wl_protocol_logger_type { WL_PROTOCOL_LOGGER_REQUEST, WL_PROTOCOL_LOGGER_EVENT };
struct wl_protocol_logger_message {
    struct wl_resource *resource;
    int message_opcode;
    const struct wl_message *message;
    int arguments_count;
    const union wl_argument *arguments;
};
typedef void (*wl_protocol_logger_func_t)(void *, enum wl_protocol_logger_type,
                                         const struct wl_protocol_logger_message *);
typedef void (*wl_resource_destroy_func_t)(struct wl_resource *);
struct wl_display *wl_display_create(void);
void wl_display_destroy(struct wl_display *);
void wl_display_destroy_clients(struct wl_display *);
struct wl_event_loop *wl_display_get_event_loop(struct wl_display *);
int wl_event_loop_dispatch(struct wl_event_loop *, int);
void wl_display_flush_clients(struct wl_display *);
struct wl_client *wl_client_create(struct wl_display *, int);
struct wl_resource *wl_resource_create(struct wl_client *, const struct wl_interface *, int, uint32_t);
void wl_resource_set_implementation(struct wl_resource *, const void *, void *,
                                    wl_resource_destroy_func_t);
void *wl_resource_get_user_data(struct wl_resource *);
void wl_resource_post_event_array(struct wl_resource *, uint32_t, union wl_argument *);
extern const struct wl_interface wl_surface_interface, wl_keyboard_interface, wl_output_interface;
#endif

/* Test-only F10 and t codes (Linux input-event-codes.h), used by the private
 * scheduled virtual keyboard. No other key is logged. */
enum { ROUTE_KEY_T = 20, ROUTE_KEY_F10 = 68 };

#ifdef RSHELL_ROUTE_PILOT
int rshell_route_attach_for_pilot(struct wl_display *);
int rshell_route_attach_frame_pilot(struct wl_display *);
#endif
#endif
