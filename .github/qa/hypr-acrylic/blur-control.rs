use std::{io::Write,os::fd::AsFd};
use wayland_client::{Connection,Dispatch,QueueHandle,delegate_noop,
 globals::{GlobalListContents,registry_queue_init},
 protocol::{wl_buffer,wl_compositor,wl_registry,wl_shm,wl_shm_pool,wl_surface}};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1 as shell,zwlr_layer_surface_v1 as role};

#[derive(Default)]
struct State { size: Option<(u32,u32)>, closed: bool }
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
 fn event(_: &mut Self,_: &wl_registry::WlRegistry,_: wl_registry::Event,_: &GlobalListContents,_: &Connection,_: &QueueHandle<Self>) {}
}
impl Dispatch<role::ZwlrLayerSurfaceV1,()> for State {
 fn event(s: &mut Self,r:&role::ZwlrLayerSurfaceV1,e:role::Event,_:&(),_:&Connection,_:&QueueHandle<Self>){
  match e {
   role::Event::Configure{serial,width,height}=>{r.ack_configure(serial);s.size=Some((width,height));}
   role::Event::Closed=>s.closed=true,
   _=>{}
  }
 }
}
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore shell::ZwlrLayerShellV1);
fn main()->Result<(),Box<dyn std::error::Error>>{
 let ns=std::env::args().nth(1).ok_or("choose blur control namespace")?;
 if !matches!(ns.as_str(),"rshell-blur-control-on"|"rshell-blur-control-off"){return Err("unexpected namespace".into())}
 let conn=Connection::connect_to_env()?;
 let (globals,mut q)=registry_queue_init::<State>(&conn)?;
 let h=q.handle();
 let comp:wl_compositor::WlCompositor=globals.bind(&h,1..=4,())?;
 let shm:wl_shm::WlShm=globals.bind(&h,1..=1,())?;
 let shell:shell::ZwlrLayerShellV1=globals.bind(&h,1..=4,())?;
 let surface=comp.create_surface(&h,());
 let role=shell.get_layer_surface(&surface,None,shell::Layer::Overlay,ns,&h,());
 role.set_size(640,420);
 role.set_exclusive_zone(-1);
 surface.commit();
 let mut state=State::default();
 while state.size.is_none()&&!state.closed {q.blocking_dispatch(&mut state)?;}
 let (w,hg)=state.size.ok_or("closed before configure")?;
 if (w,hg)!=(640,420){return Err("unexpected control geometry".into())}
 let path=std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR")?).join(format!("control-shm-{}",std::process::id()));
 let mut file=std::fs::OpenOptions::new().create_new(true).read(true).write(true).open(&path)?;
 std::fs::remove_file(path)?;
 let bytes=vec![0xb3000000u32;(w*hg) as usize];
 for row in bytes.chunks_exact(w as usize){
  let packed:Vec<u8>=row.iter().flat_map(|x|x.to_ne_bytes()).collect();
  file.write_all(&packed)?;
 }
 let pool=shm.create_pool(file.as_fd(),(w*hg*4) as i32,&h,());
 let buf=pool.create_buffer(0,w as i32,hg as i32,(w*4) as i32,wl_shm::Format::Argb8888,&h,());
 surface.attach(Some(&buf),0,0);
 surface.damage(0,0,w as i32,hg as i32);
 surface.commit();
 q.roundtrip(&mut state)?;
 println!("control-committed");
 while !state.closed {q.blocking_dispatch(&mut state)?;}
 Ok(())
}
