//! The OpenGL side of the field: one shader and one instanced draw call for every shape.
//!
//! Each [`Instance`] is a quad around its shape, and the fragment shader works out how far a
//! pixel is from the shape's outline. That gives smooth edges at any zoom without geometry.
//! Instances are in field coordinates, so moving the camera uploads nothing. They are drawn
//! in order, so a later one covers an earlier one.
//!
//! Nothing outside this module knows about OpenGL: [`Renderer`] is created, given instances,
//! asked for a [`Pass`] that draws them, and destroyed.
#![allow(unsafe_code)]

use eframe::glow::{self, HasContext as _};
use egui::PaintCallbackInfo;
use record::Style;

use super::camera::Camera;

/// Lines are never thinner than this on the screen, in pixels.
const MIN_WIDTH_PX: f32 = 1.2;

/// One shape as the GPU gets it. `a` and `b` are lengths in mm whose meaning depends on the
/// kind; see the shader.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Instance {
    pub a: [f32; 4],
    pub b: [f32; 4],
    fill: [u8; 4],
    stroke: [u8; 4],
    /// Of the stroke, mm; 0 for none.
    pub width: f32,
    pub kind: InstanceKind,
}

// The upload hands the instances to the GPU as bytes, which needs them free of padding.
const _: () = assert!(size_of::<Instance>() == 48);

/// What the shader draws in the quad of an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum InstanceKind {
    /// `a` from, to. `b.xy` the start of the piece before this one if `b.z` is 1.
    Capsule = 0,
    /// `a` from, to.
    Arrow = 1,
    /// `a.xy` centre.
    Cross = 2,
    /// `a.xy` centre, `a.z` radius.
    Circle = 3,
    /// `a.xy` centre, `a.z` radius, `a.w` half the sweep in radians, `b.xy` its middle.
    Arc = 4,
    /// `a.xy` centre, `a.zw` half the size.
    Rectangle = 5,
    /// `a` and `b.xy` the corners.
    Triangle = 6,
    /// `a.xy` centre, `a.z` radius, `a.w` from the centre to the front, `b.xy` heading.
    Robot = 7,
}

impl InstanceKind {
    /// The names the shader has for them.
    const NAMES: [(&'static str, Self); 8] = [
        ("CAPSULE", Self::Capsule),
        ("ARROW", Self::Arrow),
        ("CROSS", Self::Cross),
        ("CIRCLE", Self::Circle),
        ("ARC", Self::Arc),
        ("RECTANGLE", Self::Rectangle),
        ("TRIANGLE", Self::Triangle),
        ("ROBOT", Self::Robot),
    ];
    /// Length of the arms of a cross, in stroke widths.
    pub const CROSS_ARM: f32 = 3.0;
}

impl Instance {
    pub fn new(kind: InstanceKind, a: [f32; 4], b: [f32; 4], style: Style) -> Self {
        let bytes = |color: record::Color| [color.r, color.g, color.b, color.a];
        // `max` also turns a width that is not a number into none.
        let width = style.width.max(0.0);
        Self { a, b, fill: bytes(style.fill), stroke: bytes(style.stroke), width, kind }
    }
}

const VERTEX: &str = r"
layout(location = 0) in vec4 in_a;
layout(location = 1) in vec4 in_b;
layout(location = 2) in vec4 in_fill;
layout(location = 3) in vec4 in_stroke;
layout(location = 4) in float in_width;
layout(location = 5) in uint in_kind;

// The point in the middle of the view, and clip units per mm.
uniform vec4 u_view;
uniform float u_mm_per_px;
uniform float u_min_width;

// Relative to in_a.xy, which keeps the numbers small and so precise.
out vec2 v_at;
flat out vec4 v_a;
flat out vec4 v_b;
flat out vec4 v_fill;
flat out vec4 v_stroke;
flat out float v_width;
flat out uint v_kind;

void main() {
    v_a = in_a;
    v_b = in_b;
    v_fill = in_fill;
    v_stroke = in_stroke;
    v_width = in_width > 0.0 ? max(in_width, u_min_width) : 0.0;
    v_kind = in_kind;

    // The box around the shape, along `axis` and across it.
    vec2 axis = vec2(1.0, 0.0);
    vec2 low, high;
    if (in_kind == CAPSULE || in_kind == ARROW) {
        vec2 along = in_a.zw - in_a.xy;
        float len = length(along);
        if (len > 0.0) axis = along / len;
        float side = in_kind == ARROW ? v_width * ARROW_HEAD * 0.5 : 0.0;
        low = vec2(0.0, -side);
        high = vec2(len, side);
    } else if (in_kind == TRIANGLE) {
        vec2 b = in_a.zw - in_a.xy;
        vec2 c = in_b.xy - in_a.xy;
        low = min(min(b, c), vec2(0.0));
        high = max(max(b, c), vec2(0.0));
    } else {
        high = in_kind == RECTANGLE ? in_a.zw : vec2(in_kind == CROSS ? v_width * CROSS_ARM : in_a.z);
        low = -high;
    }
    float pad = v_width * 0.5 + u_mm_per_px;
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    vec2 at = mix(low - pad, high + pad, corner);
    v_at = axis * at.x + vec2(-axis.y, axis.x) * at.y;
    gl_Position = vec4((in_a.xy - u_view.xy + v_at) * u_view.zw, 0.0, 1.0);
}
";

const FRAGMENT: &str = r"
in vec2 v_at;
flat in vec4 v_a;
flat in vec4 v_b;
flat in vec4 v_fill;
flat in vec4 v_stroke;
flat in float v_width;
flat in uint v_kind;

uniform float u_mm_per_px;

out vec4 out_color;

float to_segment(vec2 p, vec2 a, vec2 b) {
    vec2 along = b - a;
    float square = dot(along, along);
    float share = square > 0.0 ? clamp(dot(p - a, along) / square, 0.0, 1.0) : 0.0;
    return length(p - a - along * share);
}

float cross2(vec2 a, vec2 b) {
    return a.x * b.y - a.y * b.x;
}

// Negative inside.
float to_triangle(vec2 p, vec2 a, vec2 b, vec2 c) {
    float outline = min(min(to_segment(p, a, b), to_segment(p, b, c)), to_segment(p, c, a));
    vec3 sides = vec3(cross2(b - a, p - a), cross2(c - b, p - b), cross2(a - c, p - c));
    bool inside = all(greaterThanEqual(sides, vec3(0.0))) || all(lessThanEqual(sides, vec3(0.0)));
    return inside ? -outline : outline;
}

// How much of the pixel is on the inner side of an edge at the distance `d`. All distances here
// change by one mm per mm, so their screen-space derivative is the size of a pixel.
float coverage(float d) {
    return clamp(0.5 - d / u_mm_per_px, 0.0, 1.0);
}

void main() {
    vec2 p = v_at;
    // The signed distance to the filled area, and the distance to the line that is stroked.
    float area = 1e30;
    float line = 0.0;
    float before = 0.0;
    if (v_kind == CAPSULE) {
        line = to_segment(p, vec2(0.0), v_a.zw - v_a.xy);
        if (v_b.z > 0.0) before = coverage(to_segment(p, v_b.xy - v_a.xy, vec2(0.0)) - v_width * 0.5);
    } else if (v_kind == ARROW) {
        vec2 tip = v_a.zw - v_a.xy;
        float len = length(tip);
        vec2 ahead = len > 0.0 ? tip / len : vec2(1.0, 0.0);
        float head = min(v_width * ARROW_HEAD, len);
        vec2 neck = tip - ahead * head;
        vec2 side = vec2(-ahead.y, ahead.x) * head * 0.45;
        float shaft = to_segment(p, vec2(0.0), neck) - v_width * 0.5;
        // A stroke around the union of both, so that they do not overlap when translucent.
        line = min(shaft, to_triangle(p, tip, neck + side, neck - side)) + v_width * 0.5;
    } else if (v_kind == CROSS) {
        float arm = v_width * CROSS_ARM;
        float level = to_segment(p, vec2(-arm, 0.0), vec2(arm, 0.0));
        line = min(level, to_segment(p, vec2(0.0, -arm), vec2(0.0, arm)));
    } else if (v_kind == CIRCLE) {
        area = length(p) - v_a.z;
        line = abs(area);
    } else if (v_kind == ARC) {
        // Turned so that the arc is symmetric around +x, and mirrored to its upper half.
        vec2 q = vec2(dot(p, v_b.xy), abs(cross2(v_b.xy, p)));
        vec2 end = vec2(cos(v_a.w), sin(v_a.w));
        bool within = atan(q.y, q.x) <= v_a.w;
        float ring = length(q) - v_a.z;
        line = within ? abs(ring) : length(q - end * v_a.z);
        float edge = to_segment(q, vec2(0.0), end * v_a.z);
        // The sides of the sector are no edge of a whole circle.
        if (v_a.w > 3.14159) area = ring;
        else area = within ? max(ring, -edge) : edge;
    } else if (v_kind == RECTANGLE) {
        vec2 out_by = abs(p) - v_a.zw;
        area = length(max(out_by, 0.0)) + min(max(out_by.x, out_by.y), 0.0);
        line = abs(area);
    } else if (v_kind == TRIANGLE) {
        area = to_triangle(p, vec2(0.0), v_a.zw - v_a.xy, v_b.xy - v_a.xy);
        line = abs(area);
    } else {
        area = max(length(p) - v_a.z, dot(p, v_b.xy) - v_a.w);
        line = abs(area);
    }

    float inked = v_width > 0.0 ? coverage(line - v_width * 0.5) : 0.0;
    // Paints just what is missing for the two pieces together to look like one shape.
    if (before > 0.0) inked = max(inked - before, 0.0) / max(1.0 - before * v_stroke.a, 1e-4);
    vec4 stroke = vec4(v_stroke.rgb, 1.0) * (v_stroke.a * inked);
    vec4 fill = vec4(v_fill.rgb, 1.0) * (v_fill.a * coverage(area));
    // Premultiplied, as egui blends.
    out_color = stroke + fill * (1.0 - stroke.a);
}
";

/// The GL objects of the field. They must be given back with [`Renderer::destroy`].
#[derive(Debug)]
pub struct Renderer {
    pass: Pass,
    buffer: glow::Buffer,
}

/// Draws the instances uploaded last. A paint callback outlives the borrow of the pane's
/// state, so it gets this copy of the handles.
#[derive(Clone, Copy, Debug)]
pub struct Pass {
    program: glow::Program,
    vertices: glow::VertexArray,
    count: i32,
    view: Option<glow::UniformLocation>,
    mm_per_px: Option<glow::UniformLocation>,
    min_width: Option<glow::UniformLocation>,
}

impl Renderer {
    /// Fails, with what the driver says, when the OpenGL is too old or refuses the shader.
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        let program = program(gl)?;
        // SAFETY: the context is current on this thread, as for every frame of the window.
        // The attributes describe `Instance`: `repr(C)`, 48 bytes, and what the offsets say.
        unsafe {
            let made = gl.create_vertex_array().and_then(|vertices| {
                gl.create_buffer().map(|buffer| (vertices, buffer)).inspect_err(|_| {
                    gl.delete_vertex_array(vertices);
                })
            });
            let (vertices, buffer) = made.inspect_err(|_| gl.delete_program(program))?;
            gl.bind_vertex_array(Some(vertices));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            let stride = size_of::<Instance>() as i32;
            for (location, size, ty, normalized, offset) in [
                (0, 4, glow::FLOAT, false, std::mem::offset_of!(Instance, a)),
                (1, 4, glow::FLOAT, false, std::mem::offset_of!(Instance, b)),
                (2, 4, glow::UNSIGNED_BYTE, true, std::mem::offset_of!(Instance, fill)),
                (3, 4, glow::UNSIGNED_BYTE, true, std::mem::offset_of!(Instance, stroke)),
                (4, 1, glow::FLOAT, false, std::mem::offset_of!(Instance, width)),
            ] {
                gl.enable_vertex_attrib_array(location);
                gl.vertex_attrib_pointer_f32(location, size, ty, normalized, stride, offset as i32);
                gl.vertex_attrib_divisor(location, 1);
            }
            let kind = std::mem::offset_of!(Instance, kind) as i32;
            gl.enable_vertex_attrib_array(5);
            gl.vertex_attrib_pointer_i32(5, 1, glow::UNSIGNED_INT, stride, kind);
            gl.vertex_attrib_divisor(5, 1);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            let uniform = |name| gl.get_uniform_location(program, name);
            let pass = Pass {
                program,
                vertices,
                count: 0,
                view: uniform("u_view"),
                mm_per_px: uniform("u_mm_per_px"),
                min_width: uniform("u_min_width"),
            };
            Ok(Self { pass, buffer })
        }
    }

    /// Replaces what is drawn.
    pub fn upload(&mut self, gl: &glow::Context, instances: &[Instance]) {
        self.pass.count = instances.len() as i32;
        // SAFETY: `Instance` is `repr(C)` with only 4-byte numbers and byte quadruples, so
        // it has no padding and every byte of the slice is initialised. The buffer belongs
        // to the context, which is current.
        unsafe {
            let bytes = std::slice::from_raw_parts(instances.as_ptr().cast::<u8>(), size_of_val(instances));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::DYNAMIC_DRAW);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
    }

    pub fn pass(&self) -> Pass {
        self.pass
    }

    pub fn destroy(self, gl: &glow::Context) {
        // SAFETY: the objects were made by this context and are not used after this.
        unsafe {
            gl.delete_program(self.pass.program);
            gl.delete_vertex_array(self.pass.vertices);
            gl.delete_buffer(self.buffer);
        }
    }
}

impl Pass {
    /// Called from the paint callback, where egui has set viewport, clipping and blending.
    pub fn draw(&self, gl: &glow::Context, camera: &Camera, info: &PaintCallbackInfo) {
        let viewport = info.viewport_in_pixels();
        if self.count == 0 || viewport.width_px <= 0 || viewport.height_px <= 0 {
            return;
        }
        let px_per_mm = camera.scale * info.pixels_per_point;
        let clip_per_mm = 2.0 * px_per_mm * camera.sign();
        let [x, y] = [viewport.width_px, viewport.height_px].map(|size| clip_per_mm / size as f32);
        let mm_per_px = 1.0 / px_per_mm;
        // SAFETY: the context is current in a paint callback, and the pane destroys the
        // objects only when the window closes. egui restores the state this changes.
        unsafe {
            gl.use_program(Some(self.program));
            gl.uniform_4_f32(self.view.as_ref(), camera.center.x, camera.center.y, x, y);
            gl.uniform_1_f32(self.mm_per_px.as_ref(), mm_per_px);
            gl.uniform_1_f32(self.min_width.as_ref(), MIN_WIDTH_PX * mm_per_px);
            gl.bind_vertex_array(Some(self.vertices));
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.count);
            gl.bind_vertex_array(None);
        }
    }
}

/// The lines before both shaders: the version for this context, and the constants that the
/// Rust side knows too.
fn header(gl: &glow::Context) -> Result<String, String> {
    let version = gl.version();
    let declaration = match (version.is_embedded, version.major, version.minor) {
        (true, 3.., _) => "#version 300 es\nprecision highp float;\nprecision highp int;\n",
        (false, 3, 3..) | (false, 4.., _) => "#version 330 core\n",
        (embedded, major, minor) => {
            let es = if embedded { "ES " } else { "" };
            return Err(format!("The field needs OpenGL 3.3 or OpenGL ES 3.0, this is {es}{major}.{minor}"));
        }
    };
    let mut header = declaration.to_string();
    for (name, kind) in InstanceKind::NAMES {
        header += &format!("#define {name} {}u\n", kind as u32);
    }
    header += &format!("#define CROSS_ARM {:?}\n#define ARROW_HEAD 6.0\n", InstanceKind::CROSS_ARM);
    Ok(header)
}

fn program(gl: &glow::Context) -> Result<glow::Program, String> {
    let header = header(gl)?;
    // SAFETY: the context is current. Every object made here is either deleted here or
    // returned.
    unsafe {
        let program = gl.create_program()?;
        let mut result = Ok(());
        for (stage, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = match gl.create_shader(stage) {
                Ok(shader) => shader,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            gl.shader_source(shader, &format!("{header}{source}"));
            gl.compile_shader(shader);
            let compiled = gl.get_shader_compile_status(shader);
            if compiled {
                gl.attach_shader(program, shader);
            } else {
                result =
                    Err(format!("The field's shader does not compile:\n{}", gl.get_shader_info_log(shader)));
            }
            // An attached shader lives until its program goes.
            gl.delete_shader(shader);
            if !compiled {
                break;
            }
        }
        if result.is_ok() {
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                result = Err(format!("The field's shaders do not link:\n{log}"));
            }
        }
        match result {
            Ok(()) => Ok(program),
            Err(error) => {
                gl.delete_program(program);
                Err(error)
            }
        }
    }
}
