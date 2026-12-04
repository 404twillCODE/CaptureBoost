//! Draws the video (and, for comparison, the untouched capture) with OpenGL inside egui.

use crate::engine::{Frame, Picture};
use eframe::glow::{self, HasContext};
use std::sync::Arc;

#[derive(Default)]
struct Texture {
    id: Option<glow::Texture>,
    size: (u32, u32),
    shown: u64,
}

impl Texture {
    unsafe fn upload(&mut self, gl: &glow::Context, p: &Arc<Picture>) {
        let id = *self.id.get_or_insert_with(|| {
            let id = gl.create_texture().expect("texture");
            gl.bind_texture(glow::TEXTURE_2D, Some(id));
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            id
        });
        gl.bind_texture(glow::TEXTURE_2D, Some(id));
        if self.shown == p.id && self.size == (p.width, p.height) {
            return;
        }
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        let data = glow::PixelUnpackData::Slice(Some(&p.rgba));
        let (w, h) = (p.width as i32, p.height as i32);
        if self.size == (p.width, p.height) {
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, data);
        } else {
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, data);
            self.size = (p.width, p.height);
        }
        self.shown = p.id;
    }
}

const VERTEX: &str = "#version 140
out vec2 uv;
void main() {
    vec2 p = vec2((gl_VertexID & 1), (gl_VertexID >> 1));
    uv = vec2(p.x, 1.0 - p.y);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";

const FRAGMENT: &str = "#version 140
uniform sampler2D image;
in vec2 uv;
out vec4 colour;
void main() { colour = vec4(texture(image, uv).rgb, 1.0); }";

#[derive(Default)]
pub struct Video {
    pub frame: Option<Frame>,
    program: Option<(glow::Program, glow::VertexArray)>,
    processed: Texture,
    original: Texture,
    /// Milliseconds from capture to drawing, for frames not yet reported.
    pub drawn: Vec<(f64, bool)>,
}

impl Video {
    /// Size of the picture being shown.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.frame.as_ref().map(|f| (f.picture.width, f.picture.height))
    }

    unsafe fn program(&mut self, gl: &glow::Context) -> Option<(glow::Program, glow::VertexArray)> {
        if self.program.is_none() {
            let program = gl.create_program().ok()?;
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let shader = gl.create_shader(kind).ok()?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    log::error!("shader: {}", gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                log::error!("shader link: {}", gl.get_program_info_log(program));
                return None;
            }
            self.program = Some((program, gl.create_vertex_array().ok()?));
        }
        self.program
    }

    /// Fills the current viewport. `split` (0..1) shows the original capture left of it.
    pub fn paint(&mut self, gl: &glow::Context, view: eframe::egui::epaint::ViewportInPixels, split: Option<f32>) {
        let Some(frame) = self.frame.clone() else { return };
        unsafe {
            let Some((program, array)) = self.program(gl) else { return };
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(array));
            gl.active_texture(glow::TEXTURE0);
            gl.disable(glow::BLEND);
            let new = self.processed.shown != frame.picture.id;
            self.processed.upload(gl, &frame.picture);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            if new && self.drawn.len() < 240 {
                self.drawn.push((frame.arrived.elapsed().as_secs_f64() * 1000.0, frame.real));
            }
            if let Some(split) = split {
                self.original.upload(gl, &frame.original);
                gl.enable(glow::SCISSOR_TEST);
                let width = (view.width_px as f32 * split) as i32;
                gl.scissor(view.left_px, view.from_bottom_px, width, view.height_px);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            gl.bind_vertex_array(None);
        }
    }
}
