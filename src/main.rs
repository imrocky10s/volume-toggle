#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::{collections::HashMap, fs, path::PathBuf, ptr, sync::{mpsc::{self, Receiver, Sender}, atomic::{AtomicBool, AtomicU32, Ordering}}, thread, time::Duration};
use eframe::egui;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::{core::{Interface, Result}, Win32::{
 Foundation::{HWND, WPARAM, LPARAM, LRESULT, HINSTANCE},
 Media::Audio::{eMultimedia,eRender,IAudioSessionControl,IAudioSessionControl2,IAudioSessionManager2,IMMDeviceEnumerator,ISimpleAudioVolume,MMDeviceEnumerator},
 System::Com::{CoCreateInstance,CoInitializeEx,CoUninitialize,CLSCTX_ALL,COINIT_APARTMENTTHREADED},
 UI::{Input::KeyboardAndMouse::{GetAsyncKeyState,KBDLLHOOKSTRUCT,MOD_ALT,MOD_CONTROL,MOD_SHIFT,MOD_WIN,VK_CAPITAL,VK_F9,VK_CONTROL,VK_MENU,VK_SHIFT,VK_LWIN,VK_RWIN},WindowsAndMessaging::{CallNextHookEx,DispatchMessageW,GetForegroundWindow,GetWindowTextW,GetWindowThreadProcessId,PeekMessageW,TranslateMessage,SetWindowsHookExW,UnhookWindowsHookEx,MSG,PM_REMOVE,WH_KEYBOARD_LL,WM_KEYDOWN,WM_KEYUP,WM_SYSKEYDOWN,WM_SYSKEYUP}},
}};
const HOTKEY_ID:i32=1; const MOD_ALT_FLAG:u32=MOD_ALT.0 as u32; const MOD_CONTROL_FLAG:u32=MOD_CONTROL.0 as u32; const MOD_SHIFT_FLAG:u32=MOD_SHIFT.0 as u32; const MOD_WIN_FLAG:u32=MOD_WIN.0 as u32; const MOD_MASK:u32=MOD_ALT_FLAG|MOD_CONTROL_FLAG|MOD_SHIFT_FLAG|MOD_WIN_FLAG;
type Saved=HashMap<u32,Vec<(ISimpleAudioVolume,f32)>>;
#[derive(Clone,Copy,PartialEq,Eq)] enum Mode{Reduce,Set}
#[derive(Clone,Copy)] struct Hotkey{vk:u32,mods:u32}
impl Hotkey{fn label(self)->String{let mut p:Vec<String>=Vec::new();if self.mods&MOD_CONTROL_FLAG!=0{p.push("Ctrl".into())}if self.mods&MOD_ALT_FLAG!=0{p.push("Alt".into())}if self.mods&MOD_SHIFT_FLAG!=0{p.push("Shift".into())}if self.mods&MOD_WIN_FLAG!=0{p.push("Win".into())}p.push(match self.vk{0x14=>"Caps Lock".into(),0x70..=0x7b=>format!("F{}",self.vk-0x6f),0x41..=0x5a=>char::from_u32(self.vk).unwrap().to_string(),_=>format!("Key 0x{:02X}",self.vk)});p.join("+")}}
#[derive(Clone,Copy,PartialEq,Eq)] enum CloseChoice{Ask,Tray,Exit}
struct Settings{hotkey:Hotkey,close:CloseChoice}
fn path()->PathBuf{std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("AppVolumeToggle").join("settings.ini")}
fn load()->Settings{let mut s=Settings{hotkey:Hotkey{vk:VK_F9.0 as u32,mods:0},close:CloseChoice::Ask};if let Ok(t)=fs::read_to_string(path()){for l in t.lines(){let mut x=l.splitn(2,'=');match(x.next(),x.next()){(Some("vk"),Some(v))=>if let Ok(n)=v.parse(){s.hotkey.vk=n},(Some("mods"),Some(v))=>if let Ok(n)=v.parse::<u32>(){s.hotkey.mods=n&MOD_MASK},(Some("close"),Some("tray"))=>s.close=CloseChoice::Tray,(Some("close"),Some("exit"))=>s.close=CloseChoice::Exit,_=>{}}}}s}
fn save(s:&Settings){let p=path();if let Some(d)=p.parent(){let _=fs::create_dir_all(d);}let c=match s.close{CloseChoice::Ask=>"ask",CloseChoice::Tray=>"tray",CloseChoice::Exit=>"exit"};let _=fs::write(p,format!("vk={}\nmods={}\nclose={}\n",s.hotkey.vk,s.hotkey.mods,c));}
struct Target{pid:u32,title:String}
fn foreground()->Target{unsafe{let h:HWND=GetForegroundWindow();if h.0.is_null(){return Target{pid:0,title:String::new()}}let mut pid=0;GetWindowThreadProcessId(h,Some(&mut pid));let mut b=[0u16;512];let n=GetWindowTextW(h,&mut b);Target{pid,title:if n>0{String::from_utf16_lossy(&b[..n as usize])}else{String::new()}}}}
enum Cmd{Set(Hotkey),Stop}
static HOTKEY_VK:AtomicU32=AtomicU32::new(0x78);
static HOTKEY_MODS:AtomicU32=AtomicU32::new(0);
static HOTKEY_DOWN:AtomicBool=AtomicBool::new(false);
static mut HOTKEY_SENDER:Option<Sender<Target>>=None;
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
    if let Some(tx)=&HOTKEY_SENDER{let _=tx.send(foreground());}
   }
  }
 }
 CallNextHookEx(None,code,wparam,lparam)
}
fn hotkeys(tx:Sender<Target>,rx:Receiver<Cmd>,h:Hotkey){
 HOTKEY_VK.store(h.vk,Ordering::Relaxed);HOTKEY_MODS.store(h.mods,Ordering::Relaxed);
 unsafe{HOTKEY_SENDER=Some(tx);}
 let hook=unsafe{SetWindowsHookExW(WH_KEYBOARD_LL,Some(keyboard_proc),HINSTANCE::default(),0)};
 let Ok(hook)=hook else{return};
 let mut m=MSG::default();
 loop{
  while let Ok(c)=rx.try_recv(){match c{Cmd::Stop=>{unsafe{let _=UnhookWindowsHookEx(hook);HOTKEY_SENDER=None;}return},Cmd::Set(n)=>{HOTKEY_VK.store(n.vk,Ordering::Relaxed);HOTKEY_MODS.store(n.mods,Ordering::Relaxed);HOTKEY_DOWN.store(false,Ordering::Relaxed);}}}
  unsafe{while PeekMessageW(&mut m,None,0,0,PM_REMOVE).as_bool(){let _=TranslateMessage(&m);let _=DispatchMessageW(&m);}}
  thread::sleep(Duration::from_millis(8));
 }
}
fn sessions(pid:u32)->Result<Vec<(ISimpleAudioVolume,f32)>>{unsafe{let e:IMMDeviceEnumerator=CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL)?;let d=e.GetDefaultAudioEndpoint(eRender,eMultimedia)?;let m:IAudioSessionManager2=d.Activate(CLSCTX_ALL,None)?;let list=m.GetSessionEnumerator()?;let mut out=Vec::new();for i in 0..list.GetCount()?{let c:IAudioSessionControl=match list.GetSession(i){Ok(v)=>v,Err(_)=>continue};let c2:IAudioSessionControl2=match c.cast(){Ok(v)=>v,Err(_)=>continue};if c2.GetProcessId().ok()!=Some(pid){continue}let v:ISimpleAudioVolume=match c.cast(){Ok(v)=>v,Err(_)=>continue};if let Ok(x)=v.GetMasterVolume(){out.push((v,x.clamp(0.0,1.0)))}}Ok(out)}}
struct App{rx:Receiver<Target>,cmd:Sender<Cmd>,saved:Saved,settings:Settings,mode:Mode,reduce:u32,target:u32,app:String,status:String,capture:bool,dialog:bool,remember:bool,hide:bool,exit:bool,allow_close:bool,tray_rx:Receiver<()>,caps_was_down:bool,_tray:TrayIcon}
impl App{fn toggle(&mut self,t:Target){if t.pid==0{self.status="Could not identify focused app.".into();return}self.app=if t.title.is_empty(){format!("Process {}",t.pid)}else{t.title};if let Some(v)=self.saved.remove(&t.pid){for(x,o)in v{unsafe{let _=x.SetMasterVolume(o,ptr::null());}}self.status="Original volume restored.".into();return}match sessions(t.pid){Ok(v)if v.is_empty()=>self.status="No active audio session found.".into(),Ok(v)=>{let mut old=Vec::new();for(x,o)in v{let n=match self.mode{Mode::Reduce=>((o*100.0*(100-self.reduce)as f32/100.0).floor())/100.0,Mode::Set=>self.target as f32/100.0};if unsafe{x.SetMasterVolume(n.clamp(0.0,1.0),ptr::null()).is_ok()}{old.push((x,o))}}if !old.is_empty(){self.saved.insert(t.pid,old);}self.status="Volume adjusted. Press the shortcut again to restore.".into()},Err(e)=>self.status=format!("Audio error: {e}")}}
fn close_choice(&mut self,c:CloseChoice){if self.remember{self.settings.close=c;save(&self.settings)}self.dialog=false;match c{CloseChoice::Tray=>self.hide=true,CloseChoice::Exit=>{self.exit=true;self.allow_close=true},CloseChoice::Ask=>{}}}}
impl eframe::App for App{fn update(&mut self,ctx:&egui::Context,_:&mut eframe::Frame){if ctx.input(|i|i.viewport().close_requested()){ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);if !self.allow_close{match self.settings.close{CloseChoice::Ask=>self.dialog=true,CloseChoice::Tray=>self.hide=true,CloseChoice::Exit=>{self.allow_close=true;self.exit=true}}}}while let Ok(t)=self.rx.try_recv(){self.toggle(t)}while self.tray_rx.try_recv().is_ok(){ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));ctx.send_viewport_cmd(egui::ViewportCommand::Focus);}if self.capture{let caps_down=unsafe{GetAsyncKeyState(VK_CAPITAL.0 as i32)<0};if caps_down&&!self.caps_was_down{let m=ctx.input(|i|i.modifiers);let mut mods=0;if m.ctrl{mods|=MOD_CONTROL_FLAG}if m.alt{mods|=MOD_ALT_FLAG}if m.shift{mods|=MOD_SHIFT_FLAG}let h=Hotkey{vk:VK_CAPITAL.0 as u32,mods};let _=self.cmd.send(Cmd::Set(h));self.settings.hotkey=h;save(&self.settings);self.capture=false;self.status="Shortcut updated.".into();}self.caps_was_down=caps_down;if self.capture{if let Some((key,m))=ctx.input(|i|i.events.iter().find_map(|e|if let egui::Event::Key{key,pressed:true,repeat:false,..}=e{let vk=match key{egui::Key::A=>0x41,egui::Key::B=>0x42,egui::Key::C=>0x43,egui::Key::D=>0x44,egui::Key::E=>0x45,egui::Key::F=>0x46,egui::Key::G=>0x47,egui::Key::H=>0x48,egui::Key::I=>0x49,egui::Key::J=>0x4a,egui::Key::K=>0x4b,egui::Key::L=>0x4c,egui::Key::M=>0x4d,egui::Key::N=>0x4e,egui::Key::O=>0x4f,egui::Key::P=>0x50,egui::Key::Q=>0x51,egui::Key::R=>0x52,egui::Key::S=>0x53,egui::Key::T=>0x54,egui::Key::U=>0x55,egui::Key::V=>0x56,egui::Key::W=>0x57,egui::Key::X=>0x58,egui::Key::Y=>0x59,egui::Key::Z=>0x5a,egui::Key::F1=>0x70,egui::Key::F2=>0x71,egui::Key::F3=>0x72,egui::Key::F4=>0x73,egui::Key::F5=>0x74,egui::Key::F6=>0x75,egui::Key::F7=>0x76,egui::Key::F8=>0x77,egui::Key::F9=>0x78,egui::Key::F10=>0x79,egui::Key::F11=>0x7a,egui::Key::F12=>0x7b,_=>return None};Some((vk,i.modifiers))}else{None})){let mut mods=0;if m.ctrl{mods|=MOD_CONTROL_FLAG}if m.alt{mods|=MOD_ALT_FLAG}if m.shift{mods|=MOD_SHIFT_FLAG}let h=Hotkey{vk:key,mods};let _=self.cmd.send(Cmd::Set(h));self.settings.hotkey=h;save(&self.settings);self.capture=false;self.status="Shortcut updated.".into();}}}
egui::CentralPanel::default().show(ctx,|ui|{ui.heading("AppVolumeToggle");ui.label("Toggle the focused application audio volume.");ui.group(|ui|{ui.label("Last focused application");ui.strong(&self.app);ui.label(&self.status);});ui.label("Volume adjustment");ui.horizontal(|ui|{ui.selectable_value(&mut self.mode,Mode::Reduce,"Reduce by");ui.selectable_value(&mut self.mode,Mode::Set,"Set to");});match self.mode{Mode::Reduce=>{ui.add(egui::Slider::new(&mut self.reduce,1..=100).suffix("%").text("Reduction"));},Mode::Set=>{ui.add(egui::Slider::new(&mut self.target,0..=100).suffix("%").text("Target volume"));}}ui.separator();ui.horizontal(|ui|{ui.label("Global shortcut");if self.capture{ui.label("Press key combination…");if ui.button("Cancel").clicked(){self.capture=false}}else if ui.button(self.settings.hotkey.label()).clicked(){self.capture=true}});ui.small("Keyboard shortcuts only. Press again to restore the previous volume.");});
if self.dialog{egui::Window::new("Close AppVolumeToggle?").collapsible(false).resizable(false).show(ctx,|ui|{ui.label("Minimize to the system tray or exit?");ui.checkbox(&mut self.remember,"Don’t ask me again");ui.horizontal(|ui|{if ui.button("Minimize to tray").clicked(){self.close_choice(CloseChoice::Tray)}if ui.button("Exit").clicked(){self.close_choice(CloseChoice::Exit)}});});}if self.hide{self.hide=false;ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));}if self.exit{ctx.send_viewport_cmd(egui::ViewportCommand::Close);}ctx.request_repaint_after(Duration::from_millis(60));}
}
impl Drop for App{fn drop(&mut self){let _=self.cmd.send(Cmd::Stop);for(_,v)in self.saved.drain(){for(x,o)in v{unsafe{let _=x.SetMasterVolume(o,ptr::null());}}}}}
fn main(){if let Err(e)=unsafe{CoInitializeEx(None,COINIT_APARTMENTTHREADED).ok()}{eprintln!("{e}");return}let s=load();let(tx,rx)=mpsc::channel();let(cmd,crx)=mpsc::channel();thread::spawn(move||hotkeys(tx,crx,s.hotkey));let icon_img=image::RgbaImage::from_fn(32,32,|x,y|{let speaker=(x>=5&&x<=12&&y>=12&&y<=20)||(x>=12&&x<=20&&y>=7&&y<=25);let wave=(x>=22&&x<=26)&&(y>=9&&y<=23);if speaker||wave{image::Rgba([45,130,245,255])}else{image::Rgba([0,0,0,0])}});let icon=match Icon::from_rgba(icon_img.into_raw(),32,32){Ok(i)=>i,Err(e)=>{eprintln!("{e}");unsafe{CoUninitialize()};return}};let(tray_tx,tray_rx)=mpsc::channel();let tray=match TrayIconBuilder::new().with_tooltip("AppVolumeToggle").with_icon(icon).build(){Ok(t)=>t,Err(e)=>{eprintln!("{e}");unsafe{CoUninitialize()};return}};let options=eframe::NativeOptions{viewport:egui::ViewportBuilder::default().with_inner_size([410.0,350.0]).with_min_inner_size([360.0,300.0]),..Default::default()};let result=eframe::run_native("AppVolumeToggle",options,Box::new(move|cc|{let wake=cc.egui_ctx.clone();TrayIconEvent::set_event_handler(Some(move|e|{let open=matches!(e,tray_icon::TrayIconEvent::DoubleClick{button:tray_icon::MouseButton::Left,..}|tray_icon::TrayIconEvent::Click{button:tray_icon::MouseButton::Left,button_state:tray_icon::MouseButtonState::Up,..});if open{let _=tray_tx.send(());wake.request_repaint();}}));Ok(Box::new(App{rx,cmd,saved:HashMap::new(),settings:s,mode:Mode::Reduce,reduce:50,target:30,app:"Waiting for shortcut…".into(),status:"Use the global shortcut while an app is focused.".into(),capture:false,dialog:false,remember:false,hide:false,exit:false,allow_close:false,tray_rx,caps_was_down:false,_tray:tray}))}));unsafe{CoUninitialize()}if let Err(e)=result{eprintln!("{e}")}}