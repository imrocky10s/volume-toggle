#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::HashMap,
    ptr,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use eframe::egui;
use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::{HWND, WPARAM},
        Media::Audio::{
            eMultimedia, eRender, IAudioSessionControl, IAudioSessionControl2,
            IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
            MMDeviceEnumerator,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL,
            COINIT_APARTMENTTHREADED,
        },
        UI::{
            Input::KeyboardAndMouse::{RegisterHotKey, MOD_NOREPEAT, VK_F9},
            WindowsAndMessaging::{
                DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowTextW,
                GetWindowThreadProcessId, TranslateMessage, MSG, WM_HOTKEY,
            },
        },
    },
};

const HOTKEY_ID: i32 = 1;

type SavedSessions = HashMap<u32, Vec<(ISimpleAudioVolume, f32)>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeMode {
    ReduceBy,
    SetTo,
}

struct HotkeyEvent {
    pid: u32,
    title: String,
}

fn foreground_target() -> HotkeyEvent {
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.0.is_null() {
            return HotkeyEvent { pid: 0, title: String::new() };
        }

        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));

        let mut title_buffer = [0u16; 512];
        let length = GetWindowTextW(hwnd, &mut title_buffer);
        let title = if length > 0 {
            String::from_utf16_lossy(&title_buffer[..length as usize])
        } else {
            String::new()
        };

        HotkeyEvent { pid, title }
    }
}

fn hotkey_thread(sender: Sender<HotkeyEvent>) {
    unsafe {
        if RegisterHotKey(None, HOTKEY_ID, MOD_NOREPEAT, VK_F9.0 as u32).is_err() {
            return;
        }

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_HOTKEY && message.wParam == WPARAM(HOTKEY_ID as usize) {
                if sender.send(foreground_target()).is_err() {
                    break;
                }
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn sessions_for_process(pid: u32) -> Result<Vec<(ISimpleAudioVolume, f32)>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let session_list = manager.GetSessionEnumerator()?;
        let count = session_list.GetCount()?;
        let mut matches = Vec::new();

        for index in 0..count {
            let control: IAudioSessionControl = match session_list.GetSession(index) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let control2: IAudioSessionControl2 = match control.cast() {
                Ok(value) => value,
                Err(_) => continue,
            };
            let session_pid = match control2.GetProcessId() {
                Ok(value) => value,
                Err(_) => continue,
            };
            if session_pid != pid {
                continue;
            }
            let volume: ISimpleAudioVolume = match control.cast() {
                Ok(value) => value,
                Err(_) => continue,
            };
            if let Ok(current) = volume.GetMasterVolume() {
                matches.push((volume, current.clamp(0.0, 1.0)));
            }
        }
        Ok(matches)
    }
}

struct AppVolumeToggle {
    receiver: Receiver<HotkeyEvent>,
    saved: SavedSessions,
    mode: VolumeMode,
    reduction_percent: u32,
    target_percent: u32,
    focused_app: String,
    status: String,
}

impl AppVolumeToggle {
    fn new(receiver: Receiver<HotkeyEvent>) -> Self {
        Self {
            receiver,
            saved: HashMap::new(),
            mode: VolumeMode::ReduceBy,
            reduction_percent: 50,
            target_percent: 30,
            focused_app: "Waiting for F9…".to_owned(),
            status: "Press F9 while the target application is focused.".to_owned(),
        }
    }

    fn handle_hotkey(&mut self, event: HotkeyEvent) {
        if event.pid == 0 {
            self.status = "Could not identify the focused application.".to_owned();
            return;
        }

        self.focused_app = if event.title.trim().is_empty() {
            format!("Process {}", event.pid)
        } else {
            event.title
        };

        if let Some(previous) = self.saved.remove(&event.pid) {
            for (volume, original) in previous {
                unsafe { let _ = volume.SetMasterVolume(original, ptr::null()); }
            }
            self.status = "Original volume restored.".to_owned();
            return;
        }

        match sessions_for_process(event.pid) {
            Ok(sessions) if sessions.is_empty() => {
                self.status = "No active audio session found for this application.".to_owned();
            }
            Ok(sessions) => {
                let mut originals = Vec::with_capacity(sessions.len());
                let mut changed = 0usize;

                for (volume, original) in sessions {
                    let reduced = match self.mode {
                        VolumeMode::ReduceBy => {
                            // Floor the resulting percentage to a whole number.
                            let current_percent = original * 100.0;
                            let result = current_percent
                                * (100 - self.reduction_percent) as f32 / 100.0;
                            result.floor() / 100.0
                        }
                        VolumeMode::SetTo => self.target_percent as f32 / 100.0,
                    };

                    unsafe {
                        if volume.SetMasterVolume(reduced.clamp(0.0, 1.0), ptr::null()).is_ok() {
                            originals.push((volume, original));
                            changed += 1;
                        }
                    }
                }

                if !originals.is_empty() {
                    self.saved.insert(event.pid, originals);
                }
                self.status = if changed > 0 {
                    format!("Volume adjusted for {changed} audio session(s). Press F9 again to restore.")
                } else {
                    "Could not change this application's volume.".to_owned()
                };
            }
            Err(error) => {
                self.status = format!("Audio error: {error}");
            }
        }
    }
}

impl eframe::App for AppVolumeToggle {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.receiver.try_recv() {
            self.handle_hotkey(event);
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("AppVolumeToggle");
            ui.label("Toggle the focused application's audio volume.");
            ui.add_space(12.0);

            ui.group(|ui| {
                ui.label("Last focused application");
                ui.strong(&self.focused_app);
                ui.add_space(4.0);
                ui.label(&self.status);
            });

            ui.add_space(12.0);
            ui.label("Volume adjustment");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.mode, VolumeMode::ReduceBy, "Reduce by");
                ui.selectable_value(&mut self.mode, VolumeMode::SetTo, "Set to");
            });

            match self.mode {
                VolumeMode::ReduceBy => {
                    ui.add(egui::Slider::new(&mut self.reduction_percent, 1..=100)
                        .suffix("%")
                        .text("Reduction"));
                    ui.small("The resulting volume is rounded down to a whole percent.");
                }
                VolumeMode::SetTo => {
                    ui.add(egui::Slider::new(&mut self.target_percent, 0..=100)
                        .suffix("%")
                        .text("Target volume"));
                }
            }

            ui.add_space(12.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong("Global hotkey");
                ui.label("F9");
            });
            ui.small("Press F9 while an application is focused. Press it again to restore its previous volume.");
        });

        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

impl Drop for AppVolumeToggle {
    fn drop(&mut self) {
        for (_, sessions) in self.saved.drain() {
            for (volume, original) in sessions {
                unsafe { let _ = volume.SetMasterVolume(original, ptr::null()); }
            }
        }
    }
}

fn main() {
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() } {
        eprintln!("Could not initialize Windows audio services: {error}");
        return;
    }

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || hotkey_thread(sender));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([390.0, 330.0])
            .with_min_inner_size([350.0, 300.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "AppVolumeToggle",
        options,
        Box::new(move |_creation_context| Ok(Box::new(AppVolumeToggle::new(receiver)))),
    );

    unsafe { CoUninitialize(); }
    if let Err(error) = result {
        eprintln!("AppVolumeToggle failed: {error}");
    }
}
