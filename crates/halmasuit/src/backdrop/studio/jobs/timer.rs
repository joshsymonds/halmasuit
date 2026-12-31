//! Scene owns the renderer, so studio_gl::measure's borrowed-renderer
//! callback cannot call Scene::draw. Keep both barriers on this worker.
use super::{Scene, Timing, Value, io};
use crate::studio_gl::{device, preview_renderer};
use serde_json::json;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::gles::ffi;
use std::time::Instant;

pub(super) struct Offline {
    pub scene: Scene,
    pub device: Value,
    bits: i32,
}

impl Offline {
    pub fn new() -> io::Result<Self> {
        let mut renderer = preview_renderer()?;
        crate::audit_renderer()?;
        let (mut info, bits) = renderer.with_context(device).map_err(io::Error::other)?;
        let software = EGLDevice::device_for_display(renderer.egl_context().display())
            .ok()
            .map(|d| d.is_software());
        info["software"] = json!(software);
        // Unknown devices and software timers cannot establish GPU time.
        let bits = if software == Some(false) && (1..=64).contains(&bits) {
            bits
        } else {
            0
        };
        Ok(Self {
            scene: Scene::new(renderer)?,
            device: info,
            bits,
        })
    }

    #[expect(
        unsafe_code,
        reason = "offline GLES query with a completion barrier on the scene context"
    )]
    pub fn sample(&mut self, draft: &Value, ms: f64, layout: [u32; 3]) -> io::Result<Timing> {
        let bits = self.bits;
        let mut query = 0;
        let mut disjoint = 0;
        // SAFETY: One current context, writable scalar storage. Only use
        // the extension when advertised with a supported counter width.
        self.scene
            .renderer()
            .with_context(|gl| unsafe {
                gl.Finish();
                if bits > 0 {
                    gl.GenQueriesEXT(1, &raw mut query);
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                    gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, query);
                }
            })
            .map_err(io::Error::other)?;
        let start = Instant::now();
        let draw = self.scene.draw(draft, ms, layout, true);
        let submit_ns = start.elapsed().as_nanos();
        // SAFETY: Same scene context and single query. Always close the
        // query, including on a failed exact seek or shader compilation.
        let (wall_ns, elapsed, error) = self
            .scene
            .renderer()
            .with_context(|gl| unsafe {
                if bits > 0 {
                    gl.EndQueryEXT(ffi::TIME_ELAPSED_EXT);
                }
                gl.Finish();
                let wall_ns = start.elapsed().as_nanos();
                let mut elapsed = 0;
                if bits > 0 {
                    gl.GetQueryObjectui64vEXT(query, ffi::QUERY_RESULT_EXT, &raw mut elapsed);
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                    gl.DeleteQueriesEXT(1, &raw const query);
                }
                (wall_ns, elapsed, gl.GetError())
            })
            .map_err(io::Error::other)?;
        draw?;
        if error != ffi::NO_ERROR {
            return Err(io::Error::other(format!("profile GL error {error:#x}")));
        }
        let valid = bits > 0 && disjoint == 0 && wall_ns < (1_u128 << bits);
        Ok(Timing {
            submit_ns,
            wall_ns,
            gl_elapsed_ns: valid.then_some(elapsed),
            disjoint: disjoint != 0,
        })
    }
}
