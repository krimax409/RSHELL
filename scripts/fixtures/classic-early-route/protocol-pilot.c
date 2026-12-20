/* A tiny real libwayland server with private socketpair clients, not Sway and
 * not RSHELL. Fake presentation boundaries test the classifier only. */
#define _GNU_SOURCE
#include "server-abi.h"
#include <assert.h>
#include <errno.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static const struct wl_interface dummy_layer={"zwlr_layer_surface_v1",1,0,NULL,0,NULL};
static const struct wl_interface *layer_args[]={&dummy_layer,&wl_surface_interface,&wl_output_interface,NULL,NULL};
static const struct wl_message layer_req[]={{"get_layer_surface","no?ous",layer_args}};
static const struct wl_interface layer_shell={"zwlr_layer_shell_v1",1,1,layer_req,0,NULL};
static const struct wl_message key_req[]={{"key","uuu",NULL}};
static const struct wl_interface vk={"zwp_virtual_keyboard_v1",1,1,key_req,0,NULL};

struct pilot {
    struct wl_display *display;
    struct wl_resource *keyboard, *old, *menu, *focused;
    uint32_t serial;
    const struct wl_interface *layer;
};
static void receive_layer(struct wl_client *c, struct wl_resource *r, uint32_t new_id,
                          struct wl_resource *surface, struct wl_resource *output,
                          uint32_t layer, const char *name) {
    (void)r; (void)surface; (void)output; (void)layer; (void)name;
    assert(wl_resource_create(c,&dummy_layer,1,new_id));
}
static const struct {
    void (*layer)(struct wl_client *,struct wl_resource *,uint32_t,struct wl_resource *,
                  struct wl_resource *,uint32_t,const char *);
} layer_impl={receive_layer};
static void receive_key(struct wl_client *c,struct wl_resource *r,uint32_t stamp,
                        uint32_t key,uint32_t state) {
    (void)c;
    struct pilot *p=wl_resource_get_user_data(r);
    assert(p);
    if (key==ROUTE_KEY_F10 || !p->focused) return;
    union wl_argument a[4]={{.u=++p->serial},{.u=stamp},{.u=key},{.u=state}};
    wl_resource_post_event_array(p->keyboard,3,a);
}
static const struct {
    void (*key)(struct wl_client *,struct wl_resource *,uint32_t,uint32_t,uint32_t);
} key_impl={receive_key};

static uint64_t ns(void) {
    struct timespec t;
    assert(clock_gettime(CLOCK_MONOTONIC,&t)==0);
    return (uint64_t)t.tv_sec*UINT64_C(1000000000)+(unsigned)t.tv_nsec;
}
static void until(uint64_t deadline) {
    struct timespec t={.tv_sec=(time_t)(deadline/UINT64_C(1000000000)),
                       .tv_nsec=(long)(deadline%UINT64_C(1000000000))};
    int rc;
    do { rc=clock_nanosleep(CLOCK_MONOTONIC,TIMER_ABSTIME,&t,NULL); } while (rc==EINTR);
    assert(!rc);
}
static void send_request(struct pilot *p, int fd, const uint32_t *words, size_t count) {
    size_t size=count*sizeof(*words);
    assert(send(fd,words,size,0)==(ssize_t)size);
    assert(wl_event_loop_dispatch(wl_display_get_event_loop(p->display),50)>=0);
}
static void layer_for(struct pilot *p, int fd, uint32_t next, uint32_t surface, const char *name) {
    uint32_t words[24]={0};
    size_t len=strlen(name)+1;
    size_t count=7+(len+3)/4;
    assert(count <= sizeof(words)/sizeof(words[0]));
    words[0]=2; words[1]=(uint32_t)(count*4)<<16;
    words[2]=next; words[3]=surface; words[4]=0; words[5]=3; words[6]=(uint32_t)len;
    memcpy(words+7,name,len);
    send_request(p,fd,words,count);
}
static void send_key(struct pilot *p,int fd,uint32_t code) {
    uint32_t request[5]={2,20u<<16,(uint32_t)(ns()/UINT64_C(1000000)),code,1};
    send_request(p,fd,request,5);
}
static void set_focus(struct pilot *p,struct wl_resource *target) {
    if (p->focused) {
        union wl_argument leave[2]={{.u=++p->serial},{.o=(struct wl_object *)p->focused}};
        wl_resource_post_event_array(p->keyboard,2,leave);
    }
    struct wl_array keys={0};
    union wl_argument enter[3]={{.u=++p->serial},{.o=(struct wl_object *)target},{.a=&keys}};
    wl_resource_post_event_array(p->keyboard,1,enter);
    p->focused=target;
}
static void prove_wire(struct pilot *p,int fd,unsigned which,unsigned expected) {
    wl_display_flush_clients(p->display);
    uint32_t data[1024];
    ssize_t got=recv(fd,data,sizeof(data),MSG_DONTWAIT);
    assert(got>0 && got%4==0);
    size_t pos=0, size=(size_t)got/4;
    unsigned current=0, keys=0;
    while (pos<size) {
        assert(pos+2<=size && data[pos]==5);
        uint32_t header=data[pos+1];
        size_t count=(header>>16)/4;
        assert(count>=2 && pos+count<=size);
        unsigned opcode=header&UINT32_C(65535);
        if (opcode==1) {
            assert(count>=5);
            current=data[pos+3];
        } else if (opcode==2) {
            assert(count==4);
            current=0;
        } else if (opcode==3) {
            assert(count==6 && data[pos+4]==ROUTE_KEY_T && data[pos+5]==1);
            assert(current==expected);
            ++keys;
        } else assert(!"unexpected private fixture opcode");
        pos+=count;
    }
    assert(keys==1);
    fprintf(stderr,"qa-wire sample=%u surface=%u exact_test_key=1\n",which,expected);
}

int main(void) {
    struct pilot p={.layer=&layer_shell};
    p.display=wl_display_create();
    assert(p.display && !rshell_route_attach_for_pilot(p.display));
    int app[2], input[2];
    assert(socketpair(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0,app)==0);
    assert(socketpair(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC,0,input)==0);
    struct wl_client *owner=wl_client_create(p.display,app[0]);
    struct wl_client *injector=wl_client_create(p.display,input[0]);
    assert(owner && injector);
    struct wl_resource *layers=wl_resource_create(owner,p.layer,1,2);
    p.old=wl_resource_create(owner,&wl_surface_interface,1,3);
    p.menu=wl_resource_create(owner,&wl_surface_interface,1,4);
    p.keyboard=wl_resource_create(owner,&wl_keyboard_interface,1,5);
    struct wl_resource *keyboard=wl_resource_create(injector,&vk,1,2);
    assert(layers && p.old && p.menu && p.keyboard && keyboard);
    wl_resource_set_implementation(layers,&layer_impl,&p,NULL);
    wl_resource_set_implementation(keyboard,&key_impl,&p,NULL);
    layer_for(&p,app[1],6,3,"rshell-bar");
    layer_for(&p,app[1],7,4,"rshell-start-menu");

    const unsigned offsets_ms[]={1,6,16};
    for (unsigned i=0;i<3;++i) {
        unsigned offset=offsets_ms[i];
        set_focus(&p,p.old);
        uint64_t anchor=ns();
        send_key(&p,input[1],ROUTE_KEY_F10);
        if (offset<4) {
            until(anchor+offset*UINT64_C(1000000));
            send_key(&p,input[1],ROUTE_KEY_T);
        }
        until(anchor+UINT64_C(4000000));
        set_focus(&p,p.menu);
        if (offset>=4 && offset<10) {
            until(anchor+offset*UINT64_C(1000000));
            send_key(&p,input[1],ROUTE_KEY_T);
        }
        until(anchor+UINT64_C(10000000));
        fprintf(stderr,"qa-pilot synthetic_present sample=%u ns=%" PRIu64 "\n",i+1,ns());
        if (offset>=10) {
            until(anchor+offset*UINT64_C(1000000));
            send_key(&p,input[1],ROUTE_KEY_T);
        }
        prove_wire(&p,app[1],i+1,offset<4?3:4);
    }
    close(app[1]); close(input[1]);
    wl_display_destroy_clients(p.display);
    wl_display_destroy(p.display);
}
