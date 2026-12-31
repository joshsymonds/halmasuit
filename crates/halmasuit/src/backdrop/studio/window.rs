//! Single-window Wayland host. Smithay draws offscreen and egui presents
//! on the same GLES context, on the event-loop thread.
use std::{
    collections::HashMap,
    io,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{TextureId, ViewportCommand, ViewportId};
use glow::HasContext;
use glutin::{
    config::{Api, AsRawConfig, ConfigTemplateBuilder, RawConfig},
    context::{
        AsRawContext, ContextApi, ContextAttributesBuilder, PossiblyCurrentContext, RawContext,
        Version,
    },
    display::{AsRawDisplay, Display, DisplayApiPreference, GetGlDisplay, RawDisplay},
    prelude::*,
    surface::{Surface, SurfaceAttributesBuilder, WindowSurface},
};
use glutin_winit::GlWindow;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use smithay::backend::{egl::EGLContext, renderer::gles::GlesRenderer};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    platform::wayland::{EventLoopBuilderExtWayland, WindowAttributesExtWayland},
    window::{Window, WindowId},
};

pub trait App {
    /// Draw and publish all heads before constructing UI shapes.
    fn prepare(&mut self);
    /// Includes contention with a profiler in another Studio process.
    fn profiling(&self) -> bool;
    fn update(&mut self, root: &mut egui::Ui, textures: &[TextureId]);
    /// Live GL_TEXTURE_2D names owned by the scene.
    fn textures(&self) -> Vec<u32>;
    /// Return false to keep editing (e.g. to confirm unsaved changes).
    fn close_requested(&mut self) -> bool;
    fn swapped(&mut self);
}

type Builder = Box<dyn FnOnce(GlesRenderer) -> io::Result<Box<dyn App>>>;

pub fn run(
    build: impl FnOnce(GlesRenderer) -> io::Result<Box<dyn App>> + 'static,
) -> io::Result<()> {
    let events = EventLoop::builder()
        .with_wayland()
        .build()
        .map_err(io::Error::other)?;
    let mut host = Host {
        build: Some(Box::new(build)),
        studio: None,
        result: Ok(()),
    };
    events.run_app(&mut host).map_err(io::Error::other)?;
    host.result
}

struct Host {
    build: Option<Builder>,
    studio: Option<Studio>,
    result: io::Result<()>,
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if let Some(build) = self.build.take() {
            match Studio::new(events, build) {
                Ok(studio) => self.studio = Some(studio),
                Err(error) => {
                    self.result = Err(error);
                    events.exit();
                }
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(studio) = &mut self.studio else {
            return;
        };
        let window = &studio.gpu.window;
        match event {
            WindowEvent::CloseRequested => {
                if studio.app.close_requested() {
                    events.exit();
                } else {
                    studio.redraw.input = true;
                }
            }
            WindowEvent::RedrawRequested => self.update(events, true),
            _ => {
                if matches!(
                    event,
                    WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                ) {
                    window.resize_surface(&studio.gpu.surface, &studio.gpu.context);
                }
                if studio.input.on_window_event(window, &event).repaint {
                    studio.redraw.input = true;
                }
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        // Wayland can withhold frame callbacks while hidden. Keep servicing
        // attached clients without blocking on an invisible buffer swap.
        if self
            .studio
            .as_ref()
            .is_some_and(|s| Instant::now() >= s.deadline)
            && !events.exiting()
        {
            self.update(events, false);
        }
        if let Some(studio) = &self.studio {
            if studio.redraw.requested(studio.app.profiling()) {
                studio.gpu.window.request_redraw();
            }
            events.set_control_flow(ControlFlow::WaitUntil(studio.deadline));
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.studio = None;
    }
}

impl Host {
    fn update(&mut self, events: &ActiveEventLoop, present: bool) {
        if let Some(studio) = &mut self.studio {
            match studio.update(present) {
                Ok(true) => events.exit(),
                Ok(false) => (),
                Err(error) => {
                    self.result = Err(error);
                    events.exit();
                }
            }
            studio.deadline = Instant::now() + Duration::from_millis(100);
        }
    }
}

// Keep the deadline ticking for IPC and CPU UI even when no swap is due.
// A queued Wayland redraw may arrive after profiling has started.
#[derive(Default)]
struct Redraw {
    input: bool,
}

impl Redraw {
    const fn requested(&self, profiling: bool) -> bool {
        self.input || !profiling
    }

    const fn take(&mut self, profiling: bool) -> bool {
        let requested = self.requested(profiling);
        self.input = false;
        requested
    }
}

// Field order keeps the external EGL objects alive until both renderers drop.
struct Studio {
    app: Box<dyn App>,
    input: egui_winit::State,
    ctx: egui::Context,
    painter: egui_glow::Painter,
    textures: Textures,
    pending: egui::TexturesDelta,
    redraw: Redraw,
    gpu: Gpu,
    deadline: Instant,
}

impl Studio {
    fn new(events: &ActiveEventLoop, build: Builder) -> io::Result<Self> {
        let (gpu, renderer) = Gpu::new(events)?;
        let app = build(renderer)?;
        gpu.current()?;
        let painter = gpu.painter()?;
        let ctx = egui::Context::default();
        ctx.set_fonts(super::fonts::load()?);
        ctx.options_mut(|opts| opts.max_passes = std::num::NonZeroUsize::MIN);
        let input = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            &gpu.window,
            None,
            gpu.window.theme(),
            Some(painter.max_texture_side()),
        );
        Ok(Self {
            app,
            input,
            ctx,
            painter,
            textures: Textures::default(),
            pending: egui::TexturesDelta::default(),
            redraw: Redraw::default(),
            gpu,
            deadline: Instant::now() + Duration::from_millis(100),
        })
    }

    fn update(&mut self, present: bool) -> io::Result<bool> {
        let window = &self.gpu.window;
        let size = window.inner_size();
        let mut input = self.input.take_egui_input(window);
        let viewport = input.viewports.entry(ViewportId::ROOT).or_default();
        egui_winit::update_viewport_info(viewport, &self.ctx, window, false);
        // Front and back buffers swap every frame. Register this frame's
        // actual names before emitting the UI meshes which reference them.
        let profiling = self.app.profiling();
        self.app.prepare();
        self.redraw.input |= profiling != self.app.profiling();
        self.textures
            .sync(&self.app.textures(), &mut self.painter)?;
        let output = self
            .ctx
            .run_ui(input, |root| self.app.update(root, &self.textures.ids));
        self.input
            .handle_platform_output(window, output.platform_output);
        if let Some(root) = output.viewport_output.get(&ViewportId::ROOT) {
            for command in &root.commands {
                if matches!(command, ViewportCommand::Close) {
                    return Ok(true);
                }
            }
            egui_winit::process_viewport_commands(
                &self.ctx,
                &mut egui::ViewportInfo::default(),
                root.commands.iter().cloned(),
                window,
                &mut Vec::new(),
            );
        }

        // CPU-only passes can grow the font atlas. Replay those patches in
        // order on the next paint, including when a peer held the GPU.
        self.pending.append(output.textures_delta);
        if !present
            || !self.redraw.take(self.app.profiling())
            || size.width == 0
            || size.height == 0
        {
            return Ok(false);
        }
        let Some(_guard) = super::isolation::interactive() else {
            self.redraw.input = true;
            return Ok(false);
        };
        self.gpu.current()?;
        self.textures
            .for_each_sample(|texture| configure_sampling(self.painter.gl(), texture));
        for (id, delta) in &self.pending.set {
            self.painter.set_texture(*id, delta);
        }
        let meshes = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        self.painter.clear(size.into(), [0.04, 0.05, 0.07, 1.0]);
        self.painter
            .paint_primitives(size.into(), output.pixels_per_point, &meshes);
        window.pre_present_notify();
        self.gpu
            .surface
            .swap_buffers(&self.gpu.context)
            .map_err(io::Error::other)?;
        self.app.swapped();
        for id in self.pending.free.drain(..) {
            if let TextureId::Managed(_) = id
                && let Some(texture) = self.painter.texture(id)
            {
                self.painter.free_texture(id);
                self.gpu.delete_managed(texture);
            }
        }
        self.pending.set.clear();
        Ok(false)
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        if self.gpu.current().is_ok() {
            self.painter.destroy();
        }
    }
}

#[derive(Default)]
struct Textures {
    live: HashMap<NonZeroU32, TextureId>,
    ids: Vec<TextureId>,
}

impl Textures {
    // Registration only changes the painter's map. Its private delete
    // dispatch is a no-op, so retiring a borrowed name needs no GL context.
    fn sync(&mut self, names: &[u32], painter: &mut egui_glow::Painter) -> io::Result<()> {
        self.live.retain(|name, id| {
            if names.contains(&name.get()) {
                true
            } else {
                painter.free_texture(*id);
                false
            }
        });
        self.ids.clear();
        for &name in names {
            let texture = NonZeroU32::new(name)
                .ok_or_else(|| io::Error::other("Invalid Studio texture 0"))?;
            self.track(texture, |native| painter.register_native_texture(native));
        }
        Ok(())
    }

    fn track(&mut self, name: NonZeroU32, register: impl FnOnce(glow::NativeTexture) -> TextureId) {
        let id = self
            .live
            .entry(name)
            .or_insert_with(|| register(glow::NativeTexture(name)));
        self.ids.push(*id);
    }

    // A newly allocated GL object may reuse a still-cached numeric name.
    // Only the egui ID survives reuse. Configure every live object on paint.
    fn for_each_sample(&self, mut configure: impl FnMut(glow::NativeTexture)) {
        for &name in self.live.keys() {
            configure(glow::NativeTexture(name));
        }
    }
}

#[expect(
    unsafe_code,
    reason = "configure sampling for Smithay's level-zero targets"
)]
fn configure_sampling(gl: &glow::Context, texture: glow::NativeTexture) {
    // Smithay allocates only level zero. The GLES default minification
    // filter needs mipmaps and would sample an incomplete texture as black.
    // SAFETY: The scene holds this texture in the current GLES context.
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR.cast_signed(),
        );
        for axis in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, axis, glow::CLAMP_TO_EDGE.cast_signed());
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

struct Gpu {
    gl: glow::Context,
    context: PossiblyCurrentContext,
    surface: Surface<WindowSurface>,
    window: Window,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let _ = self.context.make_not_current_in_place();
    }
}

impl Gpu {
    #[expect(
        unsafe_code,
        reason = "EGL borrows the Wayland window and Smithay borrows glutin's handles"
    )]
    fn new(events: &ActiveEventLoop) -> io::Result<(Self, GlesRenderer)> {
        let window = events
            .create_window(
                Window::default_attributes()
                    .with_title("Halmasuit Studio")
                    .with_name("org.halmasuit.Studio", "halmasuit-studio")
                    .with_inner_size(LogicalSize::new(1280, 800)),
            )
            .map_err(io::Error::other)?;
        let handle = window.display_handle().map_err(io::Error::other)?.as_raw();
        let native = window.window_handle().map_err(io::Error::other)?.as_raw();
        let template = ConfigTemplateBuilder::new().with_api(Api::GLES3).build();
        let attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(native));
        let surface_attrs = window
            .build_surface_attributes(SurfaceAttributesBuilder::default())
            .map_err(io::Error::other)?;
        // SAFETY: Window outlives its surface and context. All objects come
        // from the same Wayland EGL display and are used only on this thread.
        let (display, config, surface, context) = unsafe {
            let display =
                Display::new(handle, DisplayApiPreference::Egl).map_err(io::Error::other)?;
            let config = display
                .find_configs(template)
                .map_err(io::Error::other)?
                .next()
                .ok_or_else(|| io::Error::other("No Wayland EGL GLES 3 config"))?;
            let surface = display
                .create_window_surface(&config, &surface_attrs)
                .map_err(io::Error::other)?;
            let context = display
                .create_context(&config, &attrs)
                .map_err(io::Error::other)?
                .make_current(&surface)
                .map_err(io::Error::other)?;
            (display, config, surface, context)
        };
        let RawDisplay::Egl(dpy) = display.raw_display();
        let RawConfig::Egl(cfg) = config.raw_config();
        let RawContext::Egl(ctx) = context.raw_context();
        // SAFETY: The GLES context is current here. Smithay is a non-owning
        // user whose lifetime ends before glutin destroys the context.
        let (gl, renderer) = unsafe {
            let gl =
                glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            let egl = EGLContext::from_raw(dpy, cfg, ctx).map_err(io::Error::other)?;
            (gl, GlesRenderer::new(egl).map_err(io::Error::other)?)
        };
        Ok((
            Self {
                gl,
                context,
                surface,
                window,
            },
            renderer,
        ))
    }

    #[expect(
        unsafe_code,
        reason = "restore GL state after Smithay renders surfaceless"
    )]
    fn current(&self) -> io::Result<()> {
        self.context
            .make_current(&self.surface)
            .map_err(io::Error::other)?;
        // SAFETY: This thread just bound the window context.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // After surfaceless rendering the default framebuffer can still have
            // GL_NONE selected on NVIDIA. Restore the window buffers before painting.
            self.gl.draw_buffers(&[glow::BACK]);
            self.gl.read_buffer(glow::BACK);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
        Ok(())
    }

    #[expect(unsafe_code, reason = "load a private GL dispatch table for egui_glow")]
    fn painter(&self) -> io::Result<egui_glow::Painter> {
        // egui_glow takes ownership even of registered native names.
        // Its private dispatch can forget names but must never delete them.
        // Managed textures are freed through the real dispatch below, and
        // the context releases the final atlas at shutdown.
        const extern "system" fn forget(_: i32, _: *const u32) {}
        let display = self.context.display();
        // SAFETY: Called with this context current. The stub matches the
        // GLES glDeleteTextures(GLsizei, const GLuint*) ABI.
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                if name == c"glDeleteTextures" {
                    (forget as *const ()).cast()
                } else {
                    display.get_proc_address(name)
                }
            })
        };
        egui_glow::Painter::new(Arc::new(gl), "", None, false).map_err(io::Error::other)
    }

    #[expect(
        unsafe_code,
        reason = "release an egui-owned texture on its current context"
    )]
    fn delete_managed(&self, texture: glow::NativeTexture) {
        // SAFETY: Only managed names removed from this painter reach here.
        unsafe {
            self.gl.delete_texture(texture);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiling_stops_the_redraw_chain_but_allows_input_and_resume() {
        let mut redraw = Redraw::default();
        assert!(redraw.requested(false));
        assert!(!redraw.requested(true));
        redraw.input = true;
        assert!(redraw.requested(true));
        assert!(redraw.take(true));
        assert!(!redraw.take(true));
        assert!(!redraw.requested(true));
        assert!(redraw.requested(false));
    }

    #[test]
    fn reused_name_gets_sampling_even_on_a_registration_hit() {
        let mut textures = Textures::default();
        let mut registrations = 0;
        let mut samples = Vec::new();
        for _ in 0..2 {
            textures.track(NonZeroU32::MIN, |_| {
                registrations += 1;
                TextureId::User(7)
            });
            textures.for_each_sample(|texture| samples.push(texture.0));
        }
        assert_eq!(registrations, 1);
        assert_eq!(samples, [NonZeroU32::MIN; 2]);
    }
}
