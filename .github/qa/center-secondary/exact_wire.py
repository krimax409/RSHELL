#!/usr/bin/env python3
"""Build a guarded server-only text-input-v3 acceptance upper-bound observer."""
from pathlib import Path
import argparse

PROBE = r'''
static void exact_ime(struct probe *p, enum wl_protocol_logger_type direction,
                      const struct wl_protocol_logger_message *log) {
    const char *method = log->message->name;
    const union wl_argument *a = log->arguments;
    if (direction == WL_PROTOCOL_LOGGER_EVENT) {
        if (!strcmp(method,"enter") && log->arguments_count==1 && a) {
            struct labelled *l=label(p,a[0].o,false);
            if (!l || l->role!=ROLE_MENU) return;
            p->ime_wire=log->resource;
            p->ime_surface=a[0].o;
            p->ime_t_ns=0;
        } else if (!strcmp(method,"leave") && p->ime_wire==log->resource) {
            p->ime_wire=NULL; p->ime_surface=NULL; p->ime_t_ns=0;
        }
        return;
    }
    if (direction!=WL_PROTOCOL_LOGGER_REQUEST || p->ime_wire!=log->resource) return;
    if (!strcmp(method,"disable") || !strcmp(method,"destroy")) {
        p->ime_t_ns=0;
        if (!strcmp(method,"destroy")) { p->ime_wire=NULL; p->ime_surface=NULL; }
        return;
    }
    if (!p->ime_surface || p->ime_surface!=p->t_surface || !p->t_delivery_ns) return;
    if (!strcmp(method,"set_surrounding_text") && log->arguments_count==3 && a) {
        /* Do not record user strings. Accept only the known one-character fixture. */
        p->ime_t_ns=(a[0].s && a[0].s[0]=='t' && !a[0].s[1] &&
                     a[1].i==1 && a[2].i==1) ? now_ns() : 0;
    } else if (!strcmp(method,"commit") && p->ime_t_ns>=p->t_delivery_ns) {
        const struct labelled *l=label(p,p->ime_surface,false);
        uint64_t ns=now_ns();
        if (l && l->role==ROLE_MENU && client_pid(p,log->resource)==p->t_pid &&
                ns>=p->ime_t_ns && ns-p->t_delivery_ns<=UINT64_C(500000000)) {
            fprintf(stderr,"qa-wire-t stamp=%" PRIu32 " pid=%ld id=%u set_ns=%" PRIu64 " commit_ns=%" PRIu64 "\n",
                    p->key_stamp,(long)p->t_pid,l->number,p->ime_t_ns,ns);
        }
        p->ime_t_ns=0;
    }
}
'''


def extend(src):
    def replace(before, after):
        nonlocal src
        if src.count(before) != 1:
            raise ValueError(f"unmatched source: {before.splitlines()[0]}")
        src = src.replace(before,after,1)
    replace("    bool armed, timeline;", """    bool armed, timeline;
    struct wl_resource *ime_wire;
    const struct wl_object *ime_surface, *t_surface;
    pid_t t_pid;
    uint64_t ime_t_ns, t_delivery_ns;""")
    replace("static void record(void *user", PROBE+"\nstatic void record(void *user")
    replace("    if (!kind) return;", '''    if (!kind) return;
    if (p->timeline && !strcmp(kind,"zwp_text_input_v3")) {
        exact_ime(p,direction,log);
        return;
    }''')
    replace("                p->armed=false;", """                p->armed=false;
                p->t_surface=NULL; p->t_delivery_ns=0; p->ime_t_ns=0;""")
    replace("    struct labelled *l = label(p, token, false);", """    if (p->ime_surface==token) { p->ime_surface=NULL; p->ime_t_ns=0; }
    if (p->t_surface==token) { p->t_surface=NULL; p->t_delivery_ns=0; }
    struct labelled *l = label(p, token, false);""")
    replace('        fprintf(stderr,"qa-route delivery stamp=', '''        if (l && l->role==ROLE_MENU) {
            p->t_surface=f->surface;
            p->t_pid=client_pid(p,log->resource);
            p->t_delivery_ns=n;
        }
        fprintf(stderr,"qa-route delivery stamp=''')
    return src


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("v5_observer", type=Path)
    p.add_argument("out", type=Path)
    args = p.parse_args()
    with args.out.open("x") as f:
        f.write(extend(args.v5_observer.read_text()))
