//! Hardware-Accelerated OpenGL 3.3 Core 5-Pass Translucent Obsidian PBR + Hologram Renderer.
//! Zero external GL crates: dynamically resolves only the ~30 OpenGL 3.3 functions needed via SDL_GL_GetProcAddress.

#![allow(non_camel_case_types, dead_code)]

use crate::brain::{deform_skeleton, CharacterBrain, WorkMode, MAX_PARTICLES};
use crate::mesh::{EDGES, E_COUNT, TRIANGLES, T_COUNT, VERTICES, V_COUNT};
use crate::props::{build_scene_extras, GeometrySink, MAX_EXTRA_LINES, MAX_PROP_TRIS};
use crate::sdl3::Sdl3;
use std::f32::consts::PI;
use std::ffi::{c_char, c_float, c_int, c_uint, c_void, CString};
use std::ptr;

const GL_TRIANGLES: u32 = 0x0004;
const GL_LINES: u32 = 0x0001;
const GL_POINTS: u32 = 0x0000;
const GL_FLOAT: u32 = 0x1406;
const GL_FALSE: u8 = 0;
const GL_TRUE: u8 = 1;
const GL_ARRAY_BUFFER: u32 = 0x8892;
const GL_DYNAMIC_DRAW: u32 = 0x88E8;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;
const GL_COLOR_BUFFER_BIT: u32 = 0x0000_4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x0000_0100;
const GL_DEPTH_TEST: u32 = 0x0B71;
const GL_LEQUAL: u32 = 0x0203;
const GL_BLEND: u32 = 0x0BE2;
const GL_SRC_ALPHA: u32 = 0x0302;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
const GL_ONE: u32 = 1;
const GL_CULL_FACE: u32 = 0x0B44;
const GL_FRONT: u32 = 0x0404;
const GL_BACK: u32 = 0x0405;
const GL_PROGRAM_POINT_SIZE: u32 = 0x8642;
const GL_MULTISAMPLE: u32 = 0x809D;

const AMBIENT_MOTES: usize = 14;

struct GlFns {
    viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    clear_color: unsafe extern "C" fn(c_float, c_float, c_float, c_float),
    clear: unsafe extern "C" fn(u32),
    enable: unsafe extern "C" fn(u32),
    disable: unsafe extern "C" fn(u32),
    depth_func: unsafe extern "C" fn(u32),
    depth_mask: unsafe extern "C" fn(u8),
    blend_func: unsafe extern "C" fn(u32, u32),
    cull_face: unsafe extern "C" fn(u32),
    draw_arrays: unsafe extern "C" fn(u32, c_int, c_int),
    create_shader: unsafe extern "C" fn(u32) -> u32,
    shader_source: unsafe extern "C" fn(u32, c_int, *const *const c_char, *const c_int),
    compile_shader: unsafe extern "C" fn(u32),
    get_shader_iv: unsafe extern "C" fn(u32, u32, *mut c_int),
    delete_shader: unsafe extern "C" fn(u32),
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    link_program: unsafe extern "C" fn(u32),
    get_program_iv: unsafe extern "C" fn(u32, u32, *mut c_int),
    delete_program: unsafe extern "C" fn(u32),
    use_program: unsafe extern "C" fn(u32),
    get_attrib_location: unsafe extern "C" fn(u32, *const c_char) -> c_int,
    get_uniform_location: unsafe extern "C" fn(u32, *const c_char) -> c_int,
    uniform1f: unsafe extern "C" fn(c_int, c_float),
    uniform3fv: unsafe extern "C" fn(c_int, c_int, *const c_float),
    uniform_matrix4fv: unsafe extern "C" fn(c_int, c_int, u8, *const c_float),
    gen_vertex_arrays: unsafe extern "C" fn(c_int, *mut u32),
    bind_vertex_array: unsafe extern "C" fn(u32),
    gen_buffers: unsafe extern "C" fn(c_int, *mut u32),
    bind_buffer: unsafe extern "C" fn(u32, u32),
    buffer_data: unsafe extern "C" fn(u32, isize, *const c_void, u32),
    buffer_sub_data: unsafe extern "C" fn(u32, isize, isize, *const c_void),
    enable_vertex_attrib_array: unsafe extern "C" fn(c_uint),
    vertex_attrib_pointer: unsafe extern "C" fn(c_uint, c_int, u32, u8, c_int, *const c_void),
}

unsafe fn gl_sym<T>(sdl: &Sdl3, name: &str) -> Result<T, String> {
    let cs = CString::new(name).map_err(|_| format!("bad gl sym {name}"))?;
    let p = (sdl.gl_get_proc_address)(cs.as_ptr());
    if p.is_null() {
        return Err(format!("missing OpenGL symbol: {name}"));
    }
    Ok(std::mem::transmute_copy(&p))
}

impl GlFns {
    fn load(sdl: &Sdl3) -> Result<Self, String> {
        unsafe {
            Ok(Self {
                viewport: gl_sym(sdl, "glViewport")?,
                clear_color: gl_sym(sdl, "glClearColor")?,
                clear: gl_sym(sdl, "glClear")?,
                enable: gl_sym(sdl, "glEnable")?,
                disable: gl_sym(sdl, "glDisable")?,
                depth_func: gl_sym(sdl, "glDepthFunc")?,
                depth_mask: gl_sym(sdl, "glDepthMask")?,
                blend_func: gl_sym(sdl, "glBlendFunc")?,
                cull_face: gl_sym(sdl, "glCullFace")?,
                draw_arrays: gl_sym(sdl, "glDrawArrays")?,
                create_shader: gl_sym(sdl, "glCreateShader")?,
                shader_source: gl_sym(sdl, "glShaderSource")?,
                compile_shader: gl_sym(sdl, "glCompileShader")?,
                get_shader_iv: gl_sym(sdl, "glGetShaderiv")?,
                delete_shader: gl_sym(sdl, "glDeleteShader")?,
                create_program: gl_sym(sdl, "glCreateProgram")?,
                attach_shader: gl_sym(sdl, "glAttachShader")?,
                link_program: gl_sym(sdl, "glLinkProgram")?,
                get_program_iv: gl_sym(sdl, "glGetProgramiv")?,
                delete_program: gl_sym(sdl, "glDeleteProgram")?,
                use_program: gl_sym(sdl, "glUseProgram")?,
                get_attrib_location: gl_sym(sdl, "glGetAttribLocation")?,
                get_uniform_location: gl_sym(sdl, "glGetUniformLocation")?,
                uniform1f: gl_sym(sdl, "glUniform1f")?,
                uniform3fv: gl_sym(sdl, "glUniform3fv")?,
                uniform_matrix4fv: gl_sym(sdl, "glUniformMatrix4fv")?,
                gen_vertex_arrays: gl_sym(sdl, "glGenVertexArrays")?,
                bind_vertex_array: gl_sym(sdl, "glBindVertexArray")?,
                gen_buffers: gl_sym(sdl, "glGenBuffers")?,
                bind_buffer: gl_sym(sdl, "glBindBuffer")?,
                buffer_data: gl_sym(sdl, "glBufferData")?,
                buffer_sub_data: gl_sym(sdl, "glBufferSubData")?,
                enable_vertex_attrib_array: gl_sym(sdl, "glEnableVertexAttribArray")?,
                vertex_attrib_pointer: gl_sym(sdl, "glVertexAttribPointer")?,
            })
        }
    }
}

const VS_FACET: &str = r#"#version 330 core
in vec3 aPos;
in vec3 aNorm;
in float aMat;
in vec3 aBary;
uniform mat4 uMVP;
out vec3 vWorldPos;
out vec3 vNormal;
out float vMat;
out vec3 vBary;
void main() {
  vWorldPos = aPos;
  vNormal = aNorm;
  vMat = aMat;
  vBary = aBary;
  gl_Position = uMVP * vec4(aPos, 1.0);
}
"#;

const FS_FACET: &str = r#"#version 330 core
in vec3 vWorldPos;
in vec3 vNormal;
in float vMat;
in vec3 vBary;
uniform vec3 uEyePos;
uniform float uTime;
uniform float uBusy;
uniform float uAlert;
uniform float uPulse;
uniform float uBackPass;
uniform float uWarmth;
uniform float uNight;
uniform float uHappy;
uniform float uGlitch;
uniform vec3 uEyeMood;
out vec4 outColor;

float ggxSpec(vec3 N, vec3 V, vec3 L, float rough) {
  vec3 H = normalize(V + L);
  float ndh = max(dot(N, H), 0.0);
  float a = rough * rough;
  float a2 = a * a;
  float d = ndh * ndh * (a2 - 1.0) + 1.0;
  return a2 / max(3.14159 * d * d, 0.001);
}

void main() {
  vec3 V = normalize(uEyePos - vWorldPos);
  vec3 N = normalize(vNormal);
  if (uBackPass > 0.5) N = -N;

  float ndv = clamp(abs(dot(N, V)), 0.0, 1.0);
  float fresnel = pow(1.0 - ndv, 2.5);
  float fresnelTight = pow(1.0 - ndv, 4.2);

  vec3 Lkey  = normalize(vec3(-0.42, 0.84, 0.72));
  vec3 Lrim  = normalize(vec3( 0.88, 0.24, 0.34));
  vec3 Lwarm = normalize(vec3(-0.68,-0.28, 0.52));
  vec3 Ltop  = normalize(vec3( 0.12, 0.96,-0.25));

  float diffKey  = max(dot(N, Lkey), 0.0);
  float diffRim  = max(dot(N, Lrim), 0.0);
  float diffWarm = max(dot(N, Lwarm), 0.0);

  float microGrain = 0.92 + 0.08 * sin(dot(vWorldPos.xy * 52.0, vec2(0.7, 1.3)) + vNormal.x * 9.0);
  float scan = 0.93 + 0.07 * sin(vWorldPos.y * 105.0 - uTime * (3.6 + uBusy * 3.8 + uGlitch * 14.0));
  float wave = 0.5 + 0.5 * sin(vWorldPos.y * 5.2 - uTime * (2.2 + uBusy * 3.2));
  float energyBoost = (0.14 + uBusy * 0.22 + uPulse * 0.45 + uHappy * 0.25) * pow(wave, 3.0);

  float minB = min(vBary.x, min(vBary.y, vBary.z));
  float edgeBevel = 1.0 - smoothstep(0.0, 0.078, minB);

  vec3 baseCyan = mix(vec3(0.22, 0.92, 1.0), vec3(0.55, 0.48, 1.0), uNight * 0.48);
  baseCyan = mix(baseCyan, vec3(1.0, 0.78, 0.34), uHappy * 0.32 + uWarmth * 0.22);
  vec3 holoCyan = mix(baseCyan, vec3(1.0, 0.36, 0.32), max(uAlert * 0.78, uGlitch * 0.65));

  if (vMat > 5.5) {
    vec3 emBase = vec3(0.16, 0.96, 0.68) * (0.35 + 0.55 * diffKey);
    float sp = ggxSpec(N, V, Lkey, 0.14) * 0.65;
    vec3 col = emBase + vec3(0.85, 1.0, 0.94) * sp + vec3(0.25, 1.0, 0.75) * (fresnel * 0.72 + edgeBevel * 0.35);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.22 : clamp(0.42 + fresnel * 0.28, 0.36, 0.74));
    return;
  }
  if (vMat > 4.5) {
    vec3 vBase = vec3(0.62, 0.34, 1.0) * (0.32 + 0.58 * diffKey);
    float sp = ggxSpec(N, V, Lkey, 0.15) * 0.6;
    vec3 col = vBase + vec3(0.96, 0.86, 1.0) * sp + vec3(0.88, 0.44, 1.0) * (fresnel * 0.75 + edgeBevel * 0.34);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.22 : clamp(0.44 + fresnel * 0.28, 0.36, 0.76));
    return;
  }
  if (vMat > 3.5) {
    vec3 gBase = vec3(1.0, 0.72, 0.16) * (0.34 + 0.58 * diffKey + 0.18 * diffWarm);
    float sp = ggxSpec(N, V, Lkey, 0.14) * 0.68;
    vec3 col = gBase + vec3(1.0, 0.96, 0.82) * sp + vec3(1.0, 0.82, 0.34) * (fresnel * 0.70 + edgeBevel * 0.36);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.24 : clamp(0.48 + fresnel * 0.26, 0.40, 0.80));
    return;
  }
  if (vMat > 2.5) {
    vec3 eyeCore = mix(uEyeMood, vec3(1.0, 0.42, 0.35), uAlert * 0.8);
    float coreHot = pow(ndv, 1.35);
    vec3 col = mix(eyeCore * 0.88, vec3(0.98, 1.0, 1.0), coreHot * 0.80);
    float spec = ggxSpec(N, V, Lkey, 0.08) * 0.62;
    col += vec3(1.0) * spec + eyeCore * (0.38 + uBusy * 0.25 + uPulse * 0.42 + uHappy * 0.38);
    outColor = vec4(col, (uBackPass > 0.5) ? 0.35 : 0.96);
    return;
  }
  if (vMat > 1.5) {
    vec3 crownRed = mix(vec3(0.92, 0.24, 0.19), vec3(1.0, 0.52, 0.18), uWarmth * 0.45 + uHappy * 0.3);
    vec3 crownRim = vec3(1.0, 0.58, 0.42);
    vec3 base = crownRed * (0.28 + 0.58 * diffKey + 0.22 * diffWarm) * microGrain;
    float specSharp = ggxSpec(N, V, Lkey, 0.14) * 0.60;
    float specTop   = ggxSpec(N, V, Ltop, 0.19) * 0.38;
    vec3 col = base
      + vec3(1.0, 0.88, 0.80) * (specSharp + specTop)
      + crownRim * (fresnel * 0.68 + edgeBevel * 0.28)
      + holoCyan * (diffRim * 0.12 + energyBoost * 0.18);
    col *= scan;
    outColor = (uBackPass > 0.5)
      ? vec4(col * 0.55 + crownRed * 0.18, 0.26)
      : vec4(col, clamp(0.50 + fresnel * 0.22 + specSharp * 0.14, 0.44, 0.80));
    return;
  }

  float innerDark = (vMat > 0.5) ? 0.68 : 1.0;
  vec3 obsidianDeep = vec3(0.018, 0.022, 0.032) * innerDark;
  vec3 obsidianMid  = vec3(0.072, 0.084, 0.106) * innerDark;
  vec3 base = mix(obsidianDeep, obsidianMid, diffKey * 0.85 + 0.15) * microGrain;

  float specClearKey = ggxSpec(N, V, Lkey, 0.10) * 0.74;
  float specBroadKey = ggxSpec(N, V, Lkey, 0.34) * 0.28;
  float specClearTop = ggxSpec(N, V, Ltop, 0.13) * 0.50;
  float specRimCyan  = ggxSpec(N, V, Lrim, 0.22) * 0.36;
  float specWarm     = ggxSpec(N, V, Lwarm, 0.30) * (0.16 + uWarmth * 0.28);

  vec3 R = reflect(-V, N);
  float envBand = smoothstep(-0.15, 0.88, R.y);
  vec3 envRefl = mix(vec3(0.012, 0.020, 0.032), vec3(0.24, 0.28, 0.34), envBand) * (0.18 + 0.50 * fresnel);

  vec3 col = base
    + envRefl
    + vec3(0.92, 0.96, 1.0) * (specClearKey + specBroadKey + specClearTop)
    + holoCyan * (specRimCyan + diffRim * 0.09 + fresnel * 0.32 + fresnelTight * 0.28)
    + vec3(1.0, 0.42, 0.28) * (specWarm + diffWarm * (0.05 + uWarmth * 0.12))
    + holoCyan * (edgeBevel * (0.12 + uBusy * 0.12 + uPulse * 0.22 + uHappy * 0.14) + energyBoost * 0.28);

  col *= scan;
  if (uBackPass > 0.5) {
    outColor = vec4(col * 0.42 + holoCyan * (0.035 + fresnel * 0.12), 0.24);
  } else {
    float alpha = clamp(0.49 + fresnel * 0.18 + clamp(specClearKey, 0.0, 0.18), 0.46, 0.72);
    outColor = vec4(col, alpha);
  }
}
"#;

const VS_LINE: &str = r#"#version 330 core
in vec3 aPos;
in float aMat;
in float aPhase;
uniform mat4 uMVP;
uniform vec3 uEyePos;
out float vMat;
out float vPhase;
out float vDepth;
out vec3 vWorldPos;
void main() {
  vMat = aMat;
  vPhase = aPhase;
  vWorldPos = aPos;
  vDepth = clamp((distance(uEyePos, aPos) - 1.9) / 2.2, 0.0, 1.0);
  gl_Position = uMVP * vec4(aPos, 1.0);
}
"#;

const FS_LINE: &str = r#"#version 330 core
in float vMat;
in float vPhase;
in float vDepth;
in vec3 vWorldPos;
uniform float uTime;
uniform float uBusy;
uniform float uAlert;
uniform float uPulse;
uniform float uWarmth;
uniform float uNight;
uniform float uHappy;
uniform float uAlphaScale;
out vec4 outColor;
void main() {
  float wave = 0.5 + 0.5 * sin(vWorldPos.y * 5.8 + vWorldPos.x * 3.1 - uTime * (2.6 + uBusy * 3.8) + vPhase);
  float shimmer = 0.70 + 0.30 * pow(wave, 2.0) + uPulse * 0.45 + uHappy * 0.22;
  vec3 baseCyan = mix(vec3(0.28, 0.94, 1.0), vec3(0.58, 0.50, 1.0), uNight * 0.42);
  vec3 cyan = mix(baseCyan, vec3(1.0, 0.40, 0.34), uAlert * 0.75);
  vec3 col;
  if (vMat > 5.5) col = vec3(0.24, 1.0, 0.72);
  else if (vMat > 4.5) col = vec3(0.84, 0.44, 1.0);
  else if (vMat > 3.5) col = vec3(1.0, 0.80, 0.28);
  else if (vMat > 1.5 && vMat < 2.5) col = mix(vec3(1.0, 0.42, 0.34), vec3(1.0, 0.78, 0.58), shimmer * 0.45);
  else {
    col = mix(vec3(0.24, 0.76, 0.84), cyan, shimmer * 0.74);
    col = mix(col, vec3(1.0, 0.76, 0.36), uWarmth * 0.22 + uHappy * 0.22);
  }
  float depthFade = mix(1.0, 0.34, vDepth);
  float alpha = clamp((0.26 + uBusy * 0.14 + uPulse * 0.24 + uHappy * 0.10) * shimmer * depthFade * uAlphaScale, 0.04, 0.86);
  outColor = vec4(col * (0.95 + uPulse * 0.4), alpha);
}
"#;

const VS_POINT: &str = r#"#version 330 core
in vec3 aPos;
in float aMat;
in float aGlow;
in float aSize;
uniform mat4 uMVP;
uniform vec3 uEyePos;
uniform float uCanvasScale;
uniform float uTime;
uniform float uBusy;
uniform float uPulse;
out float vMat;
out float vGlow;
out float vDepth;
out float vTwinkle;
void main() {
  vMat = aMat;
  vGlow = aGlow;
  float dist = distance(uEyePos, aPos);
  vDepth = clamp((dist - 1.9) / 2.2, 0.0, 1.0);
  float wave = 0.5 + 0.5 * sin(aPos.y * 6.4 + aPos.x * 4.2 + aPos.z * 3.5 - uTime * (2.8 + uBusy * 4.2));
  vTwinkle = 0.68 + 0.32 * pow(wave, 2.2) + uPulse * 0.55;
  gl_Position = uMVP * vec4(aPos, 1.0);
  float basePx = aSize * uCanvasScale * (2.9 / max(dist, 1.2));
  gl_PointSize = clamp(basePx * (0.88 + 0.24 * vTwinkle), 2.0, 68.0);
}
"#;

const FS_POINT: &str = r#"#version 330 core
in float vMat;
in float vGlow;
in float vDepth;
in float vTwinkle;
uniform float uAlert;
uniform float uBusy;
uniform float uAlphaScale;
uniform vec3 uEyeMood;
out vec4 outColor;
void main() {
  vec2 p = gl_PointCoord * 2.0 - 1.0;
  float r2 = dot(p, p);
  if (r2 > 1.0) discard;
  float core = exp(-r2 * 10.5);
  float halo = exp(-r2 * 2.7) * 0.58;
  float intensity = (core + halo) * vGlow * vTwinkle;

  vec3 cyan = mix(vec3(0.32, 0.95, 1.0), vec3(1.0, 0.42, 0.35), uAlert * 0.75);
  vec3 baseCol;
  if (vMat > 5.5) baseCol = vec3(0.26, 1.0, 0.74);
  else if (vMat > 4.5) baseCol = vec3(0.84, 0.46, 1.0);
  else if (vMat > 3.5) baseCol = vec3(1.0, 0.82, 0.32);
  else if (vMat > 2.5) baseCol = mix(uEyeMood, vec3(1.0, 0.42, 0.35), uAlert * 0.75);
  else if (vMat > 1.5) baseCol = vec3(1.0, 0.48, 0.38);
  else baseCol = cyan;

  vec3 col = mix(baseCol, vec3(0.96, 1.0, 1.0), core * 0.74);
  float depthFade = mix(1.0, 0.30, vDepth);
  float alpha = clamp(intensity * (0.48 + uBusy * 0.16) * depthFade * uAlphaScale, 0.0, 0.96);
  outColor = vec4(col * alpha, alpha);
}
"#;

fn mat4_perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fovy * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        f / aspect, 0.0, 0.0, 0.0,
        0.0, f, 0.0, 0.0,
        0.0, 0.0, (far + near) * nf, -1.0,
        0.0, 0.0, 2.0 * far * near * nf, 0.0,
    ]
}

fn mat4_look_at(eye: [f32; 3], center: [f32; 3], up: [f32; 3]) -> [f32; 16] {
    let mut zx = eye[0] - center[0];
    let mut zy = eye[1] - center[1];
    let mut zz = eye[2] - center[2];
    let zl = (zx * zx + zy * zy + zz * zz).sqrt().max(1e-6);
    zx /= zl; zy /= zl; zz /= zl;

    let mut xx = up[1] * zz - up[2] * zy;
    let mut xy = up[2] * zx - up[0] * zz;
    let mut xz = up[0] * zy - up[1] * zx;
    let xl = (xx * xx + xy * xy + xz * xz).sqrt().max(1e-6);
    xx /= xl; xy /= xl; xz /= xl;

    let yx = zy * xz - zz * xy;
    let yy = zz * xx - zx * xz;
    let yz = zx * xy - zy * xx;

    [
        xx, yx, zx, 0.0,
        xy, yy, zy, 0.0,
        xz, yz, zz, 0.0,
        -(xx * eye[0] + xy * eye[1] + xz * eye[2]),
        -(yx * eye[0] + yy * eye[1] + yz * eye[2]),
        -(zx * eye[0] + zy * eye[1] + zz * eye[2]),
        1.0,
    ]
}

fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0_f32; 16];
    for c in 0..4 {
        let (b0, b1, b2, b3) = (b[c * 4], b[c * 4 + 1], b[c * 4 + 2], b[c * 4 + 3]);
        out[c * 4]     = a[0] * b0 + a[4] * b1 + a[8]  * b2 + a[12] * b3;
        out[c * 4 + 1] = a[1] * b0 + a[5] * b1 + a[9]  * b2 + a[13] * b3;
        out[c * 4 + 2] = a[2] * b0 + a[6] * b1 + a[10] * b2 + a[14] * b3;
        out[c * 4 + 3] = a[3] * b0 + a[7] * b1 + a[11] * b2 + a[15] * b3;
    }
    out
}

unsafe fn compile_shader(gl: &GlFns, kind: u32, src: &str) -> Result<u32, String> {
    let sh = (gl.create_shader)(kind);
    let cs = CString::new(src).map_err(|_| "shader nul byte")?;
    let p = cs.as_ptr();
    (gl.shader_source)(sh, 1, &p, ptr::null());
    (gl.compile_shader)(sh);
    let mut ok = 0;
    (gl.get_shader_iv)(sh, GL_COMPILE_STATUS, &mut ok);
    if ok == 0 {
        (gl.delete_shader)(sh);
        return Err("OpenGL shader compile failed".into());
    }
    Ok(sh)
}

unsafe fn create_program(gl: &GlFns, vs_src: &str, fs_src: &str) -> Result<u32, String> {
    let vs = compile_shader(gl, GL_VERTEX_SHADER, vs_src)?;
    let fs = compile_shader(gl, GL_FRAGMENT_SHADER, fs_src)?;
    let prog = (gl.create_program)();
    (gl.attach_shader)(prog, vs);
    (gl.attach_shader)(prog, fs);
    (gl.link_program)(prog);
    (gl.delete_shader)(vs);
    (gl.delete_shader)(fs);
    let mut ok = 0;
    (gl.get_program_iv)(prog, GL_LINK_STATUS, &mut ok);
    if ok == 0 {
        (gl.delete_program)(prog);
        return Err("OpenGL program link failed".into());
    }
    Ok(prog)
}

unsafe fn uloc(gl: &GlFns, prog: u32, name: &str) -> c_int {
    let cs = CString::new(name).unwrap();
    (gl.get_uniform_location)(prog, cs.as_ptr())
}

unsafe fn aloc(gl: &GlFns, prog: u32, name: &str) -> c_uint {
    let cs = CString::new(name).unwrap();
    (gl.get_attrib_location)(prog, cs.as_ptr()).max(0) as c_uint
}

pub struct GlRenderer {
    gl: GlFns,
    prog_facet: u32,
    prog_line: u32,
    prog_point: u32,
    tri_vao: u32,
    tri_vbo: u32,
    line_vao: u32,
    line_vbo: u32,
    pt_vao: u32,
    pt_vbo: u32,
    // Uniforms
    uf_mvp: c_int, uf_eye: c_int, uf_time: c_int, uf_busy: c_int, uf_alert: c_int,
    uf_pulse: c_int, uf_back: c_int, uf_warmth: c_int, uf_night: c_int, uf_happy: c_int,
    uf_glitch: c_int, uf_eyemood: c_int,
    ul_mvp: c_int, ul_eye: c_int, ul_time: c_int, ul_busy: c_int, ul_alert: c_int,
    ul_pulse: c_int, ul_warmth: c_int, ul_night: c_int, ul_happy: c_int, ul_alpha: c_int,
    up_mvp: c_int, up_eye: c_int, up_scale: c_int, up_time: c_int, up_busy: c_int,
    up_alert: c_int, up_pulse: c_int, up_alpha: c_int, up_eyemood: c_int,
    // Pre-allocated per-frame CPU staging buffers (zero per-frame allocation)
    deformed: [[f32; 3]; V_COUNT],
    tri_buf: Vec<f32>,
    line_buf: Vec<f32>,
    pt_buf: Vec<f32>,
}

impl GlRenderer {
    pub fn new(sdl: &Sdl3) -> Result<Self, String> {
        let gl = GlFns::load(sdl)?;
        let max_tris = T_COUNT + MAX_PROP_TRIS;
        let max_lines = E_COUNT + MAX_EXTRA_LINES;
        let max_pts = V_COUNT + 2 + AMBIENT_MOTES + MAX_PARTICLES;

        unsafe {
            let prog_facet = create_program(&gl, VS_FACET, FS_FACET)?;
            let prog_line = create_program(&gl, VS_LINE, FS_LINE)?;
            let prog_point = create_program(&gl, VS_POINT, FS_POINT)?;

            let (mut tri_vao, mut tri_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut tri_vao);
            (gl.gen_buffers)(1, &mut tri_vbo);
            (gl.bind_vertex_array)(tri_vao);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, tri_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (max_tris * 3 * 10 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            let f_stride = 10 * 4;
            let a_pos_f = aloc(&gl, prog_facet, "aPos");
            let a_norm_f = aloc(&gl, prog_facet, "aNorm");
            let a_mat_f = aloc(&gl, prog_facet, "aMat");
            let a_bary_f = aloc(&gl, prog_facet, "aBary");
            (gl.enable_vertex_attrib_array)(a_pos_f);
            (gl.vertex_attrib_pointer)(a_pos_f, 3, GL_FLOAT, GL_FALSE, f_stride, ptr::null());
            (gl.enable_vertex_attrib_array)(a_norm_f);
            (gl.vertex_attrib_pointer)(a_norm_f, 3, GL_FLOAT, GL_FALSE, f_stride, 12 as *const c_void);
            (gl.enable_vertex_attrib_array)(a_mat_f);
            (gl.vertex_attrib_pointer)(a_mat_f, 1, GL_FLOAT, GL_FALSE, f_stride, 24 as *const c_void);
            (gl.enable_vertex_attrib_array)(a_bary_f);
            (gl.vertex_attrib_pointer)(a_bary_f, 3, GL_FLOAT, GL_FALSE, f_stride, 28 as *const c_void);

            let (mut line_vao, mut line_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut line_vao);
            (gl.gen_buffers)(1, &mut line_vbo);
            (gl.bind_vertex_array)(line_vao);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, line_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (max_lines * 2 * 5 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            let l_stride = 5 * 4;
            let a_pos_l = aloc(&gl, prog_line, "aPos");
            let a_mat_l = aloc(&gl, prog_line, "aMat");
            let a_ph_l = aloc(&gl, prog_line, "aPhase");
            (gl.enable_vertex_attrib_array)(a_pos_l);
            (gl.vertex_attrib_pointer)(a_pos_l, 3, GL_FLOAT, GL_FALSE, l_stride, ptr::null());
            (gl.enable_vertex_attrib_array)(a_mat_l);
            (gl.vertex_attrib_pointer)(a_mat_l, 1, GL_FLOAT, GL_FALSE, l_stride, 12 as *const c_void);
            (gl.enable_vertex_attrib_array)(a_ph_l);
            (gl.vertex_attrib_pointer)(a_ph_l, 1, GL_FLOAT, GL_FALSE, l_stride, 16 as *const c_void);

            let (mut pt_vao, mut pt_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut pt_vao);
            (gl.gen_buffers)(1, &mut pt_vbo);
            (gl.bind_vertex_array)(pt_vao);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, pt_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (max_pts * 6 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            let p_stride = 6 * 4;
            let a_pos_p = aloc(&gl, prog_point, "aPos");
            let a_mat_p = aloc(&gl, prog_point, "aMat");
            let a_glow_p = aloc(&gl, prog_point, "aGlow");
            let a_size_p = aloc(&gl, prog_point, "aSize");
            (gl.enable_vertex_attrib_array)(a_pos_p);
            (gl.vertex_attrib_pointer)(a_pos_p, 3, GL_FLOAT, GL_FALSE, p_stride, ptr::null());
            (gl.enable_vertex_attrib_array)(a_mat_p);
            (gl.vertex_attrib_pointer)(a_mat_p, 1, GL_FLOAT, GL_FALSE, p_stride, 12 as *const c_void);
            (gl.enable_vertex_attrib_array)(a_glow_p);
            (gl.vertex_attrib_pointer)(a_glow_p, 1, GL_FLOAT, GL_FALSE, p_stride, 16 as *const c_void);
            (gl.enable_vertex_attrib_array)(a_size_p);
            (gl.vertex_attrib_pointer)(a_size_p, 1, GL_FLOAT, GL_FALSE, p_stride, 20 as *const c_void);

            (gl.bind_vertex_array)(0);
            (gl.enable)(GL_PROGRAM_POINT_SIZE);
            (gl.enable)(GL_MULTISAMPLE);

            Ok(Self {
                uf_mvp: uloc(&gl, prog_facet, "uMVP"),
                uf_eye: uloc(&gl, prog_facet, "uEyePos"),
                uf_time: uloc(&gl, prog_facet, "uTime"),
                uf_busy: uloc(&gl, prog_facet, "uBusy"),
                uf_alert: uloc(&gl, prog_facet, "uAlert"),
                uf_pulse: uloc(&gl, prog_facet, "uPulse"),
                uf_back: uloc(&gl, prog_facet, "uBackPass"),
                uf_warmth: uloc(&gl, prog_facet, "uWarmth"),
                uf_night: uloc(&gl, prog_facet, "uNight"),
                uf_happy: uloc(&gl, prog_facet, "uHappy"),
                uf_glitch: uloc(&gl, prog_facet, "uGlitch"),
                uf_eyemood: uloc(&gl, prog_facet, "uEyeMood"),
                ul_mvp: uloc(&gl, prog_line, "uMVP"),
                ul_eye: uloc(&gl, prog_line, "uEyePos"),
                ul_time: uloc(&gl, prog_line, "uTime"),
                ul_busy: uloc(&gl, prog_line, "uBusy"),
                ul_alert: uloc(&gl, prog_line, "uAlert"),
                ul_pulse: uloc(&gl, prog_line, "uPulse"),
                ul_warmth: uloc(&gl, prog_line, "uWarmth"),
                ul_night: uloc(&gl, prog_line, "uNight"),
                ul_happy: uloc(&gl, prog_line, "uHappy"),
                ul_alpha: uloc(&gl, prog_line, "uAlphaScale"),
                up_mvp: uloc(&gl, prog_point, "uMVP"),
                up_eye: uloc(&gl, prog_point, "uEyePos"),
                up_scale: uloc(&gl, prog_point, "uCanvasScale"),
                up_time: uloc(&gl, prog_point, "uTime"),
                up_busy: uloc(&gl, prog_point, "uBusy"),
                up_alert: uloc(&gl, prog_point, "uAlert"),
                up_pulse: uloc(&gl, prog_point, "uPulse"),
                up_alpha: uloc(&gl, prog_point, "uAlphaScale"),
                up_eyemood: uloc(&gl, prog_point, "uEyeMood"),
                gl,
                prog_facet,
                prog_line,
                prog_point,
                tri_vao,
                tri_vbo,
                line_vao,
                line_vbo,
                pt_vao,
                pt_vbo,
                deformed: [[0.0; 3]; V_COUNT],
                tri_buf: Vec::with_capacity(max_tris * 3 * 10),
                line_buf: Vec::with_capacity(max_lines * 2 * 5),
                pt_buf: Vec::with_capacity(max_pts * 6),
            })
        }
    }

    pub fn render(&mut self, w: i32, h: i32, t: f32, mode: WorkMode, brain: &CharacterBrain) {
        if w < 2 || h < 2 {
            return;
        }
        let pose = &brain.pose;
        deform_skeleton(&mut self.deformed, pose, t);

        let busy_val = if mode.is_task_active() { 1.0 } else { 0.0 };
        let alert_val = if matches!(mode, WorkMode::Alert | WorkMode::Error) { 1.0 } else { 0.0 };

        self.tri_buf.clear();
        self.line_buf.clear();
        self.pt_buf.clear();

        let mut sink = GeometrySink {
            tri_buf: &mut self.tri_buf,
            tri_count: 0,
            max_tris: T_COUNT + MAX_PROP_TRIS,
            line_buf: &mut self.line_buf,
            line_count: 0,
            max_lines: E_COUNT + MAX_EXTRA_LINES,
        };

        for tri in &TRIANGLES {
            sink.push_tri(
                self.deformed[tri[0] as usize],
                self.deformed[tri[1] as usize],
                self.deformed[tri[2] as usize],
                tri[3] as u8,
            );
        }
        for (ei, edge) in EDGES.iter().enumerate() {
            sink.push_line(
                self.deformed[edge[0] as usize],
                self.deformed[edge[1] as usize],
                edge[2] as u8,
                (ei % 17) as f32 * 0.37,
            );
        }
        build_scene_extras(&mut sink, &self.deformed, pose, t, busy_val, brain.pulse);

        let tri_count = sink.tri_count as c_int;
        let line_count = sink.line_count as c_int;

        // Pack vertices + eye halos + ambient motes + 3D particles
        let mut pt_count = 0usize;
        for (i, v) in VERTICES.iter().enumerate() {
            let p = self.deformed[i];
            let base_sz = if v.mat == 3 { 7.2 } else if v.mat == 2 { 6.5 } else { 6.2 };
            let sz = base_sz * (0.72 + v.glow * 0.28);
            self.pt_buf.extend_from_slice(&[
                p[0], p[1], p[2], v.mat as f32, v.glow * if v.mat == 3 { 1.25 } else { 0.88 }, sz,
            ]);
            pt_count += 1;
        }

        // Left & right eye bloom halos
        let (mut el, mut elc) = ([0.0_f32; 3], 0.0_f32);
        let (mut er, mut erc) = ([0.0_f32; 3], 0.0_f32);
        for (i, v) in VERTICES.iter().enumerate() {
            if v.mat == 3 {
                let p = self.deformed[i];
                if v.pos[0] < 0.0 {
                    el[0] += p[0]; el[1] += p[1]; el[2] += p[2]; elc += 1.0;
                } else {
                    er[0] += p[0]; er[1] += p[1]; er[2] += p[2]; erc += 1.0;
                }
            }
        }
        let eye_bloom = 28.0 * (0.65 + 0.35 * pose.eye_open_l.max(pose.eye_open_r));
        self.pt_buf.extend_from_slice(&[
            el[0] / elc.max(1.0), el[1] / elc.max(1.0), el[2] / elc.max(1.0),
            3.0, 1.35 * pose.eye_open_l.clamp(0.25, 1.3), eye_bloom,
            er[0] / erc.max(1.0), er[1] / erc.max(1.0), er[2] / erc.max(1.0),
            3.0, 1.35 * pose.eye_open_r.clamp(0.25, 1.3), eye_bloom,
        ]);
        pt_count += 2;

        // Ambient rising holo motes
        for i in 0..AMBIENT_MOTES {
            let ang = (i as f32 / AMBIENT_MOTES as f32) * PI * 2.0 + i as f32 * 1.618 + t * 0.35;
            let rad = 0.28 + ((i * 37) % 100) as f32 / 100.0 * 0.44;
            let speed = 0.13 + (i % 5) as f32 * 0.032;
            let prog = ((i as f32 / AMBIENT_MOTES as f32) + t * speed * (1.0 + busy_val * 0.85)) % 1.0;
            let r = rad * (1.0 - prog * 0.22);
            let fade = (prog * PI).sin();
            let mat: f32 = if pose.happy_glow > 0.45 { 4.0 } else if i % 6 == 0 { 2.0 } else if i % 5 == 0 { 5.0 } else { 0.0 };
            let sz = 5.4 * (0.72 + (i % 3) as f32 * 0.34);
            self.pt_buf.extend_from_slice(&[ang.cos() * r, -0.78 + prog * 1.75, ang.sin() * r, mat, fade * 0.92, sz]);
            pt_count += 1;
        }

        // Active 3D VFX particles
        for pt in &brain.particles {
            if !pt.active {
                continue;
            }
            let u = (pt.life / pt.max_life).clamp(0.0, 1.0);
            let fade = (u * PI).sin();
            self.pt_buf.extend_from_slice(&[
                pt.pos[0], pt.pos[1], pt.pos[2], pt.mat as f32, fade * 1.35, pt.size * (0.7 + 0.4 * fade),
            ]);
            pt_count += 1;
        }

        let eye_pos = [0.0_f32, 0.14, 2.98];
        let proj = mat4_perspective(0.74, w as f32 / h as f32, 0.2, 20.0);
        let view = mat4_look_at(eye_pos, [0.0, 0.08, 0.0], [0.0, 1.0, 0.0]);
        let mvp = mat4_mul(&proj, &view);

        let gl = &self.gl;
        unsafe {
            (gl.viewport)(0, 0, w, h);
            (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.tri_vbo);
            (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.tri_buf.len() * 4) as isize, self.tri_buf.as_ptr() as *const c_void);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.line_vbo);
            (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.line_buf.len() * 4) as isize, self.line_buf.as_ptr() as *const c_void);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.pt_vbo);
            (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.pt_buf.len() * 4) as isize, self.pt_buf.as_ptr() as *const c_void);

            (gl.enable)(GL_DEPTH_TEST);
            (gl.depth_func)(GL_LEQUAL);
            (gl.enable)(GL_BLEND);

            // PASS 1: Translucent Back Faces
            (gl.use_program)(self.prog_facet);
            (gl.bind_vertex_array)(self.tri_vao);
            (gl.uniform_matrix4fv)(self.uf_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.uniform3fv)(self.uf_eye, 1, eye_pos.as_ptr());
            (gl.uniform1f)(self.uf_time, t);
            (gl.uniform1f)(self.uf_busy, busy_val);
            (gl.uniform1f)(self.uf_alert, alert_val);
            (gl.uniform1f)(self.uf_pulse, brain.pulse);
            (gl.uniform1f)(self.uf_warmth, pose.warm_glow);
            (gl.uniform1f)(self.uf_night, pose.night_glow);
            (gl.uniform1f)(self.uf_happy, pose.happy_glow);
            (gl.uniform1f)(self.uf_glitch, pose.glitch);
            (gl.uniform3fv)(self.uf_eyemood, 1, pose.eye_mood.as_ptr());
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            (gl.enable)(GL_CULL_FACE);
            (gl.cull_face)(GL_FRONT);
            (gl.depth_mask)(GL_FALSE);
            (gl.uniform1f)(self.uf_back, 1.0);
            (gl.draw_arrays)(GL_TRIANGLES, 0, tri_count * 3);

            // PASS 2: Internal Wireframe
            (gl.use_program)(self.prog_line);
            (gl.bind_vertex_array)(self.line_vao);
            (gl.uniform_matrix4fv)(self.ul_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.uniform3fv)(self.ul_eye, 1, eye_pos.as_ptr());
            (gl.uniform1f)(self.ul_time, t);
            (gl.uniform1f)(self.ul_busy, busy_val);
            (gl.uniform1f)(self.ul_alert, alert_val);
            (gl.uniform1f)(self.ul_pulse, brain.pulse);
            (gl.uniform1f)(self.ul_warmth, pose.warm_glow);
            (gl.uniform1f)(self.ul_night, pose.night_glow);
            (gl.uniform1f)(self.ul_happy, pose.happy_glow);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE);
            (gl.uniform1f)(self.ul_alpha, 0.36);
            (gl.draw_arrays)(GL_LINES, 0, line_count * 2);

            // PASS 3: Front Translucent Obsidian & Crystal Faces
            (gl.use_program)(self.prog_facet);
            (gl.bind_vertex_array)(self.tri_vao);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            (gl.cull_face)(GL_BACK);
            (gl.depth_mask)(GL_TRUE);
            (gl.uniform1f)(self.uf_back, 0.0);
            (gl.draw_arrays)(GL_TRIANGLES, 0, tri_count * 3);

            // PASS 4: Front Glowing Wireframe
            (gl.use_program)(self.prog_line);
            (gl.bind_vertex_array)(self.line_vao);
            (gl.disable)(GL_CULL_FACE);
            (gl.depth_mask)(GL_FALSE);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE);
            (gl.uniform1f)(self.ul_alpha, 0.84);
            (gl.draw_arrays)(GL_LINES, 0, line_count * 2);

            // PASS 5: Glowing Vertices + Eye Halos + Motes + 3D Particles
            (gl.use_program)(self.prog_point);
            (gl.bind_vertex_array)(self.pt_vao);
            (gl.uniform_matrix4fv)(self.up_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.uniform3fv)(self.up_eye, 1, eye_pos.as_ptr());
            (gl.uniform1f)(self.up_scale, (w.min(h) as f32) / 140.0);
            (gl.uniform1f)(self.up_time, t);
            (gl.uniform1f)(self.up_busy, busy_val);
            (gl.uniform1f)(self.up_alert, alert_val);
            (gl.uniform1f)(self.up_pulse, brain.pulse);
            (gl.uniform3fv)(self.up_eyemood, 1, pose.eye_mood.as_ptr());
            (gl.disable)(GL_DEPTH_TEST);
            (gl.blend_func)(GL_ONE, GL_ONE);
            (gl.uniform1f)(self.up_alpha, 0.28);
            (gl.draw_arrays)(GL_POINTS, 0, V_COUNT as c_int);
            (gl.enable)(GL_DEPTH_TEST);
            (gl.uniform1f)(self.up_alpha, 0.90);
            (gl.draw_arrays)(GL_POINTS, 0, pt_count as c_int);

            (gl.depth_mask)(GL_TRUE);
            (gl.bind_vertex_array)(0);
        }
    }
}
