//! Scene owns the renderer, so studio_gl::measure's borrowed-renderer
//! callback cannot call Scene::render. Keep both barriers on this worker.
use super::{History, Scene, Timing, Value, io};
use crate::studio_gl::{identity, preview_renderer, timing};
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
        let (info, bits) = identity(&mut renderer)?;
        Ok(Self {
            scene: Scene::new(renderer)?,
            device: info,
            bits,
        })
    }

    // An error or cancellation can skip the synchronizing readback after
    // issuing a partial draw. Drain it on the offline worker under its lease.
    #[expect(unsafe_code, reason = "synchronize an abandoned offline capture")]
    pub fn drain_failed_capture(&mut self) -> io::Result<()> {
        // SAFETY: with_context makes this worker's renderer current.
        self.scene
            .renderer()
            .with_context(|gl| unsafe { gl.Finish() })
            .map_err(io::Error::other)
    }

    #[expect(
        unsafe_code,
        reason = "offline GLES query with a completion barrier on the scene context"
    )]
    pub fn sample(
        &mut self,
        draft: &Value,
        ms: f64,
        layout: [u32; 3],
        history: &History,
    ) -> io::Result<Timing> {
        let bits = self.bits;
        let mut query = 0;
        let mut disjoint = 0;
        // SAFETY: One current context, writable scalar storage. Only use
        // the extension when advertised with a supported counter width.
        let wall_start = self
            .scene
            .renderer()
            .with_context(|gl| unsafe {
                gl.Finish();
                if bits > 0 {
                    gl.GenQueriesEXT(1, &raw mut query);
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                }
                // Enclose the entire query, including time spent in BeginQueryEXT.
                let start = Instant::now();
                if bits > 0 {
                    gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, query);
                }
                start
            })
            .map_err(io::Error::other)?;
        let submit_start = Instant::now();
        let draw = self.scene.render(draft, ms, layout, true, history);
        let submit_ns = submit_start.elapsed().as_nanos();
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
                let wall_ns = wall_start.elapsed().as_nanos();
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
        Ok(timing(bits, disjoint != 0, submit_ns, wall_ns, elapsed))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Samples;
    use super::timing;

    #[test]
    fn invalid_elapsed_preserves_wall_and_submit_statistics() {
        for elapsed in [0, 20_000_000] {
            let mut samples = Samples::default();
            samples.push(0, &timing(32, false, 500_000, 1_000_000, elapsed));
            let report = samples.report(120);
            assert_eq!(report["wall"]["count"], 1);
            assert_eq!(report["wall"]["p50_ns"], 1_000_000);
            assert_eq!(report["submit"]["p50_ns"], 500_000);
            assert_eq!(report["disjoint"], 0);
            assert!(report["gpu"].is_null(), "{report}");
        }
    }

    #[test]
    fn elapsed_bounds_include_wall_but_exclude_wrap() {
        assert_eq!(timing(32, false, 1, 10, 10).gl_elapsed_ns, Some(10));
        assert_eq!(timing(32, false, 1, 10, 11).gl_elapsed_ns, None);
        assert_eq!(timing(32, false, 1, 1 << 32, 1).gl_elapsed_ns, None);
        assert_eq!(timing(32, true, 1, 10, 1).gl_elapsed_ns, None);
        assert_eq!(timing(0, false, 1, 10, 1).gl_elapsed_ns, None);
    }
}
