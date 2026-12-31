//! Shared Hexrain cell, light and transition scatter passes, then color per output.
use std::ffi::CStr;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::{fs, io, mem};

use smithay::backend::egl::ffi::egl;
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::{
    GlesRenderer, GlesTexture,
    ffi::{self as gl, Gles2},
};

use super::{Uniforms, scene::Frame};

mod program;
#[cfg(feature = "backdrop")]
pub(in crate::wallpaper) use program::preview_uniforms;
mod state;

const COLOR: usize = 2;
const SCATTER: usize = 3;
const DESKTOP: usize = 4;
const SHADERS: [&str; 5] = [
    "chrome_hexrain_cells.frag",
    "chrome_hexrain_light.frag",
    "chrome_hexrain.frag",
    "chrome_hexrain_scatter.frag",
    "chrome_hexrain_desktop.frag",
];

#[derive(Default)]
struct Objects {
    programs: [u32; SHADERS.len()],
    textures: [u32; 3],
    framebuffer: u32,
    vao: u32,
}

impl Objects {
    #[expect(
        unsafe_code,
        reason = "discard private texture storage on resize or failed draw"
    )]
    fn discard_textures(&mut self, gl: &Gles2) {
        // SAFETY: the current context owns these names. Zero is ignored.
        unsafe {
            gl.DeleteTextures(3, mem::take(&mut self.textures).as_ptr());
        }
    }

    #[expect(unsafe_code, reason = "release pipeline-owned GLES objects")]
    fn delete(mut self, gl: &Gles2) {
        self.discard_textures(gl);
        // SAFETY: called only in the creating context. Ownership is consumed,
        // array counts match storage, and unallocated names are zero.
        unsafe {
            for program in self.programs {
                if program != 0 {
                    gl.DeleteProgram(program);
                }
            }
            gl.DeleteFramebuffers(1, &raw const self.framebuffer);
            gl.DeleteVertexArrays(1, &raw const self.vao);
        }
    }
}

// WallpaperBackend is Send. A drop off the render thread defers deletion to
// the next Hexrain use of this context. EGL frees remaining objects at teardown.
type Pending = Mutex<Vec<(usize, Objects)>>;

pub(super) struct Pipeline {
    objects: Objects,
    uniforms: [Vec<program::Uniform>; SHADERS.len()],
    sizes: Option<[[i32; 2]; 3]>,
    cell_format: u32,
    pub(super) scaled_turns: bool,
    context: usize,
    pending: Weak<Pending>,
    gl: Box<Gles2>,
}

impl Drop for Pipeline {
    #[expect(
        unsafe_code,
        reason = "check thread-local EGL context before GLES deletion"
    )]
    fn drop(&mut self) {
        let Some(pending) = self.pending.upgrade() else {
            return;
        };
        let objects = mem::take(&mut self.objects);
        // SAFETY: Smithay initialized EGL. GetCurrentContext takes no
        // pointers and returns null when this thread has no current context.
        if unsafe { egl::GetCurrentContext() }.addr() == self.context {
            objects.delete(&self.gl);
        } else {
            pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((self.context, objects));
        }
    }
}

impl Pipeline {
    #[expect(
        unsafe_code,
        reason = "allocate GLES objects in Smithay's current context"
    )]
    pub(super) fn new(renderer: &mut GlesRenderer, dir: &Path) -> io::Result<Self> {
        let egl = renderer.egl_context();
        let context = egl.get_context_handle().addr();
        let pending = Arc::downgrade(
            egl.user_data()
                .get_or_insert_threadsafe(Arc::<Pending>::default),
        );
        renderer
            .with_context(|gl| {
                let mut pipeline = Self {
                    objects: Objects::default(),
                    uniforms: Default::default(),
                    sizes: None,
                    cell_format: cell_format(gl)?,
                    scaled_turns: false,
                    context,
                    pending,
                    gl: Box::new(gl.clone()),
                };
                pipeline.cleanup(gl);
                let objects = &mut pipeline.objects;
                // SAFETY: GLES 3 context current throughout initialization. Each
                // generated name is recorded immediately for Drop on any error.
                unsafe {
                    gl.GenVertexArrays(1, &raw mut objects.vao);
                    gl.GenFramebuffers(1, &raw mut objects.framebuffer);
                }
                if objects.vao == 0 || objects.framebuffer == 0 {
                    return Err(io::Error::other(
                        "cannot allocate Hexrain VAO or framebuffer",
                    ));
                }
                for (i, name) in SHADERS.iter().enumerate() {
                    let path = dir.join(name);
                    // Original DMS bundles only have cells, light and color.
                    if i == DESKTOP && !path.try_exists()? {
                        continue;
                    }
                    if i == SCATTER
                        && !pipeline.uniforms[COLOR]
                            .iter()
                            .any(|u| u.name == "scatterTex")
                    {
                        continue;
                    }
                    let source = fs::read_to_string(&path).map_err(|e| {
                        io::Error::new(e.kind(), format!("{}: {e}", path.display()))
                    })?;
                    // SAFETY: current context, ownership transferred to pipeline.
                    let id = unsafe { gl.CreateProgram() };
                    if id == 0 {
                        return Err(io::Error::other("cannot allocate Hexrain program"));
                    }
                    objects.programs[i] = id;
                    pipeline.uniforms[i] = program::link(gl, id, &source)
                        .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
                }
                // Original bundles assume one fragment per canvas pixel.
                pipeline.scaled_turns = pipeline.uniforms[COLOR]
                    .iter()
                    .any(|u| u.name == "turnPitch");
                // Cell geometry belongs to the entire desktop. Only
                // the final color pass sees the individual monitor viewport.
                for uniform in &mut pipeline.uniforms[0] {
                    if uniform.name == "windowGeom" {
                        "canvasGeom".clone_into(&mut uniform.name);
                    }
                }
                check_error(gl)?;
                Ok(pipeline)
            })
            .map_err(io::Error::other)?
    }

    fn cleanup(&self, gl: &Gles2) {
        if let Some(pending) = self.pending.upgrade() {
            let mut queue = pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (_, objects) in queue.extract_if(.., |(context, _)| *context == self.context) {
                objects.delete(gl);
            }
        }
    }

    pub(super) fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        frame: &Frame,
        target: &GlesTexture,
        update: bool,
    ) -> io::Result<()> {
        if renderer.egl_context().get_context_handle().addr() != self.context
            || self.pending.strong_count() == 0
        {
            return Err(io::Error::other("Hexrain renderer changed"));
        }
        renderer
            .with_context(|gl| {
                self.cleanup(gl);
                let guard = state::State::enter(gl, self.objects.vao, self.objects.framebuffer);
                let result = self.render(gl, frame, target, update);
                drop(guard);
                let gl_status = check_error(gl);
                let status = result.and(gl_status);
                if status.is_err() {
                    self.objects.discard_textures(gl);
                    self.sizes = None;
                }
                status
            })
            .map_err(io::Error::other)?
    }

    #[expect(unsafe_code, reason = "bind the shared textures for the color pass")]
    fn render(
        &mut self,
        gl: &Gles2,
        frame: &Frame,
        target: &GlesTexture,
        update: bool,
    ) -> io::Result<()> {
        let stage = frame.values["hsStage"][0];
        let closing = frame.values["hsClose"][0];
        let reversing = stage >= 3. && closing > 0.;
        let moving = reversing || (stage.fract() != 0. && closing < 0.16);
        let scatter = self.objects.programs[SCATTER] != 0;
        let sizes = [
            frame.cells,
            frame.light,
            if scatter { frame.scatter } else { [1, 1] },
        ];
        let resized = self.sizes != Some(sizes);
        if resized {
            self.resize(gl, sizes)?;
        }
        // Only moving tiles scatter light. At rest the color shader never
        // samples unit 3, and the desktop has its own specialized program.
        for (i, (unit, pass)) in [
            (gl::TEXTURE1, 0),
            (gl::TEXTURE2, 1),
            (gl::TEXTURE3, SCATTER),
        ]
        .into_iter()
        .enumerate()
        {
            let texture = self.objects.textures[i];
            // SAFETY: State saves these units. Each pass can only sample
            // textures produced by earlier passes, never its own attachment.
            unsafe {
                gl.ActiveTexture(unit);
                gl.BindTexture(gl::TEXTURE_2D, texture);
            }
            if (update || resized) && (pass != SCATTER || (scatter && moving)) {
                self.pass(gl, pass, texture, sizes[i], &frame.values)?;
            }
        }
        self.sizes = Some(sizes);
        let size = target.size();
        let color = if self.objects.programs[DESKTOP] != 0 && stage >= 3.0 && closing == 0. {
            DESKTOP
        } else {
            COLOR
        };
        self.pass(gl, color, target.tex_id(), [size.w, size.h], &frame.values)
    }

    #[expect(
        unsafe_code,
        reason = "allocate immutable floating-point GLES textures"
    )]
    fn resize(&mut self, gl: &Gles2, sizes: [[i32; 2]; 3]) -> io::Result<()> {
        if sizes.iter().flatten().any(|&n| n <= 0) {
            return Err(io::Error::other("invalid Hexrain texture size"));
        }
        self.objects.discard_textures(gl);
        let textures = &mut self.objects.textures;
        // SAFETY: the pipeline owns exactly three texture names. State leaves
        // unit 3 active and restores its binding even on allocation errors.
        unsafe {
            gl.GenTextures(3, textures.as_mut_ptr());
            for (i, (format, filter)) in [
                (self.cell_format, gl::NEAREST),
                (gl::RGBA16F, gl::LINEAR),
                (gl::RGBA16F, gl::LINEAR),
            ]
            .into_iter()
            .enumerate()
            {
                let [w, h] = sizes[i];
                if textures[i] == 0 {
                    return Err(io::Error::other("cannot allocate Hexrain texture"));
                }
                gl.BindTexture(gl::TEXTURE_2D, textures[i]);
                gl.TexStorage2D(gl::TEXTURE_2D, 1, format, w, h);
                for (key, value) in [
                    (gl::TEXTURE_MIN_FILTER, filter),
                    (gl::TEXTURE_MAG_FILTER, filter),
                    (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE),
                    (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE),
                ] {
                    gl.TexParameteri(gl::TEXTURE_2D, key, value.cast_signed());
                }
            }
        }
        check_error(gl)
    }

    #[expect(unsafe_code, reason = "attach a live texture to our draw framebuffer")]
    fn pass(
        &self,
        gl: &Gles2,
        i: usize,
        texture: u32,
        [w, h]: [i32; 2],
        values: &Uniforms,
    ) -> io::Result<()> {
        // SAFETY: State bound our private FBO. The data texture or borrowed
        // output is live through the draw and detached before returning.
        unsafe {
            gl.FramebufferTexture2D(
                gl::DRAW_FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                texture,
                0,
            );
            let status = gl.CheckFramebufferStatus(gl::DRAW_FRAMEBUFFER);
            if status != gl::FRAMEBUFFER_COMPLETE {
                return Err(io::Error::other(format!(
                    "{}: incomplete framebuffer {status:#x}",
                    SHADERS[i]
                )));
            }
            gl.Viewport(0, 0, w, h);
        }
        program::draw(gl, self.objects.programs[i], &self.uniforms[i], values)
    }
}

#[expect(
    unsafe_code,
    reason = "inspect the current GLES version and color buffer support"
)]
fn cell_format(gl: &Gles2) -> io::Result<u32> {
    // SAFETY: GetString returns context-owned NUL-terminated strings valid
    // until context destruction. Reject null before borrowing either one.
    let string = |key| unsafe {
        let p = gl.GetString(key);
        if p.is_null() {
            return Err(io::Error::other("missing GLES information"));
        }
        CStr::from_ptr(p.cast()).to_str().map_err(io::Error::other)
    };
    if !string(gl::VERSION)?.starts_with("OpenGL ES 3.") {
        return Err(io::Error::other("Hexrain requires GLES 3"));
    }
    Ok(
        if string(gl::EXTENSIONS)?
            .split_ascii_whitespace()
            .any(|ext| ext == "GL_EXT_color_buffer_float")
        {
            gl::RGBA32F
        } else {
            gl::RGBA16F
        },
    )
}

#[expect(unsafe_code, reason = "report GLES errors from the current context")]
fn check_error(gl: &Gles2) -> io::Result<()> {
    // SAFETY: called only in with_context, no pointer arguments.
    let error = unsafe { gl.GetError() };
    if error == gl::NO_ERROR {
        Ok(())
    } else {
        Err(io::Error::other(format!("Hexrain GLES error {error:#x}")))
    }
}
