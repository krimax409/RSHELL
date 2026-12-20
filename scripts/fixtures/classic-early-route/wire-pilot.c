#define RSHELL_ROUTE_PILOT 1
#include "exact_wire.c"
#include <assert.h>
static struct wl_client *get_client(struct wl_resource *r) {
    return (struct wl_client *)r;
}
static void credentials(struct wl_client *cl, pid_t *pid, uid_t *uid, gid_t *gid) {
    (void)cl; (void)uid; (void)gid; *pid=7;
}
static void test(struct probe *p, bool old, bool wrong_value, bool overwrite, bool leave) {
    int resource=0, surface=0;
    struct wl_resource *wire=(struct wl_resource *)&resource;
    const struct wl_object *obj=(const struct wl_object *)&surface;
    struct labelled *l=label(p,obj,true);
    l->role=old ? ROLE_BAR : ROLE_MENU;
    p->t_surface=obj; p->t_pid=7; p->t_delivery_ns=now_ns(); p->key_stamp=1;
    struct wl_message m={0};
    union wl_argument a[3] = {0};
    struct wl_protocol_logger_message log={.resource=wire,.message=&m,.arguments=a};
    m.name="enter"; log.arguments_count=1; a[0].o=(struct wl_object *)obj;
    exact_ime(p,WL_PROTOCOL_LOGGER_EVENT,&log);
    m.name="set_surrounding_text"; log.arguments_count=3;
    a[0].s=wrong_value ? "tx" : "t"; a[1].i=1; a[2].i=1;
    exact_ime(p,WL_PROTOCOL_LOGGER_REQUEST,&log);
    if (overwrite) {
        a[0].s="";
        exact_ime(p,WL_PROTOCOL_LOGGER_REQUEST,&log);
    }
    if (leave) {
        m.name="leave";
        exact_ime(p,WL_PROTOCOL_LOGGER_EVENT,&log);
    }
    m.name="commit"; log.arguments_count=0;
    exact_ime(p,WL_PROTOCOL_LOGGER_REQUEST,&log);
    assert(p->ime_t_ns==0);
}
int main(void) {
    const struct probe p={.get_client=get_client,.credentials=credentials};
    struct probe q=p; test(&q, false,false,false,false);
    q=p; test(&q, true,false,false,false);
    q=p; test(&q, false,true,false,false);
    q=p; test(&q, false,false,true,false);
    q=p; test(&q, false,false,false,true);
    return 0;
}
