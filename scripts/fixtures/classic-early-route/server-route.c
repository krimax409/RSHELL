/* A scoped protocol observer for the disposable authenticated Sway QA lab.
 * Never log general keys or text: only an actual forwarded test t whose
 * timestamp matches the one from the marked virtual F10/t pair. */
#define _GNU_SOURCE
#include "server-abi.h"
#include <dlfcn.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define MAX_TRACKED 128
enum role { ROLE_UNLABELLED, ROLE_BAR, ROLE_MENU, ROLE_MENU_PANEL };
struct labelled {
    const struct wl_object *token, *parent;
    enum role role;
    unsigned number;
    uint32_t cached_feedback, panel_wl_id;
    uint64_t cached_commit_ns;
    bool initial_parent_seen;
};
struct focus {
    struct wl_resource *keyboard;
    const struct wl_object *surface;
};
struct probe {
    struct labelled surface[MAX_TRACKED];
    struct focus focus[MAX_TRACKED];
    unsigned next_number;
    struct wl_resource *pair_sender;
    uint64_t f10_ns, inject_ns;
    uint32_t key_stamp;
    bool armed, timeline;
    const char *(*get_class)(const struct wl_resource *);
    uint32_t (*get_id)(const struct wl_resource *);
    struct wl_client *(*get_client)(struct wl_resource *);
    void (*credentials)(struct wl_client *, pid_t *, uid_t *, gid_t *);
};
static struct probe s;

static uint64_t now_ns(void) {
    struct timespec time;
    if (clock_gettime(CLOCK_MONOTONIC, &time)) return 0;
    return (uint64_t)time.tv_sec * UINT64_C(1000000000) + (unsigned)time.tv_nsec;
}
static struct labelled *label(struct probe *p, const struct wl_object *token, bool create) {
    if (!token) return NULL;
    struct labelled *free_slot = NULL;
    for (unsigned i = 0; i < MAX_TRACKED; ++i) {
        struct labelled *candidate = &p->surface[i];
        if (candidate->token == token) return candidate;
        if (!candidate->token && !free_slot) free_slot = candidate;
    }
    if (!create || !free_slot) return NULL;
    *free_slot = (struct labelled){.token = token, .number = ++p->next_number};
    return free_slot;
}
static struct focus *focus_slot(struct probe *p, struct wl_resource *keyboard, bool create) {
    struct focus *free_slot = NULL;
    for (unsigned i=0; i<MAX_TRACKED; ++i) {
        struct focus *candidate = &p->focus[i];
        if (candidate->keyboard == keyboard) return candidate;
        if (!candidate->keyboard && !free_slot) free_slot = candidate;
    }
    if (!create || !free_slot) return NULL;
    *free_slot = (struct focus){.keyboard = keyboard};
    return free_slot;
}
static const char *role_name(const struct labelled *l) {
    return !l ? "unproven" : l->role == ROLE_MENU ? "menu" : l->role == ROLE_BAR ? "bar" : "other";
}
static void forget_surface(struct probe *p, const struct wl_object *token) {
    struct labelled *l = label(p, token, false);
    if (l) *l = (struct labelled){0};
    for (unsigned i=0; i<MAX_TRACKED; ++i) {
        if (p->focus[i].surface == token) p->focus[i].surface = NULL;
        if (p->surface[i].parent == token) {
            p->surface[i].parent = NULL;
            p->surface[i].role = ROLE_UNLABELLED;
            p->surface[i].cached_feedback = 0;
            p->surface[i].cached_commit_ns = 0;
        }
    }
}
static pid_t client_pid(struct probe *p, struct wl_resource *resource) {
    pid_t pid = 0;
    struct wl_client *client = p->get_client(resource);
    if (client) p->credentials(client, &pid, NULL, NULL);
    return pid;
}
/* Only requests for the native menu parent and its synchronized panel.
 * Feedback ID is the public Wayland object id, not a local pointer.
 * Keep the child receipt until the parent commit latches that same child. */
static void timeline_request(struct probe *p, const char *kind, const char *method,
                             const struct wl_protocol_logger_message *log) {
    const union wl_argument *a=log->arguments;
    if (!strcmp(kind,"wl_subcompositor") && !strcmp(method,"get_subsurface")
            && log->arguments_count==3 && a) {
        struct labelled *parent=label(p,a[2].o,false);
        if (!parent || parent->role!=ROLE_MENU) return;
        struct labelled *panel=label(p,a[1].o,true);
        if (panel) {
            panel->role=ROLE_MENU_PANEL;
            panel->parent=parent->token;
        }
    } else if (!strcmp(kind,"wp_presentation") && !strcmp(method,"feedback")
               && log->arguments_count==2 && a) {
        struct labelled *panel=label(p,a[0].o,false);
        if (!panel || panel->role!=ROLE_MENU_PANEL) return;
        if (panel->cached_feedback || panel->cached_commit_ns || !a[1].n) {
            fprintf(stderr,"qa-timeline ambiguous-feedback pid=%ld\n",
                    (long)client_pid(p,log->resource));
            return;
        }
        panel->cached_feedback=a[1].n;
    } else if (!strcmp(kind,"wl_surface") && !strcmp(method,"commit")) {
        struct labelled *surface=label(p,(struct wl_object *)log->resource,false);
        if (!surface) return;
        if (surface->role==ROLE_MENU_PANEL && surface->cached_feedback) {
            if (surface->cached_commit_ns) {
                fprintf(stderr,"qa-timeline ambiguous-child pid=%ld\n",
                        (long)client_pid(p,log->resource));
                return;
            }
            surface->cached_commit_ns=now_ns();
            surface->panel_wl_id=p->get_id(log->resource);
        } else if (surface->role==ROLE_MENU) {
            uint64_t ns=now_ns();
            uint32_t parent_id=p->get_id(log->resource);
            long pid=client_pid(p,log->resource);
            if (!surface->initial_parent_seen) {
                surface->initial_parent_seen=true;
                fprintf(stderr,"qa-timeline setup pid=%ld parent=%" PRIu32 " ns=%" PRIu64 "\n",
                        pid,parent_id,ns);
            }
            for (unsigned i=0;i<MAX_TRACKED;++i) {
                struct labelled *panel=&p->surface[i];
                if (panel->parent!=surface->token || !panel->cached_feedback ||
                    !panel->cached_commit_ns) continue;
                fprintf(stderr,"qa-timeline commit pid=%ld feedback=%" PRIu32
                        " panel=%" PRIu32 " parent=%" PRIu32
                        " panel_ns=%" PRIu64 " parent_ns=%" PRIu64 "\n",
                        pid,panel->cached_feedback,panel->panel_wl_id,parent_id,
                        panel->cached_commit_ns,ns);
                panel->cached_feedback=0;
                panel->cached_commit_ns=0;
            }
        }
    }
}

static void record(void *user, enum wl_protocol_logger_type direction,
                   const struct wl_protocol_logger_message *log) {
    struct probe *p = user;
    if (!log || !log->resource || !log->message || !log->message->name) return;
    const char *kind = p->get_class(log->resource);
    const char *method = log->message->name;
    const union wl_argument *a = log->arguments;
    if (!kind) return;
    if (direction == WL_PROTOCOL_LOGGER_REQUEST) {
        if (p->timeline) timeline_request(p,kind,method,log);
        if (!strcmp(kind,"zwlr_layer_shell_v1") && !strcmp(method,"get_layer_surface")
                && log->arguments_count == 5 && a && a[4].s) {
            struct labelled *l = label(p, a[1].o, true);
            if (l) {
                if (!strcmp(a[4].s,"rshell-start-menu")) l->role = ROLE_MENU;
                else if (!strcmp(a[4].s,"rshell-bar")) l->role = ROLE_BAR;
            }
        } else if (!strcmp(kind,"wl_surface") && !strcmp(method,"destroy")) {
            forget_surface(p, (struct wl_object *)log->resource);
        } else if (!strcmp(kind,"wl_keyboard") && !strcmp(method,"release")) {
            struct focus *f=focus_slot(p,log->resource,false);
            if (f) *f=(struct focus){0};
        } else if (!strcmp(kind,"zwp_virtual_keyboard_v1") && !strcmp(method,"key")
                && log->arguments_count == 3 && a && a[2].u == 1) {
            if (a[1].u == ROUTE_KEY_F10) {
                p->pair_sender=log->resource;
                p->f10_ns=now_ns();
                p->armed=false;
                fprintf(stderr,"qa-route f10 stamp=%" PRIu32 " ns=%" PRIu64 "\n",a[0].u,p->f10_ns);
            } else if (a[1].u == ROUTE_KEY_T && p->pair_sender==log->resource && p->f10_ns) {
                uint64_t n=now_ns();
                if (n>=p->f10_ns && n-p->f10_ns<=UINT64_C(500000000)) {
                    p->key_stamp=a[0].u; p->inject_ns=n; p->armed=true;
                    fprintf(stderr,"qa-route producer stamp=%" PRIu32 " ns=%" PRIu64 "\n",p->key_stamp,n);
                }
            }
        }
        return;
    }
    if (direction != WL_PROTOCOL_LOGGER_EVENT || strcmp(kind,"wl_keyboard") || !a) return;
    if (!strcmp(method,"enter") && log->arguments_count == 3) {
        struct focus *f=focus_slot(p,log->resource,true);
        const struct labelled *l=label(p,a[1].o,true);
        if (f) f->surface=a[1].o;
        fprintf(stderr,"qa-route focus pid=%ld id=%u role=%s ns=%" PRIu64 "\n",
                (long)client_pid(p,log->resource),l?l->number:0,role_name(l),now_ns());
    } else if (!strcmp(method,"leave") && log->arguments_count == 2) {
        struct focus *f=focus_slot(p,log->resource,false);
        if (f && f->surface==a[1].o) f->surface=NULL;
    } else if (!strcmp(method,"key") && log->arguments_count == 4 && p->armed
            && a[1].u==p->key_stamp && a[2].u==ROUTE_KEY_T && a[3].u==1) {
        uint64_t n=now_ns();
        if (n<p->inject_ns || n-p->inject_ns>UINT64_C(500000000)) return;
        struct focus *f=focus_slot(p,log->resource,false);
        const struct labelled *l=f?label(p,f->surface,false):NULL;
        fprintf(stderr,"qa-route delivery stamp=%" PRIu32 " pid=%ld id=%u role=%s ns=%" PRIu64 "\n",
                a[1].u,(long)client_pid(p,log->resource),l?l->number:0,role_name(l),n);
    }
}
static int attach(struct wl_display *display, bool timeline) {
    struct wl_protocol_logger *(*add_log)(struct wl_display *, wl_protocol_logger_func_t, void *);
    add_log=dlsym(RTLD_DEFAULT,"wl_display_add_protocol_logger");
    s.get_class=dlsym(RTLD_DEFAULT,"wl_resource_get_class");
    s.get_id=dlsym(RTLD_DEFAULT,"wl_resource_get_id");
    s.get_client=dlsym(RTLD_DEFAULT,"wl_resource_get_client");
    s.credentials=dlsym(RTLD_DEFAULT,"wl_client_get_credentials");
    s.timeline=timeline;
    if (!display || !add_log || !s.get_class || !s.get_client || !s.credentials ||
        (timeline && !s.get_id)) return 1;
    if (!add_log(display,record,&s)) return 1;
    fprintf(stderr,"qa-route observer ready\n");
    return 0;
}

#ifdef RSHELL_ROUTE_PILOT
/* The local executable owns this scratch display and uses socketpairs only.
 * No ordinary Wayland client/session is connected in this build. */
int rshell_route_attach_for_pilot(struct wl_display *display) { return attach(display,false); }
int rshell_route_attach_frame_pilot(struct wl_display *display) { return attach(display,true); }
#else
static bool var(const char *key,const char *value) {
    const char *sval=getenv(key);
    return sval && !strcmp(sval,value);
}
static bool private_dir(const char *path) {
    struct stat st;
    return path && !lstat(path,&st) && S_ISDIR(st.st_mode) && (st.st_mode&0777)==0700
        && st.st_uid==geteuid();
}
static bool private_hosted_lab(void) {
    const char *home=getenv("HOME"), *runtime=getenv("XDG_RUNTIME_DIR");
    if (geteuid()==0 || !var("RSHELL_QA_ROUTE_TRACE","1") ||
        !var("GITHUB_ACTIONS","true") || !var("RUNNER_ENVIRONMENT","github-hosted") ||
        !var("WLR_BACKENDS","headless") || !var("WLR_LIBINPUT_NO_DEVICES","1") ||
        !var("WLR_RENDERER","pixman") || getenv("WAYLAND_SOCKET") ||
        !var("WAYLAND_DISPLAY","rshell-lab-unbound") || !home || !runtime ||
        strncmp(home,"/tmp/rs-ui-",11) || !home[11] || strchr(home+11,'/') ||
        !private_dir(home) || !private_dir(runtime)) return false;
    size_t n=strlen(home);
    return !strncmp(runtime,home,n) && !strcmp(runtime+n,"/r");
}
struct wl_display *wl_display_create(void) {
    struct wl_display *(*create)(void)=dlsym(RTLD_NEXT,"wl_display_create");
    struct wl_display *display=create?create():NULL;
    if (display && private_hosted_lab() && attach(display,var("RSHELL_QA_FRAME_TRACE","1")))
        fprintf(stderr,"qa-route observer unavailable\n");
    return display;
}
#endif
