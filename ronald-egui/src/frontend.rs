#[cfg(target_arch = "wasm32")]
use std::path::PathBuf;

use eframe::{egui, egui_wgpu};
use egui::Vec2;
use web_time::{Duration, Instant};

use ronald_core::{
    AudioSink, Driver,
    constants::{SCREEN_BUFFER_HEIGHT, SCREEN_BUFFER_WIDTH},
    debug::{
        breakpoint::{AnyBreakpoint, BreakpointManager},
        view::SystemDebugView,
    },
    system::{DiskDrives, SystemConfig, instruction::DecodedInstruction},
};

#[cfg(target_arch = "wasm32")]
use crate::frontend::virtual_keyboard::{DeleteListener, TextInput};
use crate::utils::sync::{Shared, SharedExt, shared};
use crate::{
    debug::Debugger,
    frontend::{audio::CpalAudio, stats::PerfStats, video::EguiWgpuVideo},
};
use crate::{
    key_mapper::{KeyEvent, KeyMapStore, KeyMapper},
    utils::files::{File, pick_file},
};

mod audio;
mod stats;
mod video;
#[cfg(any(target_arch = "wasm32", test))]
mod virtual_keyboard;

pub struct Frontend {
    initialized: bool,
    driver: Driver,
    audio: CpalAudio,
    video: EguiWgpuVideo,
    frame_start: Instant,
    time_available: usize,
    stats: PerfStats,
    can_interact: bool,
    paused: bool,
    hovered: Option<Instant>,
    picked_file_disk_a: Shared<Option<File>>,
    picked_file_disk_b: Shared<Option<File>>,
    picked_file_tape: Shared<Option<File>>,
    dropped_files: Vec<File>,
    #[cfg(target_arch = "wasm32")]
    text_input: TextInput,
    #[cfg(target_arch = "wasm32")]
    delete_listener: Option<DeleteListener>,
    #[cfg(target_arch = "wasm32")]
    virtual_keyboard: bool,
}

impl Frontend {
    pub fn with_config(render_state: &egui_wgpu::RenderState, config: SystemConfig) -> Self {
        let driver = Driver::with_config(config);
        Self::with_driver_and_render_state(driver, render_state)
    }

    fn with_driver_and_render_state(driver: Driver, render_state: &egui_wgpu::RenderState) -> Self {
        let audio = CpalAudio::new();
        audio.play_audio();

        let video = EguiWgpuVideo::new(render_state);

        Self {
            initialized: false,
            driver,
            audio,
            video,
            frame_start: Instant::now(),
            time_available: 0,
            stats: PerfStats::default(),
            can_interact: true,
            paused: false,
            hovered: None,
            picked_file_disk_a: shared(None),
            picked_file_disk_b: shared(None),
            picked_file_tape: shared(None),
            dropped_files: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            text_input: TextInput::default(),
            #[cfg(target_arch = "wasm32")]
            delete_listener: None,
            #[cfg(target_arch = "wasm32")]
            virtual_keyboard: false,
        }
    }

    pub fn ui<K>(
        &mut self,
        ui: &mut egui::Ui,
        workbench: bool,
        key_mapper: &mut KeyMapper<K>,
        can_interact: bool,
    ) where
        K: KeyMapStore,
    {
        if workbench {
            let size = egui::Vec2::new(SCREEN_BUFFER_WIDTH as f32, SCREEN_BUFFER_HEIGHT as f32);

            if let Some(window) = egui::Window::new("Screen")
                .collapsible(false)
                .resizable(false)
                .default_size(size)
                .show(ui, |ui| {
                    self.run_frame(ui, size, true, can_interact, key_mapper);
                })
                && !self.initialized
            {
                let layer_id = window.response.layer_id;
                ui.move_to_top(layer_id);
                self.initialized = true;
            }
        } else {
            let size = self.calculate_emulator_display_size(ui);
            self.run_frame(ui, size, false, can_interact, key_mapper);
        }
    }

    pub fn pick_file_disk_a(&mut self) {
        pick_file(
            "Load DSK into Drive A:",
            "DSK Disk Image",
            &["dsk"],
            self.picked_file_disk_a.clone(),
        );
    }

    pub fn pick_file_disk_b(&mut self) {
        pick_file(
            "Load DSK into Drive B:",
            "DSK Disk Image",
            &["dsk"],
            self.picked_file_disk_b.clone(),
        );
    }

    pub fn pick_file_tape(&mut self) {
        pick_file(
            "Load Tape:",
            "CDT Tape Image",
            &["cdt"],
            self.picked_file_tape.clone(),
        );
    }

    fn run_frame<K>(
        &mut self,
        ui: &mut egui::Ui,
        size: egui::Vec2,
        workbench: bool,
        can_interact: bool,
        key_mapper: &mut KeyMapper<K>,
    ) where
        K: KeyMapStore,
    {
        self.can_interact = if workbench {
            // Workbench mode - check if window is active
            let is_active_window = ui.top_layer_id() == Some(ui.layer_id());
            is_active_window && can_interact && self.dropped_files.is_empty()
        } else {
            // Emulator only mode
            can_interact && self.dropped_files.is_empty()
        };

        // Mobile platforms have no physical keyboard, so we request the on-screen keyboard and
        // translate the text it produces into key strokes.
        #[cfg(target_arch = "wasm32")]
        {
            self.virtual_keyboard = matches!(
                ui.ctx().os(),
                egui::os::OperatingSystem::Android | egui::os::OperatingSystem::IOS
            );
            if self.virtual_keyboard && self.delete_listener.is_none() {
                self.delete_listener = DeleteListener::attach();
            }
        }

        if !ui.egui_wants_keyboard_input() {
            ui.input(|input| self.handle_input(input, key_mapper));
        }

        self.handle_dropped_files(ui);
        self.handle_picked_files();

        #[cfg(target_arch = "wasm32")]
        if !self.has_window_focus() || !self.can_interact {
            self.pause();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self.can_interact {
            self.pause();
        }

        #[cfg(target_arch = "wasm32")]
        if !self.paused {
            self.text_input.update(&mut self.driver);
        }

        self.step_emulation();
        #[cfg_attr(not(target_arch = "wasm32"), expect(unused_variables))]
        let framebuffer = self.draw_framebuffer(ui, size, workbench);

        #[cfg(target_arch = "wasm32")]
        if self.virtual_keyboard && !self.paused {
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    rect: framebuffer.interact_rect,
                    cursor_rect: framebuffer.interact_rect,
                });
            });
        }
    }

    fn handle_input<K>(&mut self, input: &egui::InputState, key_mapper: &mut KeyMapper<K>)
    where
        K: KeyMapStore,
    {
        // Deletions from the virtual keyboard are counted even when we can't interact, so they
        // don't pile up until we can.
        #[cfg(target_arch = "wasm32")]
        let dom_deletes = self
            .delete_listener
            .as_ref()
            .map_or(0, DeleteListener::take);

        if self.can_interact {
            #[cfg(target_arch = "wasm32")]
            let claimed = {
                let virtual_keyboard = self.virtual_keyboard;
                move |event: &egui::Event| virtual_keyboard && TextInput::claims(event)
            };
            #[cfg(not(target_arch = "wasm32"))]
            let claimed = |_: &egui::Event| false;

            let events = input.raw.events.iter().filter(|event| !claimed(event));
            key_mapper.map_keys(events, |event| match event {
                KeyEvent::Pressed(key) => {
                    self.driver.press_key(key);
                }
                KeyEvent::Released(key) => {
                    self.driver.release_key(key);
                }
            });

            #[cfg(target_arch = "wasm32")]
            if self.virtual_keyboard {
                for event in &input.raw.events {
                    self.text_input.handle_event(event);
                }
                self.text_input.end_frame(dom_deletes);
            }
        }

        for dropped_file in input.raw.dropped_files.iter() {
            log::debug!("Dropped file: {dropped_file:?}");
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path_buf) = dropped_file.path.as_ref()
                && let Ok(image) = std::fs::read(path_buf)
            {
                self.dropped_files.push(File {
                    path_buf: path_buf.to_path_buf(),
                    image,
                });
            }
            #[cfg(target_arch = "wasm32")]
            if let Some(image) = dropped_file.bytes.as_ref() {
                let path_buf = PathBuf::from(dropped_file.name.clone());

                self.dropped_files.push(File {
                    path_buf: path_buf.to_path_buf(),
                    image: image.to_vec(),
                });
            }
        }
    }

    fn handle_dropped_files(&mut self, ui: &mut egui::Ui) {
        if let Some(dropped_file) = self.dropped_files.last() {
            let extension = dropped_file
                .path_buf
                .extension()
                .map(|s| s.to_ascii_lowercase())
                .and_then(|s| s.into_string().ok());
            match extension.as_deref() {
                Some("dsk") => match self.driver.disk_drives() {
                    DiskDrives::None => {
                        log::warn!("No disk drives available to load DSK file");
                        self.dropped_files.pop();
                    }
                    DiskDrives::One => {
                        self.picked_file_disk_a.with_mut(|f| {
                            *f = self.dropped_files.pop();
                        });
                    }
                    DiskDrives::Two => {
                        egui::Modal::new("drive_selection_modal".into()).show(ui, |ui| {
                            let filename = self
                                .dropped_files
                                .last()
                                .and_then(|f| f.path_buf.file_name())
                                .and_then(|s| s.to_str())
                                .map(|s| s.to_string())
                                .unwrap_or("unknown file".into());

                            ui.label(format!("Choose disk drive to load \"{filename}\" into:"));

                            ui.horizontal(|ui| {
                                if ui.button("Drive A").clicked() {
                                    self.picked_file_disk_a.with_mut(|f| {
                                        *f = self.dropped_files.pop();
                                    });
                                }

                                if ui.button("Drive B").clicked() {
                                    self.picked_file_disk_b.with_mut(|f| {
                                        *f = self.dropped_files.pop();
                                    });
                                }
                            });
                        });
                    }
                },
                Some("cdt") => {
                    self.picked_file_tape.try_with_mut(|f| {
                        *f = self.dropped_files.pop();
                    });
                }
                _ => {}
            }
        }
    }

    fn handle_picked_files(&mut self) {
        if let Some(picked_file) = self.picked_file_disk_a.try_with_mut(|f| f.take()).flatten() {
            self.driver
                .load_disk(0, picked_file.image, picked_file.path_buf);
        }

        if let Some(picked_file) = self.picked_file_disk_b.try_with_mut(|f| f.take()).flatten() {
            self.driver
                .load_disk(1, picked_file.image, picked_file.path_buf);
        }

        if let Some(_picked_file) = self.picked_file_tape.try_with_mut(|f| f.take()).flatten() {
            todo!("handle tape loading");
        }
    }

    fn step_emulation(&mut self) {
        if self.paused {
            // Keep measuring the host frame rate while the metrics that depend on
            // emulation decay to zero.
            self.stats.record_frame(Duration::ZERO, 0);
            return;
        }

        log::trace!("Starting new frame");
        self.time_available += self.frame_start.elapsed().as_micros() as usize;
        self.frame_start = Instant::now();

        let mut breakpoint_hit = false;

        // TODO: Allow running at 60Hz??? Does CPC really support that?
        while self.time_available >= 20_000 {
            log::trace!("Stepping emulator for 20_000 microseconds");
            breakpoint_hit = self.driver.step(20_000, &mut self.video, &mut self.audio);
            self.time_available -= 20_000; // TODO:: take into account actually executed cycles

            if breakpoint_hit {
                break;
            }
        }

        if !breakpoint_hit && self.time_available > 0 {
            log::trace!("Stepping emulator for {} microseconds", self.time_available);
            breakpoint_hit =
                self.driver
                    .step(self.time_available, &mut self.video, &mut self.audio);
            self.time_available = 0; // TODO:: take into account actually executed cycles
        }

        let busy = self.frame_start.elapsed();
        self.stats
            .record_frame(busy, self.video.take_frames_drawn());

        if breakpoint_hit {
            self.pause();
            return;
        }

        log::trace!("Frame emulated in {} microseconds", busy.as_micros());
    }

    fn draw_framebuffer(
        &mut self,
        ui: &mut egui::Ui,
        size: egui::Vec2,
        workbench: bool,
    ) -> egui::Response {
        let texture = egui::load::SizedTexture::new(self.video.framebuffer(), size);
        let response = ui.image(texture).interact(egui::Sense::click());

        let hovered = response
            .rect
            .contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or_default());

        let moved = ui.input(|i| i.pointer.delta() != Vec2::new(0.0, 0.0)) || response.clicked();

        if hovered && moved {
            self.hovered = Some(Instant::now());
        } else if let Some(hovered) = self.hovered
            && Instant::now().duration_since(hovered).as_secs_f32() > 2.0
        {
            self.hovered = None;
        } else if !hovered {
            self.hovered = None;
        }

        if self.paused || self.hovered.is_some() {
            self.draw_pause_overlay(ui, &response, workbench);
        }

        response
    }

    fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.audio.pause_audio();
            log::debug!("Emulation paused");
        }
    }

    fn resume(&mut self) {
        if self.paused {
            self.paused = false;
            self.audio.play_audio();
            self.frame_start = Instant::now(); // Reset timing
            log::debug!("Emulation resumed");
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn has_window_focus(&self) -> bool {
        if let Some(window) = web_sys::window()
            && let Some(document) = window.document()
        {
            return document.has_focus().unwrap_or(true);
        }

        true
    }

    fn calculate_emulator_display_size(&self, ui: &mut egui::Ui) -> egui::Vec2 {
        let central_panel_size = ui.max_rect().size();
        if central_panel_size.x * (SCREEN_BUFFER_HEIGHT as f32 / SCREEN_BUFFER_WIDTH as f32)
            < central_panel_size.y
        {
            egui::Vec2::new(
                central_panel_size.x,
                central_panel_size.x * (SCREEN_BUFFER_HEIGHT as f32 / SCREEN_BUFFER_WIDTH as f32),
            )
        } else {
            egui::Vec2::new(
                central_panel_size.y * (SCREEN_BUFFER_WIDTH as f32 / SCREEN_BUFFER_HEIGHT as f32),
                central_panel_size.y,
            )
        }
    }

    fn draw_pause_overlay(
        &mut self,
        ui: &mut egui::Ui,
        screen_response: &egui::Response,
        workbench: bool,
    ) {
        let rect = screen_response.rect;
        let overlay_height = 40.0;
        let overlay_rect = egui::Rect::from_min_size(
            egui::Pos2::new(rect.min.x, rect.min.y),
            egui::Vec2::new(rect.width(), overlay_height),
        );

        // Draw semi-transparent background
        ui.painter().rect_filled(
            overlay_rect,
            egui::CornerRadius::default(),
            egui::Color32::from_black_alpha(128),
        );

        // Draw the performance metrics first: the status section below returns early in
        // some cases, and the metrics live in their own right-aligned child UI anyway.
        stats::draw_perf_stats(ui, overlay_rect, self.stats.latest());

        // Draw the overlay content in a child UI
        let mut child_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(overlay_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );

        child_ui.spacing_mut().item_spacing.x = 8.0;
        child_ui.add_space(8.0);

        let status_text = if self.paused { "Paused" } else { "Running" };

        child_ui.colored_label(egui::Color32::WHITE, status_text);
        child_ui.add_space(16.0);

        if self.paused {
            if child_ui.button("Run").clicked() {
                self.resume();
            }

            if !workbench {
                return;
            }

            child_ui.add_space(24.0);

            if child_ui.button("Step Into").clicked() {
                self.step_into();
            }

            if child_ui.button("Step Over").clicked() {
                self.step_over();
            }

            if child_ui.button("Step Out").clicked() {
                self.step_out();
            }
        } else if child_ui.button("Pause").clicked() {
            self.pause();
        }
    }

    fn step_into(&mut self) {
        let breakpoint = AnyBreakpoint::step_into();
        self.driver.breakpoint_manager().add_breakpoint(breakpoint);

        self.resume();
    }

    fn step_over(&mut self) {
        let breakpoint = AnyBreakpoint::step_over();
        self.driver.breakpoint_manager().add_breakpoint(breakpoint);

        self.resume();
    }

    fn step_out(&mut self) {
        let breakpoint = AnyBreakpoint::step_out();
        self.driver.breakpoint_manager().add_breakpoint(breakpoint);

        self.resume();
    }
}

impl Debugger for Frontend {
    fn debug_view(&mut self) -> &SystemDebugView {
        self.driver.debug_view()
    }

    fn breakpoint_manager(&mut self) -> &mut BreakpointManager {
        self.driver.breakpoint_manager()
    }

    fn disassemble(&self, start_address: u16, count: usize) -> Vec<DecodedInstruction> {
        self.driver.disassemble(start_address, count)
    }
}
