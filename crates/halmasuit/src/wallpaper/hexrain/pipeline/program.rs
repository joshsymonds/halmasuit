//! Link the qsb GLES output once and reflect its active ubuf members.
use std::ffi::{CStr, CString};
use std::{io, ptr};

use smithay::backend::renderer::gles::ffi::{self as gl, Gles2};

use super::Uniforms;

// All three destinations are textures. Row zero is the top of the desktop.
const VERTEX: &str = "#version 300 es
out vec2 qt_TexCoord0;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    qt_TexCoord0 = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";

pub(super) struct Uniform {
    pub(super) name: String,
    location: i32,
    kind: u32,
}

#[expect(unsafe_code, reason = "GLES compiler and linker entry points")]
fn check(gl: &Gles2, id: u32, shader: bool) -> io::Result<()> {
    let mut status = 0;
    let mut log = [0_u8; 4096];
    // SAFETY: the caller supplies a live shader or program of the indicated
    // kind in the current context. Both status queries write one GLint and
    // both log queries take the capacity including the NUL terminator.
    unsafe {
        if shader {
            gl.GetShaderiv(id, gl::COMPILE_STATUS, &raw mut status);
        } else {
            gl.GetProgramiv(id, gl::LINK_STATUS, &raw mut status);
        }
        if status != 0 {
            return Ok(());
        }
        let len = i32::try_from(log.len()).map_err(io::Error::other)?;
        if shader {
            gl.GetShaderInfoLog(id, len, ptr::null_mut(), log.as_mut_ptr().cast());
        } else {
            gl.GetProgramInfoLog(id, len, ptr::null_mut(), log.as_mut_ptr().cast());
        }
    }
    let log = CStr::from_bytes_until_nul(&log).map_err(io::Error::other)?;
    let step = if shader { "compile" } else { "link" };
    Err(io::Error::other(format!(
        "{step} failed: {}",
        log.to_string_lossy()
    )))
}

pub(super) fn link(gl: &Gles2, program: u32, fragment: &str) -> io::Result<Vec<Uniform>> {
    let mut uniforms = link_sources(gl, program, VERTEX, fragment)?;
    // Only Hexrain's qsb value table uses bare keys for ubuf members.
    // Studio needs the exact names used by GetUniformLocation.
    for uniform in &mut uniforms {
        if let Some(member) = uniform.name.strip_prefix("ubuf.") {
            uniform.name = member.to_owned();
        }
    }
    Ok(uniforms)
}

// Smithay logs compiler diagnostics but does not return them to the caller.
// Studio also needs active GLSL types before accepting a control manifest.
#[cfg(feature = "backdrop")]
#[expect(unsafe_code, reason = "temporary program owned only during reflection")]
pub(in crate::wallpaper) fn preview_uniforms(
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    fragment: &str,
) -> io::Result<std::collections::HashMap<String, u32>> {
    const QUAD: &str = "attribute vec2 point; varying vec2 v_coords;
        void main(){ v_coords=point; gl_Position=vec4(point,0.,1.); }";
    renderer
        .with_context(|gl| {
            // SAFETY: current context owns the program, which is never bound
            // and is deleted on both success and failure.
            let id = unsafe { gl.CreateProgram() };
            if id == 0 {
                return Err(io::Error::other("cannot allocate Studio program"));
            }
            let result = link_sources(gl, id, QUAD, fragment);
            unsafe {
                gl.DeleteProgram(id);
            }
            Ok(result?.into_iter().map(|u| (u.name, u.kind)).collect())
        })
        .map_err(io::Error::other)?
}

#[expect(unsafe_code, reason = "GLES shader creation and linking")]
fn link_sources(
    gl: &Gles2,
    program: u32,
    vertex: &str,
    fragment: &str,
) -> io::Result<Vec<Uniform>> {
    // SAFETY: The caller owns the new program in this current context.
    // ShaderSource copies one live NUL-terminated string. Attached shaders
    // are marked for deletion immediately, including on partial failure.
    unsafe {
        for (kind, source) in [(gl::VERTEX_SHADER, vertex), (gl::FRAGMENT_SHADER, fragment)] {
            let source = CString::new(source).map_err(io::Error::other)?;
            let shader = gl.CreateShader(kind);
            if shader == 0 {
                return Err(io::Error::other("cannot allocate Hexrain shader"));
            }
            gl.ShaderSource(shader, 1, &source.as_ptr(), ptr::null());
            gl.CompileShader(shader);
            let result = check(gl, shader, true);
            if result.is_ok() {
                gl.AttachShader(program, shader);
            }
            gl.DeleteShader(shader);
            result?;
        }
        gl.LinkProgram(program);
    }
    check(gl, program, false)?;
    uniforms(gl, program)
}

#[expect(unsafe_code, reason = "reflect linked GLES uniform names and types")]
fn uniforms(gl: &Gles2, program: u32) -> io::Result<Vec<Uniform>> {
    let mut count = 0;
    let mut capacity = 0;
    let mut uniforms = Vec::new();
    // SAFETY: these linked-program queries each write one integer. The name
    // buffer includes space for the terminator and stays alive through lookup.
    unsafe {
        gl.GetProgramiv(program, gl::ACTIVE_UNIFORMS, &raw mut count);
        gl.GetProgramiv(program, gl::ACTIVE_UNIFORM_MAX_LENGTH, &raw mut capacity);
        let mut buf = vec![0_u8; usize::try_from(capacity).map_err(io::Error::other)?];
        for index in 0..u32::try_from(count).map_err(io::Error::other)? {
            let (mut size, mut kind) = (0, 0);
            gl.GetActiveUniform(
                program,
                index,
                capacity,
                ptr::null_mut(),
                &raw mut size,
                &raw mut kind,
                buf.as_mut_ptr().cast(),
            );
            let key = CStr::from_bytes_until_nul(&buf).map_err(io::Error::other)?;
            let location = gl.GetUniformLocation(program, key.as_ptr());
            let name = key.to_str().map_err(io::Error::other)?;
            uniforms.push(Uniform {
                name: name.to_owned(),
                location,
                kind,
            });
        }
    }
    Ok(uniforms)
}

#[expect(unsafe_code, reason = "GLES uniform upload and full-screen draw")]
pub(super) fn draw(
    gl: &Gles2,
    program: u32,
    uniforms: &[Uniform],
    values: &Uniforms,
) -> io::Result<()> {
    // SAFETY: program and reflected locations belong to this context. The
    // matrix pattern checks all 16 floats before passing its pointer. The
    // empty VAO and gl_VertexID triangle need no vertex buffers.
    unsafe {
        gl.UseProgram(program);
        for uniform in uniforms {
            let loc = uniform.location;
            match uniform.name.as_str() {
                "cellTex" => gl.Uniform1i(loc, 1),
                "lightTex" => gl.Uniform1i(loc, 2),
                "scatterTex" => gl.Uniform1i(loc, 3),
                key => {
                    let Some(value) = values.get(key) else {
                        continue;
                    };
                    match (uniform.kind, value.as_slice()) {
                        (gl::FLOAT, &[x]) => gl.Uniform1f(loc, x),
                        (gl::FLOAT_VEC3, &[x, y, z]) => gl.Uniform3f(loc, x, y, z),
                        (gl::FLOAT_VEC4, &[x, y, z, w]) => gl.Uniform4f(loc, x, y, z, w),
                        (gl::FLOAT_MAT4, matrix) if matrix.len() == 16 => {
                            gl.UniformMatrix4fv(loc, 1, gl::FALSE, matrix.as_ptr());
                        }
                        _ => {
                            return Err(io::Error::other(format!("invalid Hexrain uniform {key}")));
                        }
                    }
                }
            }
        }
        gl.DrawArrays(gl::TRIANGLES, 0, 3);
    }
    Ok(())
}
