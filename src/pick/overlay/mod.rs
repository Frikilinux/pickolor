//! Native Wayland screen picker.
//!
//! The picker is a minimal raw `wayland-client` program running on a worker
//! thread. It captures every output through `zwlr_screencopy_manager_v1`,
//! maps a full-screen `zwlr_layer_shell_v1` overlay on each output, and draws
//! the frozen screen untouched with a 10x magnifier around the pointer.
//! Rendering happens only in the union of the previous and current loupe
//! bounds, and both shared-memory buffers start as full copies of the frozen
//! screen so pointer updates never expose uninitialized pixels.

mod frame;
mod render;
mod shm;

use std::fs::File;
use std::ops::RangeInclusive;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cairo::{Format, ImageSurface};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
    wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use self::frame::{Frame, OutputTransform, RawFormat, convert_frame};
use self::render::{
    LogicalRect, buffer_size, build_base, draw_loupe, hex_of, loupe_bounds, pixel_at,
    reset_canvas_region, to_buffer_rect,
};
use self::shm::{BufferSpec, create_shm_buffer, create_shm_file};
use super::PickOutcome;
use crate::color::Color;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_ESC: u32 = 1;
const LAYER_NAMESPACE: &str = "pickolor";

/// Global interfaces needed by the overlay backend.
const REQUIRED_GLOBALS: [&str; 6] = [
    "wl_compositor",
    "wl_shm",
    "wl_seat",
    "wl_output",
    "zwlr_layer_shell_v1",
    "zwlr_screencopy_manager_v1",
];

struct Probe;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Returns whether the current session exposes the protocols needed by the
/// native overlay. Blocking; call from a worker thread.
#[must_use]
pub fn is_supported() -> bool {
    let Ok(connection) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<Probe>(&connection) else {
        return false;
    };
    let list = globals.contents().clone_list();
    REQUIRED_GLOBALS
        .iter()
        .all(|required| list.iter().any(|global| global.interface == *required))
}

/// Runs the overlay and returns the picked color or `None` when cancelled.
///
/// # Errors
///
/// Returns a description when the overlay cannot connect, capture or render.
pub fn pick() -> PickOutcome {
    match run() {
        Ok(Some(color)) => PickOutcome::Picked(color),
        Ok(None) => PickOutcome::Cancelled,
        Err(error) => PickOutcome::Failed(error),
    }
}

#[derive(Debug, Clone)]
struct OutputInfo {
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    transform: OutputTransform,
}

impl Default for OutputInfo {
    fn default() -> Self {
        Self {
            mode_width: 0,
            mode_height: 0,
            scale: 1,
            transform: OutputTransform::default(),
        }
    }
}

struct OutputSlot {
    output: wl_output::WlOutput,
    info: OutputInfo,
    frame: Option<Frame>,
}

struct CaptureBuffer {
    file: File,
    buffer: wl_buffer::WlBuffer,
    width: u32,
    height: u32,
    stride: u32,
    format: RawFormat,
}

#[derive(Default)]
struct CaptureSlot {
    raw: Option<CaptureBuffer>,
    y_invert: bool,
    done: bool,
    error: Option<String>,
    pixels: Option<Frame>,
    frame: Option<ZwlrScreencopyFrameV1>,
}

struct Canvas {
    surface: ImageSurface,
    file: File,
    buffer: wl_buffer::WlBuffer,
    busy: Arc<AtomicBool>,
    width: u32,
    height: u32,
}

struct SurfaceSlot {
    surface: wl_surface::WlSurface,
    _layer: ZwlrLayerSurfaceV1,
    _fractional_scale: Option<WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    logical_w: u32,
    logical_h: u32,
    fractional_scale_factor: Option<f64>,
    configured: bool,
    pending_setup: bool,
    pending_redraw: bool,
    callback_pending: bool,
    callback: Option<wl_callback::WlCallback>,
    canvases: Option<[Canvas; 2]>,
    base: Vec<u8>,
    frame: Frame,
    old_bounds: Option<LogicalRect>,
    drawn_pointer: Option<(f64, f64)>,
}

struct App {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    layer_shell: ZwlrLayerShellV1,
    fractional_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    screencopy: ZwlrScreencopyManagerV1,
    _seat: wl_seat::WlSeat,
    wl_pointer: Option<wl_pointer::WlPointer>,
    wl_keyboard: Option<wl_keyboard::WlKeyboard>,
    outputs: Vec<OutputSlot>,
    captures: Vec<CaptureSlot>,
    surfaces: Vec<SurfaceSlot>,
    active: Option<usize>,
    pointer_pos: (f64, f64),
    outcome: Option<PickOutcome>,
}

fn run() -> Result<Option<Color>, String> {
    let connection = Connection::connect_to_env()
        .map_err(|error| format!("Wayland connection failed: {error}"))?;
    let (globals, mut queue) = registry_queue_init::<App>(&connection)
        .map_err(|error| format!("Wayland registry failed: {error}"))?;
    let qh = queue.handle();
    let list = globals.contents().clone_list();

    for required in REQUIRED_GLOBALS {
        if !list.iter().any(|global| global.interface == required) {
            return Err(format!("missing {required}"));
        }
    }

    let compositor: wl_compositor::WlCompositor = bind(&globals, &qh, 1..=4, ())?;
    let shm: wl_shm::WlShm = bind(&globals, &qh, 1..=1, ())?;
    let layer_shell: ZwlrLayerShellV1 = bind(&globals, &qh, 1..=4, ())?;
    let screencopy: ZwlrScreencopyManagerV1 = bind(&globals, &qh, 1..=2, ())?;
    let seat: wl_seat::WlSeat = bind(&globals, &qh, 1..=5, ())?;
    let fractional_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1> =
        match find_global(&list, "wp_fractional_scale_manager_v1") {
            Some(_) => Some(bind(&globals, &qh, 1..=1, ())?),
            None => None,
        };
    let viewporter: Option<wp_viewporter::WpViewporter> = match find_global(&list, "wp_viewporter")
    {
        Some(_) => Some(bind(&globals, &qh, 1..=1, ())?),
        None => None,
    };

    let mut outputs: Vec<OutputSlot> = Vec::new();
    // `GlobalList::bind` always picks the first global with a matching
    // interface, which would bind every slot to the same monitor. Bind each
    // `wl_output` by name so multi-monitor setups get one surface per output.
    for global in list.iter().filter(|global| global.interface == "wl_output") {
        let idx = outputs.len();
        let version = global.version.clamp(1, 4);
        let output: wl_output::WlOutput = globals.registry().bind(global.name, version, &qh, idx);
        outputs.push(OutputSlot {
            output,
            info: OutputInfo::default(),
            frame: None,
        });
    }
    if outputs.is_empty() {
        return Err("no outputs were advertised".to_owned());
    }
    let captures = (0..outputs.len())
        .map(|_| CaptureSlot::default())
        .collect::<Vec<_>>();

    let mut app = App {
        compositor,
        shm,
        layer_shell,
        fractional_manager,
        viewporter,
        screencopy,
        _seat: seat,
        wl_pointer: None,
        wl_keyboard: None,
        outputs,
        captures,
        surfaces: Vec::new(),
        active: None,
        pointer_pos: (0.0, 0.0),
        outcome: None,
    };

    queue
        .roundtrip(&mut app)
        .map_err(|error| format!("could not query outputs: {error}"))?;
    for output in &app.outputs {
        if output.info.mode_width <= 0 || output.info.mode_height <= 0 {
            return Err("an output did not report a mode".to_owned());
        }
    }
    if app.wl_pointer.is_none() {
        return Err("the seat has no pointer".to_owned());
    }

    app.capture_outputs(&mut queue, &qh)?;
    app.create_surfaces(&qh)?;

    loop {
        app.process(&qh)?;
        if app.outcome.is_some() {
            break;
        }
        queue
            .blocking_dispatch(&mut app)
            .map_err(|error| format!("overlay event loop failed: {error}"))?;
    }

    let outcome = app.outcome.take().unwrap_or(PickOutcome::Failed(
        "overlay ended without a result".to_owned(),
    ));
    match outcome {
        PickOutcome::Picked(color) => Ok(Some(color)),
        PickOutcome::Cancelled => Ok(None),
        PickOutcome::Failed(reason) => Err(reason),
    }
}

fn find_global<'a>(
    globals: &'a [wayland_client::globals::Global],
    interface: &str,
) -> Option<&'a wayland_client::globals::Global> {
    globals.iter().find(|global| global.interface == interface)
}

fn bind<I, U>(
    globals: &GlobalList,
    qh: &QueueHandle<App>,
    version: RangeInclusive<u32>,
    udata: U,
) -> Result<I, String>
where
    I: Proxy + 'static,
    U: Send + Sync + 'static,
    App: Dispatch<I, U> + 'static,
{
    globals
        .bind(qh, version, udata)
        .map_err(|error| format!("could not bind global: {error}"))
}

impl App {
    fn capture_outputs(
        &mut self,
        queue: &mut EventQueue<Self>,
        qh: &QueueHandle<Self>,
    ) -> Result<(), String> {
        for (idx, output) in self.outputs.iter().enumerate() {
            let frame = self.screencopy.capture_output(0, &output.output, qh, idx);
            self.captures[idx].frame = Some(frame);
        }

        while !self.captures.iter().all(|capture| capture.done) {
            queue
                .blocking_dispatch(self)
                .map_err(|error| format!("screen capture failed: {error}"))?;
        }

        for idx in 0..self.captures.len() {
            if let Some(error) = self.captures[idx].error.take() {
                return Err(error);
            }
            let Some(pixels) = self.captures[idx].pixels.take() else {
                return Err("screen capture did not produce pixels".to_owned());
            };
            self.outputs[idx].frame = Some(pixels);
            if let Some(frame) = self.captures[idx].frame.take() {
                frame.destroy();
            }
        }
        Ok(())
    }

    fn create_surfaces(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        let mut surfaces = Vec::with_capacity(self.outputs.len());
        for (idx, output) in self.outputs.iter_mut().enumerate() {
            let Some(frame) = output.frame.take() else {
                return Err("missing captured frame".to_owned());
            };
            let surface = self.compositor.create_surface(qh, ());
            let fractional_scale = self
                .fractional_manager
                .as_ref()
                .map(|manager| manager.get_fractional_scale(&surface, qh, idx));
            let viewport = self
                .viewporter
                .as_ref()
                .map(|viewporter| viewporter.get_viewport(&surface, qh, ()));
            let layer = self.layer_shell.get_layer_surface(
                &surface,
                Some(&output.output),
                zwlr_layer_shell_v1::Layer::Overlay,
                LAYER_NAMESPACE.to_owned(),
                qh,
                idx,
            );
            layer.set_size(0, 0);
            layer.set_anchor(
                zwlr_layer_surface_v1::Anchor::Top
                    | zwlr_layer_surface_v1::Anchor::Bottom
                    | zwlr_layer_surface_v1::Anchor::Left
                    | zwlr_layer_surface_v1::Anchor::Right,
            );
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(
                zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
            );
            surface.commit();

            surfaces.push(SurfaceSlot {
                surface,
                _layer: layer,
                _fractional_scale: fractional_scale,
                viewport,
                logical_w: 0,
                logical_h: 0,
                fractional_scale_factor: None,
                configured: false,
                pending_setup: false,
                pending_redraw: false,
                callback_pending: false,
                callback: None,
                canvases: None,
                base: Vec::new(),
                frame,
                old_bounds: None,
                drawn_pointer: None,
            });
        }
        self.surfaces = surfaces;
        Ok(())
    }

    fn process(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        for idx in 0..self.surfaces.len() {
            if self.surfaces[idx].configured
                && (self.surfaces[idx].pending_setup || self.surfaces[idx].canvases.is_none())
            {
                self.setup_canvas(idx, qh)?;
            }
            if !self.surfaces[idx].pending_redraw
                || self.surfaces[idx].callback_pending
                || self.surfaces[idx].canvases.is_none()
            {
                continue;
            }
            let target = (self.active == Some(idx)).then_some(self.pointer_pos);
            let should_draw = match target {
                Some(position) => self.surfaces[idx].drawn_pointer != Some(position),
                None => self.surfaces[idx].old_bounds.is_some(),
            };
            if should_draw {
                self.draw_surface(idx, target, qh)?;
            } else {
                self.surfaces[idx].pending_redraw = false;
            }
        }
        Ok(())
    }

    fn setup_canvas(&mut self, idx: usize, qh: &QueueHandle<Self>) -> Result<(), String> {
        let logical_w = self.surfaces[idx].logical_w;
        let logical_h = self.surfaces[idx].logical_h;
        if logical_w == 0 || logical_h == 0 {
            return Err("overlay surface has zero size".to_owned());
        }
        let int_scale = self.outputs[idx].info.scale.max(1);
        let use_fractional = self.surfaces[idx].viewport.is_some();
        let fractional = if use_fractional {
            self.surfaces[idx].fractional_scale_factor
        } else {
            None
        };
        let (buffer_w, buffer_h) = buffer_size(logical_w, logical_h, fractional, int_scale);
        let dst_w = i32::try_from(logical_w).map_err(|_| "overlay is too wide".to_owned())?;
        let dst_h = i32::try_from(logical_h).map_err(|_| "overlay is too tall".to_owned())?;

        if let Some([first, _]) = self.surfaces[idx].canvases.as_ref()
            && first.width == buffer_w
            && first.height == buffer_h
        {
            if let Some(viewport) = self.surfaces[idx].viewport.as_ref() {
                viewport.set_destination(dst_w, dst_h);
            }
            self.surfaces[idx].pending_setup = false;
            return Ok(());
        }

        let base = build_base(&self.surfaces[idx].frame, buffer_w, buffer_h)
            .map_err(|error| error.to_string())?;
        let stride = buffer_w
            .checked_mul(4)
            .ok_or_else(|| "overlay buffer is too wide".to_owned())?;
        let size = (stride as usize)
            .checked_mul(buffer_h as usize)
            .ok_or_else(|| "overlay buffer is too large".to_owned())?;
        let width_i32 =
            i32::try_from(buffer_w).map_err(|_| "overlay buffer is too wide".to_owned())?;
        let height_i32 =
            i32::try_from(buffer_h).map_err(|_| "overlay buffer is too tall".to_owned())?;
        let stride_i32 =
            i32::try_from(stride).map_err(|_| "overlay stride is too large".to_owned())?;

        let mut canvases = Vec::with_capacity(2);
        for _ in 0..2 {
            let file = create_shm_file(size)?;
            // Both buffers start as a full copy of the frozen screen. The
            // first pointer update draws into the second buffer, so it must
            // already contain the background outside the damaged region.
            file.write_all_at(&base, 0)
                .map_err(|error| format!("could not fill overlay buffer: {error}"))?;
            let surface = ImageSurface::create_for_data(
                base.clone(),
                Format::Rgb24,
                width_i32,
                height_i32,
                stride_i32,
            )
            .map_err(|error| format!("could not create overlay canvas: {error}"))?;
            let busy = Arc::new(AtomicBool::new(false));
            let buffer = create_shm_buffer(
                &self.shm,
                &file,
                BufferSpec {
                    width: buffer_w,
                    height: buffer_h,
                    stride,
                    format: wl_shm::Format::Xrgb8888,
                },
                qh,
                busy.clone(),
            )?;
            canvases.push(Canvas {
                surface,
                file,
                buffer,
                busy,
                width: buffer_w,
                height: buffer_h,
            });
        }
        let [first, second] = <[Canvas; 2]>::try_from(canvases)
            .map_err(|_| "could not allocate overlay buffers".to_owned())?;

        let slot = &mut self.surfaces[idx];
        if let Some(old) = slot.canvases.take() {
            for canvas in old {
                canvas.buffer.destroy();
            }
        }
        first.busy.store(true, Ordering::Release);
        if let Some(viewport) = slot.viewport.as_ref() {
            viewport.set_destination(dst_w, dst_h);
        } else if fractional.is_none() && int_scale > 1 {
            slot.surface.set_buffer_scale(int_scale);
        }
        slot.surface.attach(Some(&first.buffer), 0, 0);
        slot.surface.damage_buffer(0, 0, width_i32, height_i32);
        slot.surface.commit();

        slot.canvases = Some([first, second]);
        slot.base = base;
        slot.old_bounds = None;
        slot.drawn_pointer = None;
        slot.pending_setup = false;
        slot.pending_redraw = true;
        Ok(())
    }

    fn draw_surface(
        &mut self,
        idx: usize,
        target: Option<(f64, f64)>,
        qh: &QueueHandle<Self>,
    ) -> Result<(), String> {
        let SurfaceSlot {
            surface: wl_surface,
            viewport,
            logical_w,
            logical_h,
            canvases,
            base,
            frame,
            old_bounds,
            drawn_pointer,
            callback,
            callback_pending,
            pending_redraw,
            ..
        } = &mut self.surfaces[idx];
        let Some(canvases) = canvases.as_mut() else {
            return Ok(());
        };
        let slot = if !canvases[0].busy.load(Ordering::Acquire) {
            0
        } else if !canvases[1].busy.load(Ordering::Acquire) {
            1
        } else {
            *pending_redraw = true;
            return Ok(());
        };
        let Canvas {
            surface: cairo_surface,
            file,
            buffer,
            busy,
            width,
            height,
        } = &mut canvases[slot];

        let old = *old_bounds;
        let new_bounds = target.map(|position| loupe_bounds(position, *logical_w, *logical_h));
        let dirty_logical = match (old, new_bounds) {
            (Some(a), Some(b)) => a.union(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => {
                *pending_redraw = false;
                return Ok(());
            }
        };
        let Some(dirty) = to_buffer_rect(dirty_logical, *logical_w, *logical_h, *width, *height)
        else {
            *pending_redraw = false;
            return Ok(());
        };

        reset_canvas_region(cairo_surface, base, *width, dirty)
            .map_err(|error| error.to_string())?;
        if let Some(position) = target {
            let (sample_x, sample_y) = pixel_at(
                frame.width,
                frame.height,
                *logical_w,
                *logical_h,
                position.0,
                position.1,
            );
            let color = frame.color_at(sample_x, sample_y);
            let [r, g, b, _] = color.to_rgba8();
            let hex = hex_of([r, g, b]);
            draw_loupe(
                cairo_surface,
                *width,
                *height,
                *logical_w,
                *logical_h,
                frame,
                Some(position),
                &hex,
                [r, g, b],
            )
            .map_err(|error| error.to_string())?;
        }
        cairo_surface.flush();

        let stride = *width as usize * 4;
        {
            let data = cairo_surface
                .data()
                .map_err(|_| "overlay canvas is busy".to_owned())?;
            let x_bytes = dirty.x as usize * 4;
            let width_bytes = dirty.width as usize * 4;
            for row in dirty.y..dirty.y + dirty.height {
                let start = row as usize * stride + x_bytes;
                file.write_all_at(&data[start..start + width_bytes], start as u64)
                    .map_err(|error| format!("could not update overlay buffer: {error}"))?;
            }
        }

        if let Some(viewport) = viewport.as_ref() {
            let dst_w = i32::try_from(*logical_w).map_err(|_| "overlay is too wide".to_owned())?;
            let dst_h = i32::try_from(*logical_h).map_err(|_| "overlay is too tall".to_owned())?;
            viewport.set_destination(dst_w, dst_h);
        }
        if target.is_some() && !*callback_pending {
            *callback = Some(wl_surface.frame(qh, idx));
            *callback_pending = true;
        }
        busy.store(true, Ordering::Release);
        wl_surface.attach(Some(buffer), 0, 0);
        wl_surface.damage_buffer(
            i32::try_from(dirty.x).map_err(|_| "overlay damage is too large".to_owned())?,
            i32::try_from(dirty.y).map_err(|_| "overlay damage is too large".to_owned())?,
            i32::try_from(dirty.width).map_err(|_| "overlay damage is too large".to_owned())?,
            i32::try_from(dirty.height).map_err(|_| "overlay damage is too large".to_owned())?,
        );
        wl_surface.commit();
        *old_bounds = new_bounds;
        *drawn_pointer = target;
        *pending_redraw = false;
        Ok(())
    }

    fn surface_index(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.surfaces
            .iter()
            .position(|slot| &slot.surface == surface)
    }

    fn pick_at_pointer(&mut self) {
        let Some(idx) = self.active else {
            return;
        };
        let Some(slot) = self.surfaces.get(idx) else {
            return;
        };
        let (x, y) = pixel_at(
            slot.frame.width,
            slot.frame.height,
            slot.logical_w,
            slot.logical_h,
            self.pointer_pos.0,
            self.pointer_pos.1,
        );
        let color = slot.frame.color_at(x, y);
        self.outcome = Some(PickOutcome::Picked(color));
    }

    fn cancel(&mut self) {
        if self.outcome.is_none() {
            self.outcome = Some(PickOutcome::Cancelled);
        }
    }
}

fn capture_free_buffer(app: &mut App, idx: usize) {
    if let Some(raw) = app.captures[idx].raw.take() {
        raw.buffer.destroy();
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for App {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(slot) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { transform, .. } => {
                slot.info.transform = transform_from_wl(transform);
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                let current = matches!(
                    flags,
                    WEnum::Value(flags) if flags.contains(wl_output::Mode::Current)
                );
                if current || slot.info.mode_width == 0 {
                    slot.info.mode_width = width;
                    slot.info.mode_height = height;
                }
            }
            wl_output::Event::Scale { factor } => {
                slot.info.scale = factor.max(1);
            }
            _ => {}
        }
    }
}

fn transform_from_wl(transform: WEnum<wl_output::Transform>) -> OutputTransform {
    let WEnum::Value(value) = transform else {
        return OutputTransform::default();
    };
    let raw = value as u32;
    let rotation = raw & 0b11;
    let flipped = raw & 0b100 != 0;
    // `wl_output.transform` rotates counter-clockwise; `convert_frame` counts
    // clockwise turns. Flipped transforms compose as flip-then-rotate.
    let quarter_turns = if flipped {
        rotation
    } else {
        (4 - rotation) % 4
    };
    OutputTransform::new(quarter_turns as u8, flipped)
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for App {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        idx: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let idx = *idx;
        let Some(slot) = state.captures.get_mut(idx) else {
            return;
        };
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let WEnum::Value(wl_format) = format else {
                    slot.error = Some("compositor offered an unknown capture format".to_owned());
                    slot.done = true;
                    frame.destroy();
                    return;
                };
                let Some(raw_format) = RawFormat::from_wl(WEnum::Value(wl_format)) else {
                    slot.error =
                        Some("compositor offered an unsupported capture format".to_owned());
                    slot.done = true;
                    frame.destroy();
                    return;
                };
                let Some(size) = (stride as usize).checked_mul(height as usize) else {
                    slot.error = Some("captured frame is too large".to_owned());
                    slot.done = true;
                    frame.destroy();
                    return;
                };
                let file = match create_shm_file(size) {
                    Ok(file) => file,
                    Err(error) => {
                        slot.error = Some(error);
                        slot.done = true;
                        frame.destroy();
                        return;
                    }
                };
                let busy = Arc::new(AtomicBool::new(false));
                let buffer = match create_shm_buffer(
                    &state.shm,
                    &file,
                    BufferSpec {
                        width,
                        height,
                        stride,
                        format: wl_format,
                    },
                    qh,
                    busy,
                ) {
                    Ok(buffer) => buffer,
                    Err(error) => {
                        slot.error = Some(error);
                        slot.done = true;
                        frame.destroy();
                        return;
                    }
                };
                frame.copy(&buffer);
                slot.raw = Some(CaptureBuffer {
                    file,
                    buffer,
                    width,
                    height,
                    stride,
                    format: raw_format,
                });
            }
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                slot.y_invert = flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                let transform = state.outputs[idx].info.transform;
                let y_invert = slot.y_invert;
                let Some(raw) = slot.raw.take() else {
                    slot.error = Some("capture finished without a buffer".to_owned());
                    slot.done = true;
                    frame.destroy();
                    return;
                };
                let size = raw.stride as usize * raw.height as usize;
                let mut bytes = vec![0_u8; size];
                let result = raw
                    .file
                    .read_exact_at(&mut bytes, 0)
                    .map_err(|error| format!("could not read captured frame: {error}"))
                    .and_then(|()| {
                        convert_frame(
                            &bytes, raw.width, raw.height, raw.stride, raw.format, transform,
                            y_invert,
                        )
                    });
                raw.buffer.destroy();
                frame.destroy();
                match result {
                    Ok(pixels) => {
                        slot.pixels = Some(pixels);
                        slot.done = true;
                    }
                    Err(error) => {
                        slot.error = Some(error);
                        slot.done = true;
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                slot.error = Some("compositor failed to capture an output".to_owned());
                slot.done = true;
                capture_free_buffer(state, idx);
                frame.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, usize> for App {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let idx = *idx;
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                let fallback = {
                    let output = &state.outputs[idx].info;
                    let scale = f64::from(output.scale.max(1));
                    let (mode_w, mode_h) = if output.transform.quarter_turns % 2 == 1 {
                        (output.mode_height, output.mode_width)
                    } else {
                        (output.mode_width, output.mode_height)
                    };
                    let w = ((f64::from(mode_w) / scale).round() as u32).max(1);
                    let h = ((f64::from(mode_h) / scale).round() as u32).max(1);
                    (w, h)
                };
                let Some(slot) = state.surfaces.get_mut(idx) else {
                    return;
                };
                if width > 0 && height > 0 {
                    slot.logical_w = width;
                    slot.logical_h = height;
                } else {
                    slot.logical_w = fallback.0;
                    slot.logical_h = fallback.1;
                }
                slot.configured = true;
                slot.pending_setup = true;
            }
            zwlr_layer_surface_v1::Event::Closed if state.outcome.is_none() => {
                state.outcome = Some(PickOutcome::Failed(
                    "compositor closed the overlay".to_owned(),
                ));
            }
            _ => {}
        }
    }
}

impl Dispatch<WpFractionalScaleV1, usize> for App {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        let Some(slot) = state.surfaces.get_mut(*idx) else {
            return;
        };
        slot.fractional_scale_factor = Some(f64::from(scale.max(1)) / 120.0);
        if slot.configured && slot.viewport.is_some() {
            slot.pending_setup = true;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, usize> for App {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(slot) = state.surfaces.get_mut(*idx) else {
            return;
        };
        slot.callback_pending = false;
        slot.callback = None;
        let target = (state.active == Some(*idx)).then_some(state.pointer_pos);
        if target != slot.drawn_pointer || (target.is_none() && slot.old_bounds.is_some()) {
            slot.pending_redraw = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for App {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        busy: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            busy.store(false, Ordering::Release);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for App {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Pointer) && state.wl_pointer.is_none() {
                state.wl_pointer = Some(seat.get_pointer(qh, ()));
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) && state.wl_keyboard.is_none() {
                state.wl_keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for App {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                // A null cursor surface asks the compositor to hide the system
                // cursor while the loupe and crosshair act as the pointer.
                pointer.set_cursor(serial, None, 0, 0);
                if let Some(idx) = state.surface_index(&surface) {
                    if let Some(previous) = state.active.replace(idx)
                        && previous != idx
                    {
                        state.surfaces[previous].pending_redraw = true;
                    }
                    state.pointer_pos = (surface_x, surface_y);
                    state.surfaces[idx].pending_redraw = true;
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(idx) = state.active {
                    state.pointer_pos = (surface_x, surface_y);
                    state.surfaces[idx].pending_redraw = true;
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(idx) = state.surface_index(&surface) {
                    state.surfaces[idx].pending_redraw = true;
                    if state.active == Some(idx) {
                        state.active = None;
                    }
                }
            }
            wl_pointer::Event::Button {
                button,
                state: button_state,
                ..
            } => {
                let pressed =
                    matches!(button_state, WEnum::Value(wl_pointer::ButtonState::Pressed));
                if pressed {
                    match button {
                        BTN_LEFT => state.pick_at_pointer(),
                        BTN_RIGHT => state.cancel(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: key_state,
            ..
        } = event
            && key == KEY_ESC
            && matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed))
        {
            state.cancel();
        }
    }
}

delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
delegate_noop!(App: ignore wl_surface::WlSurface);
delegate_noop!(App: ignore wp_viewporter::WpViewporter);
delegate_noop!(App: ignore wp_viewport::WpViewport);
delegate_noop!(App: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(App: ignore ZwlrLayerShellV1);
delegate_noop!(App: ignore ZwlrScreencopyManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_map_to_clockwise_turns() {
        let map = |value: wl_output::Transform| {
            let transform = transform_from_wl(WEnum::Value(value));
            (transform.quarter_turns, transform.flipped)
        };
        assert_eq!(map(wl_output::Transform::Normal), (0, false));
        assert_eq!(map(wl_output::Transform::_90), (3, false));
        assert_eq!(map(wl_output::Transform::_180), (2, false));
        assert_eq!(map(wl_output::Transform::_270), (1, false));
        assert_eq!(map(wl_output::Transform::Flipped), (0, true));
        assert_eq!(map(wl_output::Transform::Flipped90), (1, true));
        assert_eq!(map(wl_output::Transform::Flipped180), (2, true));
        assert_eq!(map(wl_output::Transform::Flipped270), (3, true));
    }
}
