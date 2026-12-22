#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::{cell::RefCell, collections::HashMap, fs, path::PathBuf, process::Command, ptr, sync::{Arc, mpsc::{self, Receiver, Sender}, atomic::{AtomicBool, AtomicU32, Ordering}}, thread, time::Duration};
use eframe::egui;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::{core::{Interface, Result}, Win32::{
 Foundation::{CloseHandle, HWND, WPARAM, LPARAM, LRESULT, HINSTANCE},
 Media::Audio::{eMultimedia,eRender,IAudioSessionControl,IAudioSessionControl2,IAudioSessionManager2,IMMDeviceEnumerator,ISimpleAudioVolume,MMDeviceEnumerator},
 System::Com::{CoCreateInstance,CoInitializeEx,CoUninitialize,CoTaskMemFree,CLSCTX_ALL,COINIT_APARTMENTTHREADED,COINIT_MULTITHREADED},
 System::Threading::{OpenProcess,WaitForSingleObject,PROCESS_SYNCHRONIZE,INFINITE},
 UI::{Input::KeyboardAndMouse::{GetAsyncKeyState,MOD_ALT,MOD_CONTROL,MOD_SHIFT,MOD_WIN,VK_CAPITAL,VK_F9,VK_CONTROL,VK_MENU,VK_SHIFT,VK_LWIN,VK_RWIN},WindowsAndMessaging::{KBDLLHOOKSTRUCT,CallNextHookEx,DispatchMessageW,GetForegroundWindow,GetWindowTextW,GetWindowThreadProcessId,PeekMessageW,TranslateMessage,SetWindowsHookExW,UnhookWindowsHookEx,MSG,PM_REMOVE,WH_KEYBOARD_LL,WM_KEYDOWN,WM_KEYUP,WM_SYSKEYDOWN,WM_SYSKEYUP}},
}};
const MOD_ALT_FLAG:u32=MOD_ALT.0 as u32; const MOD_CONTROL_FLAG:u32=MOD_CONTROL.0 as u32; const MOD_SHIFT_FLAG:u32=MOD_SHIFT.0 as u32; const MOD_WIN_FLAG:u32=MOD_WIN.0 as u32; const MOD_MASK:u32=MOD_ALT_FLAG|MOD_CONTROL_FLAG|MOD_SHIFT_FLAG|MOD_WIN_FLAG;
struct SavedSession{volume:ISimpleAudioVolume,original:f32,instance_id:String}
type Saved=HashMap<u32,Vec<SavedSession>>;
#[derive(Clone,Copy,PartialEq,Eq)] enum Mode{Reduce,Set}
#[derive(Clone,Copy)] struct Hotkey{vk:u32,mods:u32}
impl Hotkey{fn label(self)->String{let mut p:Vec<String>=Vec::new();if self.mods&MOD_CONTROL_FLAG!=0{p.push("Ctrl".into())}if self.mods&MOD_ALT_FLAG!=0{p.push("Alt".into())}if self.mods&MOD_SHIFT_FLAG!=0{p.push("Shift".into())}if self.mods&MOD_WIN_FLAG!=0{p.push("Win".into())}p.push(match self.vk{0x14=>"Caps Lock".into(),0x70..=0x7b=>format!("F{}",self.vk-0x6f),0x41..=0x5a=>char::from_u32(self.vk).unwrap().to_string(),_=>format!("Key 0x{:02X}",self.vk)});p.join("+")}}
#[derive(Clone,Copy,PartialEq,Eq)] enum CloseChoice{Ask,Tray,Exit}
struct Settings{hotkey:Hotkey,close:CloseChoice}
fn recovery_path()->PathBuf{path().with_file_name("recovery.ini")}
fn path()->PathBuf{std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("AppVolumeToggle").join("settings.ini")}
fn load()->Settings{let mut s=Settings{hotkey:Hotkey{vk:VK_F9.0 as u32,mods:0},close:CloseChoice::Ask};if let Ok(t)=fs::read_to_string(path()){for l in t.lines(){let mut x=l.splitn(2,'=');match(x.next(),x.next()){(Some("vk"),Some(v))=>if let Ok(n)=v.parse(){s.hotkey.vk=n},(Some("mods"),Some(v))=>if let Ok(n)=v.parse::<u32>(){s.hotkey.mods=n&MOD_MASK},(Some("close"),Some("tray"))=>s.close=CloseChoice::Tray,(Some("close"),Some("exit"))=>s.close=CloseChoice::Exit,_=>{}}}}s}
fn save(s:&Settings){let p=path();if let Some(d)=p.parent(){let _=fs::create_dir_all(d);}let c=match s.close{CloseChoice::Ask=>"ask",CloseChoice::Tray=>"tray",CloseChoice::Exit=>"exit"};let _=fs::write(p,format!("vk={}\nmods={}\nclose={}\n",s.hotkey.vk,s.hotkey.mods,c));}
fn persist_recovery(saved:&Saved){
 let mut text=String::new();
 for entries in saved.values(){for entry in entries{text.push_str(&format!("{}|{:.8}\n",entry.instance_id,entry.original));}}
 let p=recovery_path();
 if text.is_empty(){let _=fs::remove_file(p);}else{if let Some(parent)=p.parent(){let _=fs::create_dir_all(parent);}let _=fs::write(p,text);}
}
fn recovery_records()->Vec<(String,f32)>{
 fs::read_to_string(recovery_path()).unwrap_or_default().lines().filter_map(|line|{
  let (id,value)=line.rsplit_once('|')?;let volume=value.parse::<f32>().ok()?;
  Some((id.to_string(),volume.clamp(0.0,1.0)))
 }).collect()
}
fn restore_recovery_file(){
 let records=recovery_records();if records.is_empty(){let _=fs::remove_file(recovery_path());return}
 if unsafe{CoInitializeEx(None,COINIT_MULTITHREADED).ok()}.is_err(){return}
 let result:Result<()>=(||unsafe{
  let e:IMMDeviceEnumerator=CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL)?;
  let d=e.GetDefaultAudioEndpoint(eRender,eMultimedia)?;
  let m:IAudioSessionManager2=d.Activate(CLSCTX_ALL,None)?;
  let list=m.GetSessionEnumerator()?;
  let mut active:HashMap<String,ISimpleAudioVolume>=HashMap::new();
  for i in 0..list.GetCount()?{
   let control:IAudioSessionControl=match list.GetSession(i){Ok(v)=>v,Err(_)=>continue};
   let control2:IAudioSessionControl2=match control.cast(){Ok(v)=>v,Err(_)=>continue};
   let id_ptr=match control2.GetSessionInstanceIdentifier(){Ok(v)=>v,Err(_)=>continue};
   let id=id_ptr.to_string().unwrap_or_default();
   CoTaskMemFree(Some(id_ptr.0 as _));
   if id.is_empty(){continue}
   let volume:ISimpleAudioVolume=match control.cast(){Ok(v)=>v,Err(_)=>continue};
   active.insert(id,volume);
  }
  for(id,original)in &records{if let Some(volume)=active.get(id){let _=volume.SetMasterVolume(*original,ptr::null());}}
  Ok(())
 })();
 unsafe{CoUninitialize();}
 if result.is_ok(){let _=fs::remove_file(recovery_path());}
}
fn recovery_helper(parent_pid:u32){
 unsafe{if let Ok(parent)=OpenProcess(PROCESS_SYNCHRONIZE,false,parent_pid){let _=WaitForSingleObject(parent,INFINITE);let _=CloseHandle(parent);}}
 thread::sleep(Duration::from_millis(200));
 restore_recovery_file();
}
fn launch_recovery_helper(){
 use std::os::windows::process::CommandExt;
 if let Ok(exe)=std::env::current_exe(){let _=Command::new(exe).arg("--recovery-helper").arg(std::process::id().to_string()).creation_flags(0x08000000).spawn();}
}
fn app_icon_image(size:u32)->image::RgbaImage{
 let mut img=image::RgbaImage::new(size,size);let s=size as f32;
 let round_rect=|x:f32,y:f32,l:f32,t:f32,r:f32,b:f32,rad:f32|{
  let cx=x.clamp(l+rad,r-rad);let cy=y.clamp(t+rad,b-rad);(x-cx)*(x-cx)+(y-cy)*(y-cy)<=rad*rad
 };
 let triangle=|px:f32,py:f32,ax:f32,ay:f32,bx:f32,by:f32,cx:f32,cy:f32|{
  let v0x=cx-ax;let v0y=cy-ay;let v1x=bx-ax;let v1y=by-ay;let v2x=px-ax;let v2y=py-ay;
  let dot00=v0x*v0x+v0y*v0y;let dot01=v0x*v1x+v0y*v1y;let dot02=v0x*v2x+v0y*v2y;let dot11=v1x*v1x+v1y*v1y;let dot12=v1x*v2x+v1y*v2y;
  let denom=dot00*dot11-dot01*dot01;if denom==0.0{return false}let inv=1.0/denom;let u=(dot11*dot02-dot01*dot12)*inv;let v=(dot00*dot12-dot01*dot02)*inv;u>=0.0&&v>=0.0&&u+v<=1.0
 };
 for y in 0..size{for x in 0..size{
  let px=x as f32+0.5;let py=y as f32+0.5;let nx=px/s;let ny=py/s;
  let mut color=image::Rgba([0,0,0,0]);
  if round_rect(px,py,s*0.03,s*0.03,s*0.97,s*0.97,s*0.20){color=image::Rgba([20,31,51,255]);}
  if round_rect(px,py,s*0.03,s*0.03,s*0.97,s*0.97,s*0.20)&&!round_rect(px,py,s*0.055,s*0.055,s*0.945,s*0.945,s*0.18){color=image::Rgba([59,78,105,255]);}
  let body=round_rect(px,py,s*0.17,s*0.405,s*0.34,s*0.595,s*0.035);
  let horn=triangle(nx,ny,0.31,0.405,0.52,0.245,0.52,0.755)||triangle(nx,ny,0.31,0.405,0.52,0.755,0.31,0.595);
  if body||horn{color=image::Rgba([240,245,252,255]);}
  let dx=nx-0.47;let dy=ny-0.50;let dist=(dx*dx+dy*dy).sqrt();let arc=dx>0.0&&dy.abs()<dx*0.78;
  if arc&&((dist-0.205).abs()<0.027){color=image::Rgba([114,177,255,255]);}
  if arc&&((dist-0.295).abs()<0.020){color=image::Rgba([65,143,255,255]);}
  if round_rect(px,py,s*0.515,s*0.685,s*0.89,s*0.865,s*0.09){color=image::Rgba([42,132,255,255]);}
  let kx=nx-0.79;let ky=ny-0.775;if kx*kx+ky*ky<0.071*0.071{color=image::Rgba([255,255,255,255]);}
  img.put_pixel(x,y,color);
 }}
 img
}
#[derive(Clone)] struct Target{pid:u32,title:String}
fn foreground()->Target{unsafe{let h:HWND=GetForegroundWindow();if h.0.is_null(){return Target{pid:0,title:String::new()}}let mut pid=0;GetWindowThreadProcessId(h,Some(&mut pid));let mut b=[0u16;512];let n=GetWindowTextW(h,&mut b);Target{pid,title:if n>0{String::from_utf16_lossy(&b[..n as usize])}else{String::new()}}}}
enum Cmd{Set(Hotkey),Stop}
static HOTKEY_VK:AtomicU32=AtomicU32::new(0x78);
static HOTKEY_MODS:AtomicU32=AtomicU32::new(0);
static HOTKEY_DOWN:AtomicBool=AtomicBool::new(false);
thread_local!{static HOTKEY_SENDER:RefCell<Option<Sender<Target>>>=const{RefCell::new(None)};}
unsafe extern "system" fn keyboard_proc(code:i32,wparam:WPARAM,lparam:LPARAM)->LRESULT{
 if code>=0{
  let k=*(lparam.0 as *const KBDLLHOOKSTRUCT);
  let vk=k.vkCode;
  if wparam.0==WM_KEYUP as usize||wparam.0==WM_SYSKEYUP as usize{
   if vk==HOTKEY_VK.load(Ordering::Relaxed){HOTKEY_DOWN.store(false,Ordering::Relaxed);}
  }else if wparam.0==WM_KEYDOWN as usize||wparam.0==WM_SYSKEYDOWN as usize{
   let mut mods=0u32;
   if GetAsyncKeyState(VK_CONTROL.0 as i32)<0{mods|=MOD_CONTROL_FLAG}
   if GetAsyncKeyState(VK_MENU.0 as i32)<0{mods|=MOD_ALT_FLAG}
   if GetAsyncKeyState(VK_SHIFT.0 as i32)<0{mods|=MOD_SHIFT_FLAG}
   if GetAsyncKeyState(VK_LWIN.0 as i32)<0||GetAsyncKeyState(VK_RWIN.0 as i32)<0{mods|=MOD_WIN_FLAG}
   if vk==HOTKEY_VK.load(Ordering::Relaxed)&&mods==HOTKEY_MODS.load(Ordering::Relaxed)&&!HOTKEY_DOWN.swap(true,Ordering::Relaxed){
    HOTKEY_SENDER.with(|sender|{if let Some(tx)=sender.borrow().as_ref(){let _=tx.send(foreground());}})
   }
  }
 }
 CallNextHookEx(None,code,wparam,lparam)
}
fn hotkeys(tx:Sender<Target>,rx:Receiver<Cmd>,h:Hotkey){
 HOTKEY_VK.store(h.vk,Ordering::Relaxed);HOTKEY_MODS.store(h.mods,Ordering::Relaxed);
 HOTKEY_SENDER.with(|sender|*sender.borrow_mut()=Some(tx));
 let hook=unsafe{SetWindowsHookExW(WH_KEYBOARD_LL,Some(keyboard_proc),HINSTANCE::default(),0)};
 let Ok(hook)=hook else{return};
 let mut m=MSG::default();
 loop{
  while let Ok(c)=rx.try_recv(){match c{Cmd::Stop=>{unsafe{let _=UnhookWindowsHookEx(hook);}HOTKEY_SENDER.with(|sender|*sender.borrow_mut()=None);return},Cmd::Set(n)=>{HOTKEY_VK.store(n.vk,Ordering::Relaxed);HOTKEY_MODS.store(n.mods,Ordering::Relaxed);HOTKEY_DOWN.store(false,Ordering::Relaxed);}}}
  unsafe{while PeekMessageW(&mut m,None,0,0,PM_REMOVE).as_bool(){let _=TranslateMessage(&m);let _=DispatchMessageW(&m);}}
  thread::sleep(Duration::from_millis(8));
 }
}
fn sessions(pid:u32)->Result<Vec<SavedSession>>{unsafe{
 let e:IMMDeviceEnumerator=CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL)?;
 let d=e.GetDefaultAudioEndpoint(eRender,eMultimedia)?;
 let m:IAudioSessionManager2=d.Activate(CLSCTX_ALL,None)?;
 let list=m.GetSessionEnumerator()?;let mut out=Vec::new();
 for i in 0..list.GetCount()?{
  let control:IAudioSessionControl=match list.GetSession(i){Ok(v)=>v,Err(_)=>continue};
  let control2:IAudioSessionControl2=match control.cast(){Ok(v)=>v,Err(_)=>continue};
  if control2.GetProcessId().ok()!=Some(pid){continue}
  let id_ptr=match control2.GetSessionInstanceIdentifier(){Ok(v)=>v,Err(_)=>continue};
  let instance_id=id_ptr.to_string().unwrap_or_default();
  CoTaskMemFree(Some(id_ptr.0 as _));
  if instance_id.is_empty(){continue}
  let volume:ISimpleAudioVolume=match control.cast(){Ok(v)=>v,Err(_)=>continue};
  if let Ok(original)=volume.GetMasterVolume(){out.push(SavedSession{volume,original:original.clamp(0.0,1.0),instance_id});}
 }
 Ok(out)
}}
struct App{rx:Receiver<Target>,cmd:Sender<Cmd>,saved:Saved,settings:Settings,mode:Mode,reduce:u32,target:u32,app:String,last_target:Option<Target>,locked_target:Option<Target>,status:String,capture:bool,dialog:bool,remember:bool,hide:bool,exit:bool,allow_close:bool,tray_rx:Receiver<()>,caps_was_down:bool,_tray:TrayIcon}
impl App{fn toggle(&mut self,t:Target){
 if t.pid==0{self.status="Could not identify focused app.".into();return}
 self.app=if t.title.is_empty(){format!("Process {}",t.pid)}else{t.title.clone()};
 if let Some(entries)=self.saved.remove(&t.pid){
  for entry in entries{unsafe{let _=entry.volume.SetMasterVolume(entry.original,ptr::null());}}
  persist_recovery(&self.saved);
  self.status="Original volume restored.".into();return
 }
 match sessions(t.pid){
  Ok(entries)if entries.is_empty()=>self.status="No active audio session found.".into(),
  Ok(entries)=>{
   self.saved.insert(t.pid,entries);
   persist_recovery(&self.saved);
   let mut changed=false;
   if let Some(entries)=self.saved.get(&t.pid){
    for entry in entries{
     let n=match self.mode{Mode::Reduce=>((entry.original*100.0*(100-self.reduce)as f32/100.0).floor())/100.0,Mode::Set=>self.target as f32/100.0};
     if unsafe{entry.volume.SetMasterVolume(n.clamp(0.0,1.0),ptr::null()).is_ok()}{changed=true;}
    }
   }
   if !changed{self.saved.remove(&t.pid);persist_recovery(&self.saved);self.status="Could not change the app volume.".into();}
   else{self.status="Volume adjusted. Press the shortcut again to restore.".into();}
  },
  Err(e)=>self.status=format!("Audio error: {e}")
 }
}
fn close_choice(&mut self,c:CloseChoice){if self.remember{self.settings.close=c;save(&self.settings)}self.dialog=false;match c{CloseChoice::Tray=>self.hide=true,CloseChoice::Exit=>{self.exit=true;self.allow_close=true},CloseChoice::Ask=>{}}}}
impl eframe::App for App{fn update(&mut self,ctx:&egui::Context,_:&mut eframe::Frame){if ctx.input(|i|i.viewport().close_requested()){if self.allow_close{self.allow_close=false;}else{ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);match self.settings.close{CloseChoice::Ask=>self.dialog=true,CloseChoice::Tray=>self.hide=true,CloseChoice::Exit=>{self.allow_close=true;self.exit=true}}}}while let Ok(t)=self.rx.try_recv(){self.last_target=Some(t.clone());let target=self.locked_target.clone().unwrap_or(t);self.toggle(target)}while self.tray_rx.try_recv().is_ok(){ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));ctx.send_viewport_cmd(egui::ViewportCommand::Focus);}if self.capture{let caps_down=unsafe{GetAsyncKeyState(VK_CAPITAL.0 as i32)<0};if caps_down&&!self.caps_was_down{let mut mods=0;if unsafe{GetAsyncKeyState(VK_CONTROL.0 as i32)<0}{mods|=MOD_CONTROL_FLAG}if unsafe{GetAsyncKeyState(VK_MENU.0 as i32)<0}{mods|=MOD_ALT_FLAG}if unsafe{GetAsyncKeyState(VK_SHIFT.0 as i32)<0}{mods|=MOD_SHIFT_FLAG}if unsafe{GetAsyncKeyState(VK_LWIN.0 as i32)<0||GetAsyncKeyState(VK_RWIN.0 as i32)<0}{mods|=MOD_WIN_FLAG}let h=Hotkey{vk:VK_CAPITAL.0 as u32,mods};let _=self.cmd.send(Cmd::Set(h));self.settings.hotkey=h;save(&self.settings);self.capture=false;self.status="Shortcut updated.".into();}self.caps_was_down=caps_down;if self.capture{if let Some((key,_m))=ctx.input(|i|i.events.iter().find_map(|e|if let egui::Event::Key{key,pressed:true,repeat:false,..}=e{let vk=match key{egui::Key::A=>0x41,egui::Key::B=>0x42,egui::Key::C=>0x43,egui::Key::D=>0x44,egui::Key::E=>0x45,egui::Key::F=>0x46,egui::Key::G=>0x47,egui::Key::H=>0x48,egui::Key::I=>0x49,egui::Key::J=>0x4a,egui::Key::K=>0x4b,egui::Key::L=>0x4c,egui::Key::M=>0x4d,egui::Key::N=>0x4e,egui::Key::O=>0x4f,egui::Key::P=>0x50,egui::Key::Q=>0x51,egui::Key::R=>0x52,egui::Key::S=>0x53,egui::Key::T=>0x54,egui::Key::U=>0x55,egui::Key::V=>0x56,egui::Key::W=>0x57,egui::Key::X=>0x58,egui::Key::Y=>0x59,egui::Key::Z=>0x5a,egui::Key::F1=>0x70,egui::Key::F2=>0x71,egui::Key::F3=>0x72,egui::Key::F4=>0x73,egui::Key::F5=>0x74,egui::Key::F6=>0x75,egui::Key::F7=>0x76,egui::Key::F8=>0x77,egui::Key::F9=>0x78,egui::Key::F10=>0x79,egui::Key::F11=>0x7a,egui::Key::F12=>0x7b,_=>return None};Some((vk,i.modifiers))}else{None})){let mut mods=0;if unsafe{GetAsyncKeyState(VK_CONTROL.0 as i32)<0}{mods|=MOD_CONTROL_FLAG}if unsafe{GetAsyncKeyState(VK_MENU.0 as i32)<0}{mods|=MOD_ALT_FLAG}if unsafe{GetAsyncKeyState(VK_SHIFT.0 as i32)<0}{mods|=MOD_SHIFT_FLAG}if unsafe{GetAsyncKeyState(VK_LWIN.0 as i32)<0||GetAsyncKeyState(VK_RWIN.0 as i32)<0}{mods|=MOD_WIN_FLAG}let h=Hotkey{vk:key,mods};let _=self.cmd.send(Cmd::Set(h));self.settings.hotkey=h;save(&self.settings);self.capture=false;self.status="Shortcut updated.".into();}}}
egui::CentralPanel::default().show(ctx,|ui|{ui.heading("AppVolumeToggle");ui.label("Toggle the focused application audio volume.");ui.group(|ui|{
 ui.label("Last controlled application");ui.strong(&self.app);
 if let Some(t)=self.locked_target.clone(){
  ui.horizontal(|ui|{ui.label(format!("Locked to: {}",if t.title.is_empty(){format!("Process {}",t.pid)}else{t.title.clone()}));if ui.button("Unlock").clicked(){self.locked_target=None;self.status="Following the focused application.".into();}});
 }else if let Some(t)=self.last_target.clone(){
  ui.horizontal(|ui|{ui.label(format!("Last detected: {}",if t.title.is_empty(){format!("Process {}",t.pid)}else{t.title.clone()}));if ui.button("Lock this app").clicked(){self.locked_target=Some(t.clone());self.status=format!("Shortcut locked to {}.",if t.title.is_empty(){format!("Process {}",t.pid)}else{t.title.clone()});}});
 }else{ui.small("Press the shortcut once to detect an app, then lock it here.");}
 ui.label(&self.status);
});ui.label("Volume adjustment");ui.horizontal(|ui|{ui.selectable_value(&mut self.mode,Mode::Reduce,"Reduce by");ui.selectable_value(&mut self.mode,Mode::Set,"Set to");});match self.mode{Mode::Reduce=>{ui.add(egui::Slider::new(&mut self.reduce,1..=100).suffix("%").text("Reduction"));},Mode::Set=>{ui.add(egui::Slider::new(&mut self.target,0..=100).suffix("%").text("Target volume"));}}ui.separator();ui.horizontal(|ui|{ui.label("Global shortcut");if self.capture{ui.label("Press key combination…");if ui.button("Cancel").clicked(){self.capture=false}}else if ui.button(self.settings.hotkey.label()).clicked(){self.capture=true}});ui.horizontal(|ui|{ui.small("Keyboard shortcuts only. Press again to restore the previous volume.");ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{if ui.button("Exit").clicked(){self.allow_close=true;self.exit=true;}});});});
if self.dialog{egui::Window::new("Close AppVolumeToggle?").collapsible(false).resizable(false).show(ctx,|ui|{ui.label("Minimize to the system tray or exit?");ui.checkbox(&mut self.remember,"Don’t ask me again");ui.horizontal(|ui|{if ui.button("Minimize to tray").clicked(){self.close_choice(CloseChoice::Tray)}if ui.button("Exit").clicked(){self.close_choice(CloseChoice::Exit)}});});}if self.hide{self.hide=false;ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));}if self.exit{ctx.send_viewport_cmd(egui::ViewportCommand::Close);}ctx.request_repaint_after(Duration::from_millis(60));}
}
impl Drop for App{fn drop(&mut self){
 let _=self.cmd.send(Cmd::Stop);
 for(_,entries)in self.saved.drain(){for entry in entries{unsafe{let _=entry.volume.SetMasterVolume(entry.original,ptr::null());}}}
 let _=fs::remove_file(recovery_path());
}}
fn main(){
 let args:Vec<String>=std::env::args().collect();
 if args.len()==3&&args[1]=="--recovery-helper"{if let Ok(pid)=args[2].parse::<u32>(){recovery_helper(pid);}return}
 if let Err(e)=unsafe{CoInitializeEx(None,COINIT_APARTMENTTHREADED).ok()}{eprintln!("{e}");return}launch_recovery_helper();let s=load();let(tx,rx)=mpsc::channel();let(cmd,crx)=mpsc::channel();thread::spawn(move||hotkeys(tx,crx,s.hotkey));let icon_img=app_icon_image(32);let icon=match Icon::from_rgba(icon_img.into_raw(),32,32){Ok(i)=>i,Err(e)=>{eprintln!("{e}");unsafe{CoUninitialize()};return}};let(tray_tx,tray_rx)=mpsc::channel();let tray=match TrayIconBuilder::new().with_tooltip("AppVolumeToggle").with_icon(icon).build(){Ok(t)=>t,Err(e)=>{eprintln!("{e}");unsafe{CoUninitialize()};return}};let window_icon_img=app_icon_image(64);let window_icon=egui::IconData{rgba:window_icon_img.into_raw(),width:64,height:64};
 let options=eframe::NativeOptions{viewport:egui::ViewportBuilder::default().with_inner_size([440.0,390.0]).with_min_inner_size([380.0,340.0]).with_icon(Arc::new(window_icon)),..Default::default()};let result=eframe::run_native("AppVolumeToggle",options,Box::new(move|cc|{let wake=cc.egui_ctx.clone();TrayIconEvent::set_event_handler(Some(move|e|{let open=matches!(e,tray_icon::TrayIconEvent::DoubleClick{button:tray_icon::MouseButton::Left,..}|tray_icon::TrayIconEvent::Click{button:tray_icon::MouseButton::Left,button_state:tray_icon::MouseButtonState::Up,..});if open{let _=tray_tx.send(());wake.request_repaint();}}));Ok(Box::new(App{rx,cmd,saved:HashMap::new(),settings:s,mode:Mode::Reduce,reduce:50,target:30,app:"Waiting for shortcut…".into(),last_target:None,locked_target:None,status:"Use the global shortcut while an app is focused.".into(),capture:false,dialog:false,remember:false,hide:false,exit:false,allow_close:false,tray_rx,caps_was_down:false,_tray:tray}))}));unsafe{CoUninitialize()}if let Err(e)=result{eprintln!("{e}")}}