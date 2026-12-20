/* Private real libwayland server/resource pilot. Simulated presentation events
 * verify feedback/child/parent joining; this is not a timing test of RSHELL. */
#define _GNU_SOURCE
#include "server-abi.h"
#include <assert.h>
#include <inttypes.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

extern const struct wl_interface wl_subcompositor_interface, wl_subsurface_interface;
static const struct wl_interface dummy_layer={"zwlr_layer_surface_v1",1,0,NULL,0,NULL};
static const struct wl_interface *layer_args[]={&dummy_layer,&wl_surface_interface,&wl_output_interface,NULL,NULL};
static const struct wl_message layer_req[]={{"get_layer_surface","no?ous",layer_args}};
static const struct wl_interface layer_shell={"zwlr_layer_shell_v1",1,1,layer_req,0,NULL};
static const struct wl_interface *sync_args[]={&wl_output_interface};
static const struct wl_message fb_events[]={
    {"sync_output","o",sync_args},{"presented","uuuuuuu",NULL},{"discarded","",NULL}
};
static const struct wl_interface feedback={"wp_presentation_feedback",1,0,NULL,3,fb_events};
static const struct wl_interface *present_args[]={&wl_surface_interface,&feedback};
static const struct wl_message present_requests[]={{"destroy","",NULL},{"feedback","on",present_args}};
static const struct wl_interface present={"wp_presentation",1,2,present_requests,0,NULL};

static struct wl_resource *new_feedback;
static void handle_layer(struct wl_client *c, struct wl_resource *r, uint32_t id,
                         struct wl_resource *surface, struct wl_resource *output,
                         uint32_t layer, const char *name) {
    (void)r;(void)surface;(void)output;(void)layer;(void)name;
    assert(wl_resource_create(c,&dummy_layer,1,id));
}
static void handle_sub(struct wl_client *c,struct wl_resource *r,uint32_t id,
                       struct wl_resource *child,struct wl_resource *parent) {
    (void)r;(void)child;(void)parent;
    assert(wl_resource_create(c,&wl_subsurface_interface,1,id));
}
static void handle_feedback(struct wl_client *c,struct wl_resource *r,struct wl_resource *surface,
                            uint32_t id) {
    (void)r;(void)surface;
    new_feedback=wl_resource_create(c,&feedback,1,id);
    assert(new_feedback);
}
static void handle_commit(struct wl_client *c,struct wl_resource *r) { (void)c;(void)r; }
static const struct {
    void (*layer)(struct wl_client *,struct wl_resource *,uint32_t,struct wl_resource *,
                  struct wl_resource *,uint32_t,const char *);
} layer_impl={handle_layer};
static const struct {
    void (*destroy)(struct wl_client *,struct wl_resource *);
    void (*sub)(struct wl_client *,struct wl_resource *,uint32_t,struct wl_resource *,struct wl_resource *);
} sub_impl={.sub=handle_sub};
static const struct {
    void (*destroy)(struct wl_client *,struct wl_resource *);
    void (*feedback)(struct wl_client *,struct wl_resource *,struct wl_resource *,uint32_t);
} presentation_impl={.feedback=handle_feedback};
static const struct {
    void (*before_commit[6])(void);
    void (*commit)(struct wl_client *,struct wl_resource *);
} surface_impl={.commit=handle_commit};

static void request(struct wl_display *d,int fd,const uint32_t *words,size_t count) {
    size_t size=count*sizeof(*words);
    assert(send(fd,words,size,0)==(ssize_t)size);
    assert(wl_event_loop_dispatch(wl_display_get_event_loop(d),50)>=0);
}
static void commit(struct wl_display *d,int fd,uint32_t surface) {
    uint32_t words[2]={surface,(8u<<16)|6u};
    request(d,fd,words,2);
}
static void link_layer(struct wl_display *d,int fd) {
    uint32_t words[24]={0};
    const char name[]="rshell-start-menu";
    size_t count=7+(sizeof(name)+3)/4;
    words[0]=2; words[1]=(uint32_t)(count*4)<<16;
    words[2]=7; words[3]=3; words[5]=3; words[6]=(uint32_t)sizeof(name);
    memcpy(words+7,name,sizeof(name));
    request(d,fd,words,count);
}
static void frame_round(struct wl_display *d,int fd,uint32_t id) {
    uint32_t words[4]={6,(16u<<16)|1u,4,id};
    request(d,fd,words,4);
    assert(new_feedback);
    commit(d,fd,4);
    commit(d,fd,3);
    struct timespec at;
    assert(clock_gettime(CLOCK_MONOTONIC,&at)==0);
    uint64_t sec=(uint64_t)at.tv_sec;
    union wl_argument a[7]={{.u=(uint32_t)(sec>>32)},{.u=(uint32_t)sec},{.u=(uint32_t)at.tv_nsec},
        {.u=16666667},{.u=0},{.u=id},{.u=0}};
    wl_resource_post_event_array(new_feedback,1,a);
    wl_display_flush_clients(d);
    uint32_t wire[10]={0};
    assert(recv(fd,wire,sizeof(wire),MSG_DONTWAIT)==36);
    assert(wire[0]==id && wire[1]==((36u<<16)|1u) && wire[7]==id);
    uint64_t ns=sec*UINT64_C(1000000000)+(unsigned)at.tv_nsec;
    fprintf(stderr,"qa-timeline synthetic_present feedback=%" PRIu32 " ns=%" PRIu64 "\n",id,ns);
    new_feedback=NULL;
}

int main(void) {
    struct wl_display *d=wl_display_create();
    assert(d && !rshell_route_attach_frame_pilot(d));
    int fd[2];
    assert(socketpair(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0,fd)==0);
    struct wl_client *c=wl_client_create(d,fd[0]);
    assert(c);
    struct wl_resource *layer=wl_resource_create(c,&layer_shell,1,2);
    struct wl_resource *parent=wl_resource_create(c,&wl_surface_interface,1,3);
    struct wl_resource *panel=wl_resource_create(c,&wl_surface_interface,1,4);
    struct wl_resource *sub=wl_resource_create(c,&wl_subcompositor_interface,1,5);
    struct wl_resource *p=wl_resource_create(c,&present,1,6);
    assert(layer&&parent&&panel&&sub&&p);
    wl_resource_set_implementation(layer,&layer_impl,NULL,NULL);
    wl_resource_set_implementation(parent,&surface_impl,NULL,NULL);
    wl_resource_set_implementation(panel,&surface_impl,NULL,NULL);
    wl_resource_set_implementation(sub,&sub_impl,NULL,NULL);
    wl_resource_set_implementation(p,&presentation_impl,NULL,NULL);
    link_layer(d,fd[1]);
    uint32_t subreq[5]={5,(20u<<16)|1u,8,4,3};
    request(d,fd[1],subreq,5);
    commit(d,fd[1],3); /* null configure request, not the presented content */
    frame_round(d,fd[1],9);
    frame_round(d,fd[1],10);
    close(fd[1]);
    wl_display_destroy_clients(d);
    wl_display_destroy(d);
}
