//! Preserve Smithay state across the entire sequence, including early exits.
use smithay::backend::renderer::gles::ffi::{self as gl, Gles2};

const TESTS: [u32; 6] = [
    gl::BLEND,
    gl::SCISSOR_TEST,
    gl::DEPTH_TEST,
    gl::STENCIL_TEST,
    gl::CULL_FACE,
    gl::RASTERIZER_DISCARD,
];

pub(super) struct State<'a> {
    gl: &'a Gles2,
    framebuffer: u32,
    program: u32,
    vao: u32,
    viewport: [i32; 4],
    mask: [u8; 4],
    enabled: [u8; TESTS.len()],
    active: u32,
    units: [(u32, u32); 3],
}

impl<'a> State<'a> {
    #[expect(unsafe_code, reason = "save GLES state and isolate the draw")]
    pub(super) fn enter(gl: &'a Gles2, vao: u32, framebuffer: u32) -> Self {
        // SAFETY: called in with_context on GLES 3. All binding queries
        // below are scalar. Viewport and color mask each write four values.
        // Only draw framebuffer state changes, leaving read binding intact.
        unsafe {
            let binding = |key| {
                let mut value = 0_i32;
                gl.GetIntegerv(key, &raw mut value);
                value.cast_unsigned()
            };
            let mut viewport = [0; 4];
            let mut mask = [0; 4];
            gl.GetIntegerv(gl::VIEWPORT, viewport.as_mut_ptr());
            gl.GetBooleanv(gl::COLOR_WRITEMASK, mask.as_mut_ptr());
            let saved = Self {
                gl,
                viewport,
                mask,
                program: binding(gl::CURRENT_PROGRAM),
                vao: binding(gl::VERTEX_ARRAY_BINDING),
                framebuffer: binding(gl::DRAW_FRAMEBUFFER_BINDING),
                enabled: TESTS.map(|test| gl.IsEnabled(test)),
                active: binding(gl::ACTIVE_TEXTURE),
                units: [1, 2, 3].map(|unit| {
                    gl.ActiveTexture(gl::TEXTURE0 + unit);
                    let pair = (
                        binding(gl::TEXTURE_BINDING_2D),
                        binding(gl::SAMPLER_BINDING),
                    );
                    gl.BindSampler(unit, 0);
                    pair
                }),
            };
            for test in TESTS {
                gl.Disable(test);
            }
            gl.ColorMask(gl::TRUE, gl::TRUE, gl::TRUE, gl::TRUE);
            gl.BindVertexArray(vao);
            gl.BindFramebuffer(gl::DRAW_FRAMEBUFFER, framebuffer);
            saved
        }
    }
}

impl Drop for State<'_> {
    #[expect(unsafe_code, reason = "restore the calling renderer's GLES bindings")]
    fn drop(&mut self) {
        let gl = self.gl;
        let [x, y, w, h] = self.viewport;
        let [red, green, blue, alpha] = self.mask;
        // SAFETY: this guard is dropped inside the same with_context call.
        // Saved bindings belong to the caller. Detach our last
        // target so the FBO never extends a borrowed texture's lifetime.
        unsafe {
            gl.FramebufferTexture2D(
                gl::DRAW_FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                0,
                0,
            );
            gl.BindFramebuffer(gl::DRAW_FRAMEBUFFER, self.framebuffer);
            gl.BindVertexArray(self.vao);
            // Smithay can delete a still-bound program. Switching to the
            // first pass then releases it, so that name cannot be rebound.
            if self.program != 0 && gl.IsProgram(self.program) == gl::TRUE {
                gl.UseProgram(self.program);
            } else {
                gl.UseProgram(0);
            }
            gl.Viewport(x, y, w, h);
            gl.ColorMask(red, green, blue, alpha);
            for (test, enabled) in TESTS.into_iter().zip(self.enabled) {
                if enabled == gl::TRUE {
                    gl.Enable(test);
                }
            }
            for (unit, (tex, sampler)) in [1, 2, 3].into_iter().zip(self.units) {
                gl.ActiveTexture(gl::TEXTURE0 + unit);
                gl.BindTexture(gl::TEXTURE_2D, tex);
                gl.BindSampler(unit, sampler);
            }
            gl.ActiveTexture(self.active);
        }
    }
}
