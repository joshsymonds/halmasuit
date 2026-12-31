//! EGL and draw-only timing shared by the offline tools. Never used in scanout.
use std::ffi::CStr;
use std::time::Instant;
use std::{fs, io};

use serde_json::{Value, json};
use smithay::backend::egl::{EGLDevice, native::EGLSurfacelessDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, ffi};

use crate::drm::create_renderer;

// The preview never takes the seat. A named EGL device lets a headless
// benchmark use NVIDIA, whose driver lacks EGL_MESA_platform_surfaceless.
pub fn preview_renderer() -> io::Result<GlesRenderer> {
    let Some(node) = std::env::var_os("HALMASUIT_PREVIEW_RENDER_NODE") else {
        return create_renderer(EGLSurfacelessDisplay);
    };
    let path = fs::canonicalize(node)?;
    let device = smithay::backend::egl::EGLDevice::enumerate()
        .map_err(io::Error::other)?
        .find(|d| d.render_device_path().is_ok_and(|p| p == path))
        .ok_or_else(|| io::Error::other(format!("no EGL device for {}", path.display())))?;
    create_renderer(device)
}

fn software(name: &str, egl: Option<bool>) -> Option<bool> {
    let name = name.to_ascii_lowercase();
    if ["llvmpipe", "softpipe", "swiftshader", "swrast"]
        .iter()
        .any(|s| name.contains(s))
    {
        Some(true)
    } else {
        egl
    }
}

/// Identify the actual display serving this context. A requested node or a
/// renderer model string alone cannot establish physical device identity.
pub fn identity(renderer: &mut GlesRenderer) -> io::Result<(Value, i32)> {
    let (mut info, bits) = renderer.with_context(device).map_err(io::Error::other)?;
    let egl = EGLDevice::device_for_display(renderer.egl_context().display()).ok();
    let soft = software(
        info["renderer"].as_str().unwrap_or_default(),
        egl.as_ref().map(EGLDevice::is_software),
    );
    info["software"] = json!(soft);
    info["render_node"] = json!(
        egl.and_then(|d| d.render_device_path().ok())
            .and_then(|p| fs::canonicalize(p).ok())
    );
    let enabled = soft == Some(false) && (1..=64).contains(&bits);
    Ok((info, if enabled { bits } else { 0 }))
}

pub struct Timing {
    pub submit_ns: u128,
    pub wall_ns: u128,
    pub gl_elapsed_ns: Option<u64>,
    pub disjoint: bool,
}

#[expect(
    unsafe_code,
    reason = "GLES driver identity and timer capability via Smithay"
)]
pub fn device(gl: &ffi::Gles2) -> (Value, i32) {
    // SAFETY: Called inside with_context. Copy each GL-owned NUL-terminated
    // string before leaving the current context.
    let string = |name| unsafe {
        let ptr = gl.GetString(name);
        if ptr.is_null() {
            return String::new();
        }
        CStr::from_ptr(ptr.cast()).to_string_lossy().into_owned()
    };
    let mut bits = 0;
    if string(ffi::EXTENSIONS)
        .split_ascii_whitespace()
        .any(|ext| ext == "GL_EXT_disjoint_timer_query")
    {
        // SAFETY: Extension advertised and one GLint of writable storage.
        unsafe {
            gl.GetQueryivEXT(
                ffi::TIME_ELAPSED_EXT,
                ffi::QUERY_COUNTER_BITS_EXT,
                &raw mut bits,
            );
        }
    }
    (
        json!({
            "renderer": string(ffi::RENDERER),
            "version": string(ffi::VERSION),
            "timer_bits": bits,
        }),
        bits,
    )
}

#[expect(
    unsafe_code,
    reason = "one GLES elapsed query and completion barrier per sample"
)]
pub fn measure<T>(
    renderer: &mut GlesRenderer,
    bits: i32,
    draw: impl FnOnce(&mut GlesRenderer) -> io::Result<T>,
) -> io::Result<(T, Timing)> {
    let mut query = 0;
    let mut disjoint = 0;
    // SAFETY: All calls run in the same current Smithay context, with
    // storage for one object/result. Only use EXT when the timer has bits.
    let begin = renderer
        .with_context(|gl| unsafe {
            gl.Finish();
            if bits > 0 {
                gl.GenQueriesEXT(1, &raw mut query);
                gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
            }
            let start = Instant::now();
            if bits > 0 {
                gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, query);
            }
            start
        })
        .map_err(io::Error::other)?;

    let start = Instant::now();
    let result = draw(renderer);
    let submit_ns = start.elapsed().as_nanos();
    // SAFETY: Close and release the single query even on draw error.
    let (wall_ns, gl_ns, error) = renderer
        .with_context(|gl| unsafe {
            if bits > 0 {
                gl.EndQueryEXT(ffi::TIME_ELAPSED_EXT);
            }
            gl.Finish();
            let wall_ns = begin.elapsed().as_nanos();
            let mut elapsed = 0;
            if bits > 0 {
                gl.GetQueryObjectui64vEXT(query, ffi::QUERY_RESULT_EXT, &raw mut elapsed);
                gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                gl.DeleteQueriesEXT(1, &raw const query);
            }
            (wall_ns, elapsed, gl.GetError())
        })
        .map_err(io::Error::other)?;
    let output = result?;
    if error != ffi::NO_ERROR {
        return Err(io::Error::other(format!("profile GL error {error:#x}")));
    }
    Ok((
        output,
        timing(bits, disjoint != 0, submit_ns, wall_ns, gl_ns),
    ))
}

pub fn timing(bits: i32, disjoint: bool, submit_ns: u128, wall_ns: u128, elapsed: u64) -> Timing {
    let valid = (1..=64).contains(&bits)
        && !disjoint
        && wall_ns < (1_u128 << bits)
        && elapsed > 0
        && u128::from(elapsed) <= wall_ns;
    Timing {
        submit_ns,
        wall_ns,
        gl_elapsed_ns: valid.then_some(elapsed),
        disjoint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguous_egl_cannot_promote_a_software_timer() {
        for renderer in ["llvmpipe (LLVM)", "softpipe", "SwiftShader", "swrast"] {
            assert_eq!(software(renderer, Some(false)), Some(true));
        }
        assert_eq!(software("other", None), None);
        assert_eq!(software("other", Some(true)), Some(true));
        assert_eq!(software("other", Some(false)), Some(false));
    }
}
