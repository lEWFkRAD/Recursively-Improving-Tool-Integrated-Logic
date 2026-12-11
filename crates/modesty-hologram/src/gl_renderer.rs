//! 100x-Efficiency GPU-Skinned OpenGL 3.3 Core Renderer + Visibility Boost + 2D Holo HUD.
//! - Static HD sculpted mouse mesh uploaded ONCE at startup (GL_STATIC_DRAW -> 0 bytes/frame mesh upload!)
//! - 15 bone matrices (960 bytes/frame) + micro-expression uniforms skin every vertex in parallel on GPU
//! - Hardware screen-space derivative normals (`dFdx`/`dFdy`) eliminate all CPU cross-products
//! - High-contrast obsidian crystal lighting + grounding disc for crisp visibility on light & dark wallpapers
//! - Built-in zero-dependency 2D HUD quad + 5x7 crisp bitmap font batch renderer for Click-to-Talk & Job HUD

#![allow(non_camel_case_types, dead_code)]

use crate::brain::{compute_bone_matrices, m4_transform_pt, CharacterBrain, WorkMode, MAX_PARTICLES};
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
const GL_STATIC_DRAW: u32 = 0x88E4;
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

const AMBIENT_MOTES: usize = 12;
const MAX_HUD_VERTS: usize = 24_000; // Plenty for rounded glass panel + pills + crisp bitmap text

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
    uniform2f: unsafe extern "C" fn(c_int, c_float, c_float),
    uniform3fv: unsafe extern "C" fn(c_int, c_int, *const c_float),
    uniform4f: unsafe extern "C" fn(c_int, c_float, c_float, c_float, c_float),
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
                uniform2f: gl_sym(sdl, "glUniform2f")?,
                uniform3fv: gl_sym(sdl, "glUniform3fv")?,
                uniform4f: gl_sym(sdl, "glUniform4f")?,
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

// Shared GLSL GPU-skinning snippet (runs in parallel on GPU for every vertex!)
const SKIN_GLSL: &str = r#"
uniform mat4 uBones[15];
uniform float uUseSkin;
uniform vec4 uEyeMorph;   // (eyeOpenL, eyeOpenR, eyeHappy, eyeFocus)
uniform vec4 uMiscMorph;  // (eyeGazeX, eyeGazeY, sniff, breath)
uniform float uGlitch;
uniform float uTime;

vec3 skinVertex(vec3 p, float boneF, float roleF) {
  if (uUseSkin < 0.5) return p;
  int bone = clamp(int(boneF + 0.5), 0, 14);
  int role = int(roleF + 0.5);

  if (bone == 0 && p.y > -0.52 && p.y < 0.08) {
    float bs = 1.0 + uMiscMorph.w * 0.022;
    p.x *= bs; p.z *= bs;
  }
  if (role == 1 || role == 2) {
    float ecx = (role == 1) ? -0.165 : 0.165;
    float ecy = 0.365;
    float open = (role == 1) ? uEyeMorph.x : uEyeMorph.y;
    float ex = p.x - ecx;
    float ey = (p.y - ecy) * open;
    if (uEyeMorph.w > 0.01 && ey > 0.0) {
      float innerSign = (role == 1) ? 1.0 : -1.0;
      ey -= max(0.0, ex * innerSign) * 0.32 * uEyeMorph.w;
    }
    if (uEyeMorph.z > 0.01) {
      float arch = (0.040 - ex * ex * 7.8) * uEyeMorph.z;
      ey = ey * (1.0 - 0.58 * uEyeMorph.z) + arch;
    }
    p.x = ecx + ex + uMiscMorph.x;
    p.y = ecy + ey + uMiscMorph.y;
  }
  if (role == 3) {
    p.y += uMiscMorph.z * 0.022;
    p.z += uMiscMorph.z * 0.014;
  } else if (role == 4) {
    p.y += uMiscMorph.z * 0.009;
  }

  vec3 wp = (uBones[bone] * vec4(p, 1.0)).xyz;
  if (uGlitch > 0.03) {
    float band = sin(wp.y * 28.0 + uTime * 48.0);
    if (abs(band) > 0.78) wp.x += sign(band) * uGlitch * 0.055;
  }
  return wp;
}
"#;

const VS_FACET_BODY: &str = r#"
in vec3 aPos;
in float aBone;
in float aRole;
in float aMat;
in vec3 aBary;
uniform mat4 uMVP;
out vec3 vWorldPos;
out float vMat;
out vec3 vBary;
void main() {
  vec3 wp = skinVertex(aPos, aBone, aRole);
  vWorldPos = wp;
  vMat = aMat;
  vBary = aBary;
  gl_Position = uMVP * vec4(wp, 1.0);
}
"#;

const FS_FACET: &str = r#"#version 330 core
in vec3 vWorldPos;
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
  // Material 7: Soft dark-cyan grounding projection disc (boosts visibility on bright wallpapers!)
  if (vMat > 6.5) {
    float r = length(vWorldPos.xz) / 0.74;
    float disc = exp(-r * r * 2.8);
    float ring = smoothstep(0.68, 0.90, r) * (1.0 - smoothstep(0.90, 1.02, r));
    vec3 col = mix(vec3(0.02, 0.05, 0.09), vec3(0.24, 0.94, 1.0), ring * 0.85);
    outColor = vec4(col, clamp(disc * 0.34 + ring * 0.32, 0.0, 0.52));
    return;
  }

  vec3 V = normalize(uEyePos - vWorldPos);
  // Crisp hardware flat-facet normal via screen-space derivatives (zero CPU normal work!)
  vec3 N = normalize(cross(dFdx(vWorldPos), dFdy(vWorldPos)));
  if (dot(N, V) < 0.0) N = -N;

  float ndv = clamp(abs(dot(N, V)), 0.0, 1.0);
  float fresnel = pow(1.0 - ndv, 2.15);
  float fresnelTight = pow(1.0 - ndv, 3.8);

  vec3 Lkey  = normalize(vec3(-0.42, 0.84, 0.72));
  vec3 Lrim  = normalize(vec3( 0.88, 0.24, 0.34));
  vec3 Lwarm = normalize(vec3(-0.68,-0.28, 0.52));
  vec3 Ltop  = normalize(vec3( 0.12, 0.96,-0.25));

  float diffKey  = max(dot(N, Lkey), 0.0);
  float diffRim  = max(dot(N, Lrim), 0.0);
  float diffWarm = max(dot(N, Lwarm), 0.0);

  float microGrain = 0.93 + 0.07 * sin(dot(vWorldPos.xy * 52.0, vec2(0.7, 1.3)) + N.x * 9.0);
  float scan = 0.95 + 0.05 * sin(vWorldPos.y * 105.0 - uTime * (3.6 + uBusy * 3.8 + uGlitch * 14.0));
  float wave = 0.5 + 0.5 * sin(vWorldPos.y * 5.2 - uTime * (2.2 + uBusy * 3.2));
  float energyBoost = (0.18 + uBusy * 0.26 + uPulse * 0.48 + uHappy * 0.28) * pow(wave, 2.8);

  float minB = min(vBary.x, min(vBary.y, vBary.z));
  float edgeBevel = 1.0 - smoothstep(0.0, 0.088, minB);

  vec3 baseCyan = mix(vec3(0.24, 0.95, 1.0), vec3(0.58, 0.52, 1.0), uNight * 0.44);
  baseCyan = mix(baseCyan, vec3(1.0, 0.80, 0.36), uHappy * 0.32 + uWarmth * 0.22);
  vec3 holoCyan = mix(baseCyan, vec3(1.0, 0.38, 0.32), max(uAlert * 0.80, uGlitch * 0.65));

  // Mat 6: Emerald-Mint Crystal (Tail Finial, Radar, Drone, Build Pass)
  if (vMat > 5.5) {
    vec3 emBase = vec3(0.18, 0.98, 0.72) * (0.42 + 0.56 * diffKey);
    float sp = ggxSpec(N, V, Lkey, 0.13) * 0.75;
    vec3 col = emBase + vec3(0.88, 1.0, 0.96) * sp + vec3(0.28, 1.0, 0.78) * (fresnel * 0.80 + edgeBevel * 0.40);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.28 : clamp(0.56 + fresnel * 0.28, 0.48, 0.86));
    return;
  }
  // Mat 5: Ethereal Violet-Magenta Neural Crystal (Thinking, Cube, Synth)
  if (vMat > 4.5) {
    vec3 vBase = vec3(0.66, 0.38, 1.0) * (0.40 + 0.58 * diffKey);
    float sp = ggxSpec(N, V, Lkey, 0.14) * 0.72;
    vec3 col = vBase + vec3(0.96, 0.88, 1.0) * sp + vec3(0.90, 0.48, 1.0) * (fresnel * 0.82 + edgeBevel * 0.38);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.28 : clamp(0.58 + fresnel * 0.28, 0.50, 0.88));
    return;
  }
  // Mat 4: Translucent Amber-Gold Crystal (Crown Tip Gems, Cheese, Coffee, Gears)
  if (vMat > 3.5) {
    vec3 gBase = vec3(1.0, 0.76, 0.20) * (0.45 + 0.55 * diffKey + 0.20 * diffWarm);
    float sp = ggxSpec(N, V, Lkey, 0.12) * 0.82;
    vec3 col = gBase + vec3(1.0, 0.98, 0.86) * sp + vec3(1.0, 0.85, 0.38) * (fresnel * 0.78 + edgeBevel * 0.42);
    col *= scan;
    outColor = vec4(col, (uBackPass > 0.5) ? 0.30 : clamp(0.66 + fresnel * 0.26, 0.58, 0.94));
    return;
  }
  // Mat 3: Luminous Crystal Eyes + Chest Core Emblem (ultra-crisp with white catchlight!)
  if (vMat > 2.5) {
    vec3 eyeCore = mix(uEyeMood, vec3(1.0, 0.42, 0.35), uAlert * 0.82);
    float coreHot = pow(ndv, 1.25);
    vec3 col = mix(eyeCore * 0.95, vec3(1.0, 1.0, 1.0), coreHot * 0.84);
    float spec = ggxSpec(N, V, Lkey, 0.07) * 0.80;
    col += vec3(1.0) * spec + eyeCore * (0.48 + uBusy * 0.30 + uPulse * 0.45 + uHappy * 0.40);
    outColor = vec4(col, (uBackPass > 0.5) ? 0.42 : 0.98);
    return;
  }
  // Mat 2: Radiant Anodized Crimson 3-Point Crown & Ruby Nose Gem
  if (vMat > 1.5) {
    vec3 crownRed = mix(vec3(0.98, 0.26, 0.22), vec3(1.0, 0.56, 0.22), uWarmth * 0.42 + uHappy * 0.30);
    vec3 crownRim = vec3(1.0, 0.66, 0.48);
    vec3 base = crownRed * (0.38 + 0.58 * diffKey + 0.24 * diffWarm) * microGrain;
    float specSharp = ggxSpec(N, V, Lkey, 0.12) * 0.76;
    float specTop   = ggxSpec(N, V, Ltop, 0.18) * 0.46;
    vec3 col = base
      + vec3(1.0, 0.92, 0.86) * (specSharp + specTop)
      + crownRim * (fresnel * 0.78 + edgeBevel * 0.36)
      + holoCyan * (diffRim * 0.14 + energyBoost * 0.20);
    col *= scan;
    outColor = (uBackPass > 0.5)
      ? vec4(col * 0.60 + crownRed * 0.22, 0.34)
      : vec4(col, clamp(0.68 + fresnel * 0.22 + specSharp * 0.14, 0.62, 0.92));
    return;
  }

  // Mat 0 & 1: High-Visibility Translucent Sculpted Volcanic Obsidian Glass
  float innerGlow = (vMat > 0.5) ? 1.0 : 0.0;
  vec3 obsidianDeep = mix(vec3(0.025, 0.032, 0.048), vec3(0.06, 0.14, 0.20), innerGlow);
  vec3 obsidianMid  = mix(vec3(0.095, 0.115, 0.148), vec3(0.14, 0.32, 0.42), innerGlow);
  vec3 base = mix(obsidianDeep, obsidianMid, diffKey * 0.85 + 0.15) * microGrain;

  float specClearKey = ggxSpec(N, V, Lkey, 0.09) * 0.92;
  float specBroadKey = ggxSpec(N, V, Lkey, 0.32) * 0.34;
  float specClearTop = ggxSpec(N, V, Ltop, 0.12) * 0.62;
  float specRimCyan  = ggxSpec(N, V, Lrim, 0.20) * 0.48;
  float specWarm     = ggxSpec(N, V, Lwarm, 0.28) * (0.20 + uWarmth * 0.32);

  vec3 R = reflect(-V, N);
  float envBand = smoothstep(-0.15, 0.85, R.y);
  vec3 envRefl = mix(vec3(0.018, 0.030, 0.048), vec3(0.32, 0.38, 0.46), envBand) * (0.24 + 0.58 * fresnel);

  vec3 col = base
    + envRefl
    + vec3(0.95, 0.98, 1.0) * (specClearKey + specBroadKey + specClearTop)
    + holoCyan * (specRimCyan + diffRim * 0.14 + fresnel * 0.48 + fresnelTight * 0.44 + innerGlow * 0.22)
    + vec3(1.0, 0.44, 0.30) * (specWarm + diffWarm * (0.06 + uWarmth * 0.14))
    + holoCyan * (edgeBevel * (0.18 + uBusy * 0.14 + uPulse * 0.26 + uHappy * 0.18) + energyBoost * 0.34);

  col *= scan;
  if (uBackPass > 0.5) {
    outColor = vec4(col * 0.46 + holoCyan * (0.05 + fresnel * 0.16), 0.32);
  } else {
    float alpha = clamp(0.64 + fresnel * 0.20 + clamp(specClearKey, 0.0, 0.16), 0.60, 0.86);
    outColor = vec4(col, alpha);
  }
}
"#;

const VS_LINE_BODY: &str = r#"
in vec3 aPos;
in float aBone;
in float aRole;
in float aMat;
in float aPhase;
uniform mat4 uMVP;
uniform vec3 uEyePos;
out float vMat;
out float vPhase;
out float vDepth;
out vec3 vWorldPos;
void main() {
  vec3 wp = skinVertex(aPos, aBone, aRole);
  vMat = aMat;
  vPhase = aPhase;
  vWorldPos = wp;
  vDepth = clamp((distance(uEyePos, wp) - 1.5) / 2.2, 0.0, 1.0);
  gl_Position = uMVP * vec4(wp, 1.0);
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
  float shimmer = 0.74 + 0.26 * pow(wave, 2.0) + uPulse * 0.45 + uHappy * 0.24;
  vec3 baseCyan = mix(vec3(0.32, 0.96, 1.0), vec3(0.62, 0.54, 1.0), uNight * 0.40);
  vec3 cyan = mix(baseCyan, vec3(1.0, 0.42, 0.34), uAlert * 0.78);
  vec3 col;
  if (vMat > 5.5) col = vec3(0.28, 1.0, 0.76);
  else if (vMat > 4.5) col = vec3(0.88, 0.48, 1.0);
  else if (vMat > 3.5) col = vec3(1.0, 0.84, 0.32);
  else if (vMat > 1.5 && vMat < 2.5) col = mix(vec3(1.0, 0.46, 0.36), vec3(1.0, 0.82, 0.62), shimmer * 0.48);
  else {
    col = mix(vec3(0.28, 0.82, 0.90), cyan, shimmer * 0.76);
    col = mix(col, vec3(1.0, 0.78, 0.38), uWarmth * 0.22 + uHappy * 0.22);
  }
  float depthFade = mix(1.0, 0.42, vDepth);
  float alpha = clamp((0.36 + uBusy * 0.16 + uPulse * 0.26 + uHappy * 0.12) * shimmer * depthFade * uAlphaScale, 0.08, 0.92);
  outColor = vec4(col * (1.05 + uPulse * 0.4), alpha);
}
"#;

const VS_POINT_BODY: &str = r#"
in vec3 aPos;
in float aBone;
in float aRole;
in float aMat;
in float aGlow;
in float aSize;
uniform mat4 uMVP;
uniform vec3 uEyePos;
uniform float uCanvasScale;
uniform float uBusy;
uniform float uPulse;
out float vMat;
out float vGlow;
out float vDepth;
out float vTwinkle;
void main() {
  vec3 wp = skinVertex(aPos, aBone, aRole);
  vMat = aMat;
  vGlow = aGlow;
  float dist = distance(uEyePos, wp);
  vDepth = clamp((dist - 1.5) / 2.2, 0.0, 1.0);
  float wave = 0.5 + 0.5 * sin(wp.y * 6.4 + wp.x * 4.2 + wp.z * 3.5 - uTime * (2.8 + uBusy * 4.2));
  vTwinkle = 0.72 + 0.28 * pow(wave, 2.2) + uPulse * 0.55;
  gl_Position = uMVP * vec4(wp, 1.0);
  float basePx = aSize * uCanvasScale * (2.6 / max(dist, 1.1));
  gl_PointSize = clamp(basePx * (0.90 + 0.24 * vTwinkle), 2.2, 72.0);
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
  float core = exp(-r2 * 10.0);
  float halo = exp(-r2 * 2.5) * 0.64;
  float intensity = (core + halo) * vGlow * vTwinkle;

  vec3 cyan = mix(vec3(0.36, 0.96, 1.0), vec3(1.0, 0.44, 0.36), uAlert * 0.78);
  vec3 baseCol;
  if (vMat > 5.5) baseCol = vec3(0.30, 1.0, 0.78);
  else if (vMat > 4.5) baseCol = vec3(0.88, 0.50, 1.0);
  else if (vMat > 3.5) baseCol = vec3(1.0, 0.85, 0.36);
  else if (vMat > 2.5) baseCol = mix(uEyeMood, vec3(1.0, 0.44, 0.36), uAlert * 0.78);
  else if (vMat > 1.5) baseCol = vec3(1.0, 0.52, 0.40);
  else baseCol = cyan;

  vec3 col = mix(baseCol, vec3(0.98, 1.0, 1.0), core * 0.76);
  float depthFade = mix(1.0, 0.36, vDepth);
  float alpha = clamp(intensity * (0.56 + uBusy * 0.18) * depthFade * uAlphaScale, 0.0, 0.98);
  outColor = vec4(col * alpha, alpha);
}
"#;

// Ultra-lightweight 2D HUD Shader (for glass chat/job popover + crisp pixel-vector font)
const VS_HUD: &str = r#"#version 330 core
in vec2 aPos;
in vec4 aCol;
uniform vec2 uScreen;
out vec4 vCol;
void main() {
  vec2 ndc = vec2((aPos.x / uScreen.x) * 2.0 - 1.0, 1.0 - (aPos.y / uScreen.y) * 2.0);
  vCol = aCol;
  gl_Position = vec4(ndc, 0.0, 1.0);
}
"#;

const FS_HUD: &str = r#"#version 330 core
in vec4 vCol;
out vec4 outColor;
void main() {
  outColor = vCol;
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

fn setup_facet_vao(gl: &GlFns, prog: u32, vao: u32, vbo: u32) {
    unsafe {
        (gl.bind_vertex_array)(vao);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
        let stride = 9 * 4; // pos3, bone1, role1, mat1, bary3
        let ap = aloc(gl, prog, "aPos");
        let ab = aloc(gl, prog, "aBone");
        let ar = aloc(gl, prog, "aRole");
        let am = aloc(gl, prog, "aMat");
        let ay = aloc(gl, prog, "aBary");
        (gl.enable_vertex_attrib_array)(ap);
        (gl.vertex_attrib_pointer)(ap, 3, GL_FLOAT, GL_FALSE, stride, ptr::null());
        (gl.enable_vertex_attrib_array)(ab);
        (gl.vertex_attrib_pointer)(ab, 1, GL_FLOAT, GL_FALSE, stride, 12 as *const c_void);
        (gl.enable_vertex_attrib_array)(ar);
        (gl.vertex_attrib_pointer)(ar, 1, GL_FLOAT, GL_FALSE, stride, 16 as *const c_void);
        (gl.enable_vertex_attrib_array)(am);
        (gl.vertex_attrib_pointer)(am, 1, GL_FLOAT, GL_FALSE, stride, 20 as *const c_void);
        (gl.enable_vertex_attrib_array)(ay);
        (gl.vertex_attrib_pointer)(ay, 3, GL_FLOAT, GL_FALSE, stride, 24 as *const c_void);
    }
}

fn setup_line_vao(gl: &GlFns, prog: u32, vao: u32, vbo: u32) {
    unsafe {
        (gl.bind_vertex_array)(vao);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
        let stride = 7 * 4; // pos3, bone1, role1, mat1, phase1
        let ap = aloc(gl, prog, "aPos");
        let ab = aloc(gl, prog, "aBone");
        let ar = aloc(gl, prog, "aRole");
        let am = aloc(gl, prog, "aMat");
        let ah = aloc(gl, prog, "aPhase");
        (gl.enable_vertex_attrib_array)(ap);
        (gl.vertex_attrib_pointer)(ap, 3, GL_FLOAT, GL_FALSE, stride, ptr::null());
        (gl.enable_vertex_attrib_array)(ab);
        (gl.vertex_attrib_pointer)(ab, 1, GL_FLOAT, GL_FALSE, stride, 12 as *const c_void);
        (gl.enable_vertex_attrib_array)(ar);
        (gl.vertex_attrib_pointer)(ar, 1, GL_FLOAT, GL_FALSE, stride, 16 as *const c_void);
        (gl.enable_vertex_attrib_array)(am);
        (gl.vertex_attrib_pointer)(am, 1, GL_FLOAT, GL_FALSE, stride, 20 as *const c_void);
        (gl.enable_vertex_attrib_array)(ah);
        (gl.vertex_attrib_pointer)(ah, 1, GL_FLOAT, GL_FALSE, stride, 24 as *const c_void);
    }
}

fn setup_point_vao(gl: &GlFns, prog: u32, vao: u32, vbo: u32) {
    unsafe {
        (gl.bind_vertex_array)(vao);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
        let stride = 8 * 4; // pos3, bone1, role1, mat1, glow1, size1
        let ap = aloc(gl, prog, "aPos");
        let ab = aloc(gl, prog, "aBone");
        let ar = aloc(gl, prog, "aRole");
        let am = aloc(gl, prog, "aMat");
        let ag = aloc(gl, prog, "aGlow");
        let az = aloc(gl, prog, "aSize");
        (gl.enable_vertex_attrib_array)(ap);
        (gl.vertex_attrib_pointer)(ap, 3, GL_FLOAT, GL_FALSE, stride, ptr::null());
        (gl.enable_vertex_attrib_array)(ab);
        (gl.vertex_attrib_pointer)(ab, 1, GL_FLOAT, GL_FALSE, stride, 12 as *const c_void);
        (gl.enable_vertex_attrib_array)(ar);
        (gl.vertex_attrib_pointer)(ar, 1, GL_FLOAT, GL_FALSE, stride, 16 as *const c_void);
        (gl.enable_vertex_attrib_array)(am);
        (gl.vertex_attrib_pointer)(am, 1, GL_FLOAT, GL_FALSE, stride, 20 as *const c_void);
        (gl.enable_vertex_attrib_array)(ag);
        (gl.vertex_attrib_pointer)(ag, 1, GL_FLOAT, GL_FALSE, stride, 24 as *const c_void);
        (gl.enable_vertex_attrib_array)(az);
        (gl.vertex_attrib_pointer)(az, 1, GL_FLOAT, GL_FALSE, stride, 28 as *const c_void);
    }
}

pub struct GlRenderer {
    gl: GlFns,
    prog_facet: u32,
    prog_line: u32,
    prog_point: u32,
    prog_hud: u32,
    // Static GPU-resident mouse mesh VAOs (uploaded ONCE at startup -> 0 bytes/frame!)
    stat_tri_vao: u32,
    stat_line_vao: u32,
    stat_pt_vao: u32,
    // Grounding halo disc VAO (uploaded ONCE at startup!)
    disc_vao: u32,
    disc_verts: c_int,
    // Tiny dynamic VAOs ONLY for active props/rings/whiskers/particles & 2D HUD
    dyn_tri_vao: u32,
    dyn_tri_vbo: u32,
    dyn_line_vao: u32,
    dyn_line_vbo: u32,
    dyn_pt_vao: u32,
    dyn_pt_vbo: u32,
    hud_vao: u32,
    hud_vbo: u32,
    // Uniforms
    uf_mvp: c_int, uf_eye: c_int, uf_time: c_int, uf_busy: c_int, uf_alert: c_int,
    uf_pulse: c_int, uf_back: c_int, uf_warmth: c_int, uf_night: c_int, uf_happy: c_int,
    uf_glitch: c_int, uf_eyemood: c_int, uf_bones: c_int, uf_skin: c_int, uf_emorph: c_int, uf_mmorph: c_int,
    ul_mvp: c_int, ul_eye: c_int, ul_time: c_int, ul_busy: c_int, ul_alert: c_int,
    ul_pulse: c_int, ul_warmth: c_int, ul_night: c_int, ul_happy: c_int, ul_alpha: c_int,
    ul_bones: c_int, ul_skin: c_int, ul_emorph: c_int, ul_mmorph: c_int, ul_glitch: c_int,
    up_mvp: c_int, up_eye: c_int, up_scale: c_int, up_time: c_int, up_busy: c_int,
    up_alert: c_int, up_pulse: c_int, up_alpha: c_int, up_eyemood: c_int,
    up_bones: c_int, up_skin: c_int, up_emorph: c_int, up_mmorph: c_int, up_glitch: c_int,
    uh_screen: c_int,
    // Pre-allocated tiny dynamic scratch buffers
    prop_raw_tris: Vec<f32>,
    prop_raw_lines: Vec<f32>,
    dyn_tri_gpu: Vec<f32>,
    dyn_line_gpu: Vec<f32>,
    dyn_pt_gpu: Vec<f32>,
    eye_center_l: [f32; 3],
    eye_center_r: [f32; 3],
}

impl GlRenderer {
    pub fn new(sdl: &Sdl3) -> Result<Self, String> {
        let gl = GlFns::load(sdl)?;
        let vs_facet = format!("#version 330 core\n{SKIN_GLSL}\n{VS_FACET_BODY}");
        let vs_line = format!("#version 330 core\n{SKIN_GLSL}\n{VS_LINE_BODY}");
        let vs_point = format!("#version 330 core\n{SKIN_GLSL}\n{VS_POINT_BODY}");

        // Precompute static eye centers once
        let (mut el, mut elc) = ([0.0_f32; 3], 0.0_f32);
        let (mut er, mut erc) = ([0.0_f32; 3], 0.0_f32);
        for v in &VERTICES {
            if v.role == 1 {
                el[0] += v.pos[0]; el[1] += v.pos[1]; el[2] += v.pos[2]; elc += 1.0;
            } else if v.role == 2 {
                er[0] += v.pos[0]; er[1] += v.pos[1]; er[2] += v.pos[2]; erc += 1.0;
            }
        }
        let eye_center_l = [el[0] / elc.max(1.0), el[1] / elc.max(1.0), el[2] / elc.max(1.0)];
        let eye_center_r = [er[0] / erc.max(1.0), er[1] / erc.max(1.0), er[2] / erc.max(1.0)];

        unsafe {
            let prog_facet = create_program(&gl, &vs_facet, FS_FACET)?;
            let prog_line = create_program(&gl, &vs_line, FS_LINE)?;
            let prog_point = create_program(&gl, &vs_point, FS_POINT)?;
            let prog_hud = create_program(&gl, VS_HUD, FS_HUD)?;

            // 1. Pack & upload STATIC sculpted mouse triangles ONCE!
            let mut stat_tris = Vec::with_capacity(T_COUNT * 3 * 9);
            for tri in &TRIANGLES {
                let mat = tri[3] as f32;
                let bary = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                for k in 0..3 {
                    let v = VERTICES[tri[k] as usize];
                    stat_tris.extend_from_slice(&[
                        v.pos[0], v.pos[1], v.pos[2], v.bone as f32, v.role as f32, mat,
                        bary[k][0], bary[k][1], bary[k][2],
                    ]);
                }
            }
            let (mut stat_tri_vao, mut stat_tri_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut stat_tri_vao);
            (gl.gen_buffers)(1, &mut stat_tri_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, stat_tri_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (stat_tris.len() * 4) as isize, stat_tris.as_ptr() as *const c_void, GL_STATIC_DRAW);
            setup_facet_vao(&gl, prog_facet, stat_tri_vao, stat_tri_vbo);

            // 2. Pack & upload STATIC sculpted mouse edges ONCE!
            let mut stat_lines = Vec::with_capacity(E_COUNT * 2 * 7);
            for (ei, edge) in EDGES.iter().enumerate() {
                let va = VERTICES[edge[0] as usize];
                let vb = VERTICES[edge[1] as usize];
                let mat = edge[2] as f32;
                let ph = (ei % 17) as f32 * 0.37;
                stat_lines.extend_from_slice(&[
                    va.pos[0], va.pos[1], va.pos[2], va.bone as f32, va.role as f32, mat, ph,
                    vb.pos[0], vb.pos[1], vb.pos[2], vb.bone as f32, vb.role as f32, mat, ph + 0.4,
                ]);
            }
            let (mut stat_line_vao, mut stat_line_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut stat_line_vao);
            (gl.gen_buffers)(1, &mut stat_line_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, stat_line_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (stat_lines.len() * 4) as isize, stat_lines.as_ptr() as *const c_void, GL_STATIC_DRAW);
            setup_line_vao(&gl, prog_line, stat_line_vao, stat_line_vbo);

            // 3. Pack & upload STATIC sculpted mouse connection vertices ONCE!
            let mut stat_pts = Vec::with_capacity(V_COUNT * 8);
            for v in &VERTICES {
                let base_sz = if v.mat == 3 { 7.6 } else if v.mat == 4 { 7.4 } else if v.mat == 2 { 6.8 } else { 6.2 };
                let sz = base_sz * (0.72 + v.glow * 0.28);
                stat_pts.extend_from_slice(&[
                    v.pos[0], v.pos[1], v.pos[2], v.bone as f32, v.role as f32, v.mat as f32,
                    v.glow * if v.mat >= 3 { 1.32 } else { 0.92 }, sz,
                ]);
            }
            let (mut stat_pt_vao, mut stat_pt_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut stat_pt_vao);
            (gl.gen_buffers)(1, &mut stat_pt_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, stat_pt_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (stat_pts.len() * 4) as isize, stat_pts.as_ptr() as *const c_void, GL_STATIC_DRAW);
            setup_point_vao(&gl, prog_point, stat_pt_vao, stat_pt_vbo);

            // 4. Static grounding contrast halo disc (uploaded ONCE!)
            let segs = 28;
            let mut disc = Vec::with_capacity(segs * 3 * 9);
            let r_disc = 0.74_f32;
            let y_disc = -0.80_f32;
            for i in 0..segs {
                let a0 = (i as f32 / segs as f32) * PI * 2.0;
                let a1 = ((i + 1) as f32 / segs as f32) * PI * 2.0;
                disc.extend_from_slice(&[
                    0.0, y_disc, 0.0, 0.0, 0.0, 7.0, 1.0, 0.0, 0.0,
                    a0.cos() * r_disc, y_disc, a0.sin() * r_disc, 0.0, 0.0, 7.0, 0.0, 1.0, 0.0,
                    a1.cos() * r_disc, y_disc, a1.sin() * r_disc, 0.0, 0.0, 7.0, 0.0, 0.0, 1.0,
                ]);
            }
            let (mut disc_vao, mut disc_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut disc_vao);
            (gl.gen_buffers)(1, &mut disc_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, disc_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (disc.len() * 4) as isize, disc.as_ptr() as *const c_void, GL_STATIC_DRAW);
            setup_facet_vao(&gl, prog_facet, disc_vao, disc_vbo);

            // 5. Tiny dynamic buffers ONLY for active props/rings/whiskers/particles
            let (mut dyn_tri_vao, mut dyn_tri_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut dyn_tri_vao);
            (gl.gen_buffers)(1, &mut dyn_tri_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, dyn_tri_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (MAX_PROP_TRIS * 3 * 9 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            setup_facet_vao(&gl, prog_facet, dyn_tri_vao, dyn_tri_vbo);

            let (mut dyn_line_vao, mut dyn_line_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut dyn_line_vao);
            (gl.gen_buffers)(1, &mut dyn_line_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, dyn_line_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (MAX_EXTRA_LINES * 2 * 7 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            setup_line_vao(&gl, prog_line, dyn_line_vao, dyn_line_vbo);

            let (mut dyn_pt_vao, mut dyn_pt_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut dyn_pt_vao);
            (gl.gen_buffers)(1, &mut dyn_pt_vbo);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, dyn_pt_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, ((2 + AMBIENT_MOTES + MAX_PARTICLES) * 8 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            setup_point_vao(&gl, prog_point, dyn_pt_vao, dyn_pt_vbo);

            // 6. 2D HUD VAO/VBO (pos2 + rgba4 = 6 floats/vert)
            let (mut hud_vao, mut hud_vbo) = (0u32, 0u32);
            (gl.gen_vertex_arrays)(1, &mut hud_vao);
            (gl.gen_buffers)(1, &mut hud_vbo);
            (gl.bind_vertex_array)(hud_vao);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, hud_vbo);
            (gl.buffer_data)(GL_ARRAY_BUFFER, (MAX_HUD_VERTS * 6 * 4) as isize, ptr::null(), GL_DYNAMIC_DRAW);
            let h_pos = aloc(&gl, prog_hud, "aPos");
            let h_col = aloc(&gl, prog_hud, "aCol");
            (gl.enable_vertex_attrib_array)(h_pos);
            (gl.vertex_attrib_pointer)(h_pos, 2, GL_FLOAT, GL_FALSE, 24, ptr::null());
            (gl.enable_vertex_attrib_array)(h_col);
            (gl.vertex_attrib_pointer)(h_col, 4, GL_FLOAT, GL_FALSE, 24, 8 as *const c_void);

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
                uf_bones: uloc(&gl, prog_facet, "uBones[0]"),
                uf_skin: uloc(&gl, prog_facet, "uUseSkin"),
                uf_emorph: uloc(&gl, prog_facet, "uEyeMorph"),
                uf_mmorph: uloc(&gl, prog_facet, "uMiscMorph"),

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
                ul_bones: uloc(&gl, prog_line, "uBones[0]"),
                ul_skin: uloc(&gl, prog_line, "uUseSkin"),
                ul_emorph: uloc(&gl, prog_line, "uEyeMorph"),
                ul_mmorph: uloc(&gl, prog_line, "uMiscMorph"),
                ul_glitch: uloc(&gl, prog_line, "uGlitch"),

                up_mvp: uloc(&gl, prog_point, "uMVP"),
                up_eye: uloc(&gl, prog_point, "uEyePos"),
                up_scale: uloc(&gl, prog_point, "uCanvasScale"),
                up_time: uloc(&gl, prog_point, "uTime"),
                up_busy: uloc(&gl, prog_point, "uBusy"),
                up_alert: uloc(&gl, prog_point, "uAlert"),
                up_pulse: uloc(&gl, prog_point, "uPulse"),
                up_alpha: uloc(&gl, prog_point, "uAlphaScale"),
                up_eyemood: uloc(&gl, prog_point, "uEyeMood"),
                up_bones: uloc(&gl, prog_point, "uBones[0]"),
                up_skin: uloc(&gl, prog_point, "uUseSkin"),
                up_emorph: uloc(&gl, prog_point, "uEyeMorph"),
                up_mmorph: uloc(&gl, prog_point, "uMiscMorph"),
                up_glitch: uloc(&gl, prog_point, "uGlitch"),

                uh_screen: uloc(&gl, prog_hud, "uScreen"),

                gl,
                prog_facet,
                prog_line,
                prog_point,
                prog_hud,
                stat_tri_vao,
                stat_line_vao,
                stat_pt_vao,
                disc_vao,
                disc_verts: (segs * 3) as c_int,
                dyn_tri_vao,
                dyn_tri_vbo,
                dyn_line_vao,
                dyn_line_vbo,
                dyn_pt_vao,
                dyn_pt_vbo,
                hud_vao,
                hud_vbo,
                prop_raw_tris: Vec::with_capacity(MAX_PROP_TRIS * 3 * 10),
                prop_raw_lines: Vec::with_capacity(MAX_EXTRA_LINES * 2 * 5),
                dyn_tri_gpu: Vec::with_capacity(MAX_PROP_TRIS * 3 * 9),
                dyn_line_gpu: Vec::with_capacity(MAX_EXTRA_LINES * 2 * 7),
                dyn_pt_gpu: Vec::with_capacity((2 + AMBIENT_MOTES + MAX_PARTICLES) * 8),
                eye_center_l,
                eye_center_r,
            })
        }
    }

    /// Render the GPU-skinned 3D mouse + active props/particles inside viewport `(vx, vy, vw, vh)`
    /// and then optionally draw the crisp 2D holographic HUD overlay across `(full_w, full_h)`.
    pub fn render(
        &mut self,
        full_w: i32,
        full_h: i32,
        mouse_vp: [i32; 4], // [x, y, w, h] in GL bottom-left pixels
        t: f32,
        mode: WorkMode,
        brain: &CharacterBrain,
        hud_verts: &[f32],
    ) {
        if full_w < 2 || full_h < 2 {
            return;
        }
        let pose = &brain.pose;
        let bones = compute_bone_matrices(pose);

        let busy_val = if mode.is_task_active() { 1.0 } else { 0.0 };
        let alert_val = if matches!(mode, WorkMode::Alert | WorkMode::Error) { 1.0 } else { 0.0 };

        // Transform ONLY 3 snout vertices on CPU for live-anchored glowing whiskers!
        let nose_pos = m4_transform_pt(&bones[1], [VERTICES[83].pos[0], VERTICES[83].pos[1] + pose.sniff * 0.022, VERTICES[83].pos[2] + pose.sniff * 0.014]);
        let cheek_r = m4_transform_pt(&bones[1], [VERTICES[76].pos[0], VERTICES[76].pos[1] + pose.sniff * 0.009, VERTICES[76].pos[2]]);
        let cheek_l = m4_transform_pt(&bones[1], [VERTICES[80].pos[0], VERTICES[80].pos[1] + pose.sniff * 0.009, VERTICES[80].pos[2]]);

        self.prop_raw_tris.clear();
        self.prop_raw_lines.clear();
        let mut sink = GeometrySink {
            tri_buf: &mut self.prop_raw_tris,
            tri_count: 0,
            max_tris: MAX_PROP_TRIS,
            line_buf: &mut self.prop_raw_lines,
            line_count: 0,
            max_lines: MAX_EXTRA_LINES,
        };
        build_scene_extras(&mut sink, [nose_pos, cheek_r, cheek_l], pose, t, busy_val, brain.pulse);
        let dyn_tri_count = sink.tri_count as c_int;
        let dyn_line_count = sink.line_count as c_int;

        // Compact dynamic props into GPU layout (no normals needed — hardware dFdx/dFdy!)
        self.dyn_tri_gpu.clear();
        for v in self.prop_raw_tris.chunks_exact(10) {
            self.dyn_tri_gpu.extend_from_slice(&[v[0], v[1], v[2], 0.0, 0.0, v[6], v[7], v[8], v[9]]);
        }
        self.dyn_line_gpu.clear();
        for v in self.prop_raw_lines.chunks_exact(5) {
            self.dyn_line_gpu.extend_from_slice(&[v[0], v[1], v[2], 0.0, 0.0, v[3], v[4]]);
        }

        // Dynamic points: ONLY 2 eye blooms + 12 ambient motes + active particles!
        self.dyn_pt_gpu.clear();
        let mut dyn_pt_count = 0usize;
        let el_w = m4_transform_pt(&bones[1], self.eye_center_l);
        let er_w = m4_transform_pt(&bones[1], self.eye_center_r);
        let eye_bloom = 30.0 * (0.65 + 0.35 * pose.eye_open_l.max(pose.eye_open_r));
        self.dyn_pt_gpu.extend_from_slice(&[
            el_w[0], el_w[1], el_w[2], 0.0, 0.0, 3.0, 1.42 * pose.eye_open_l.clamp(0.25, 1.3), eye_bloom,
            er_w[0], er_w[1], er_w[2], 0.0, 0.0, 3.0, 1.42 * pose.eye_open_r.clamp(0.25, 1.3), eye_bloom,
        ]);
        dyn_pt_count += 2;

        for i in 0..AMBIENT_MOTES {
            let ang = (i as f32 / AMBIENT_MOTES as f32) * PI * 2.0 + i as f32 * 1.618 + t * 0.35;
            let rad = 0.28 + ((i * 37) % 100) as f32 / 100.0 * 0.44;
            let speed = 0.13 + (i % 5) as f32 * 0.032;
            let prog = ((i as f32 / AMBIENT_MOTES as f32) + t * speed * (1.0 + busy_val * 0.85)) % 1.0;
            let r = rad * (1.0 - prog * 0.22);
            let fade = (prog * PI).sin();
            let mat: f32 = if pose.happy_glow > 0.45 { 4.0 } else if i % 6 == 0 { 2.0 } else if i % 5 == 0 { 5.0 } else { 0.0 };
            let sz = 5.6 * (0.72 + (i % 3) as f32 * 0.34);
            self.dyn_pt_gpu.extend_from_slice(&[ang.cos() * r, -0.78 + prog * 1.75, ang.sin() * r, 0.0, 0.0, mat, fade * 0.96, sz]);
            dyn_pt_count += 1;
        }
        for pt in &brain.particles {
            if !pt.active {
                continue;
            }
            let u = (pt.life / pt.max_life).clamp(0.0, 1.0);
            let fade = (u * PI).sin();
            self.dyn_pt_gpu.extend_from_slice(&[
                pt.pos[0], pt.pos[1], pt.pos[2], 0.0, 0.0, pt.mat as f32, fade * 1.40, pt.size * (0.7 + 0.4 * fade),
            ]);
            dyn_pt_count += 1;
        }

        // Tighter hero framing for superior visibility!
        let [mvx, mvy, mvw, mvh] = mouse_vp;
        let eye_pos = [0.0_f32, 0.14, 2.58];
        let proj = mat4_perspective(0.73, (mvw.max(1) as f32) / (mvh.max(1) as f32), 0.2, 20.0);
        let view = mat4_look_at(eye_pos, [0.0, 0.08, 0.0], [0.0, 1.0, 0.0]);
        let mvp = mat4_mul(&proj, &view);

        let gl = &self.gl;
        unsafe {
            (gl.viewport)(0, 0, full_w, full_h);
            (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

            // Upload ONLY tiny dynamic props/lines/particles (0 bytes uploaded for the 319-vert mouse!)
            if !self.dyn_tri_gpu.is_empty() {
                (gl.bind_buffer)(GL_ARRAY_BUFFER, self.dyn_tri_vbo);
                (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.dyn_tri_gpu.len() * 4) as isize, self.dyn_tri_gpu.as_ptr() as *const c_void);
            }
            if !self.dyn_line_gpu.is_empty() {
                (gl.bind_buffer)(GL_ARRAY_BUFFER, self.dyn_line_vbo);
                (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.dyn_line_gpu.len() * 4) as isize, self.dyn_line_gpu.as_ptr() as *const c_void);
            }
            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.dyn_pt_vbo);
            (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (self.dyn_pt_gpu.len() * 4) as isize, self.dyn_pt_gpu.as_ptr() as *const c_void);

            (gl.viewport)(mvx, mvy, mvw, mvh);
            (gl.enable)(GL_DEPTH_TEST);
            (gl.depth_func)(GL_LEQUAL);
            (gl.enable)(GL_BLEND);

            // ── PASS 0: Subtle Grounding Contrast Disc (makes mouse pop over white wallpapers!) ──
            (gl.use_program)(self.prog_facet);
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
            (gl.uniform_matrix4fv)(self.uf_bones, 15, GL_FALSE, bones.as_ptr() as *const f32);
            (gl.uniform4f)(self.uf_emorph, pose.eye_open_l, pose.eye_open_r, pose.eye_happy, pose.eye_focus);
            (gl.uniform4f)(self.uf_mmorph, pose.eye_gaze[0], pose.eye_gaze[1], pose.sniff, pose.breath);

            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            (gl.disable)(GL_CULL_FACE);
            (gl.depth_mask)(GL_FALSE);
            (gl.uniform1f)(self.uf_skin, 0.0);
            (gl.uniform1f)(self.uf_back, 0.0);
            (gl.bind_vertex_array)(self.disc_vao);
            (gl.draw_arrays)(GL_TRIANGLES, 0, self.disc_verts);

            // ── PASS 1: Translucent Back Faces (Static GPU-Skinned Mouse + Dynamic Props) ──
            (gl.enable)(GL_CULL_FACE);
            (gl.cull_face)(GL_FRONT);
            (gl.uniform1f)(self.uf_back, 1.0);
            (gl.uniform1f)(self.uf_skin, 1.0);
            (gl.bind_vertex_array)(self.stat_tri_vao);
            (gl.draw_arrays)(GL_TRIANGLES, 0, (T_COUNT * 3) as c_int);
            if dyn_tri_count > 0 {
                (gl.uniform1f)(self.uf_skin, 0.0);
                (gl.bind_vertex_array)(self.dyn_tri_vao);
                (gl.draw_arrays)(GL_TRIANGLES, 0, dyn_tri_count * 3);
            }

            // ── PASS 2: Internal Wireframe Linework ──
            (gl.use_program)(self.prog_line);
            (gl.uniform_matrix4fv)(self.ul_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.uniform3fv)(self.ul_eye, 1, eye_pos.as_ptr());
            (gl.uniform1f)(self.ul_time, t);
            (gl.uniform1f)(self.ul_busy, busy_val);
            (gl.uniform1f)(self.ul_alert, alert_val);
            (gl.uniform1f)(self.ul_pulse, brain.pulse);
            (gl.uniform1f)(self.ul_warmth, pose.warm_glow);
            (gl.uniform1f)(self.ul_night, pose.night_glow);
            (gl.uniform1f)(self.ul_happy, pose.happy_glow);
            (gl.uniform1f)(self.ul_glitch, pose.glitch);
            (gl.uniform_matrix4fv)(self.ul_bones, 15, GL_FALSE, bones.as_ptr() as *const f32);
            (gl.uniform4f)(self.ul_emorph, pose.eye_open_l, pose.eye_open_r, pose.eye_happy, pose.eye_focus);
            (gl.uniform4f)(self.ul_mmorph, pose.eye_gaze[0], pose.eye_gaze[1], pose.sniff, pose.breath);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE);
            (gl.uniform1f)(self.ul_alpha, 0.40);
            (gl.uniform1f)(self.ul_skin, 1.0);
            (gl.bind_vertex_array)(self.stat_line_vao);
            (gl.draw_arrays)(GL_LINES, 0, (E_COUNT * 2) as c_int);

            // ── PASS 3: Front Translucent Obsidian & Crystal Faces ──
            (gl.use_program)(self.prog_facet);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
            (gl.cull_face)(GL_BACK);
            (gl.depth_mask)(GL_TRUE);
            (gl.uniform1f)(self.uf_back, 0.0);
            (gl.uniform1f)(self.uf_skin, 1.0);
            (gl.bind_vertex_array)(self.stat_tri_vao);
            (gl.draw_arrays)(GL_TRIANGLES, 0, (T_COUNT * 3) as c_int);
            if dyn_tri_count > 0 {
                (gl.uniform1f)(self.uf_skin, 0.0);
                (gl.bind_vertex_array)(self.dyn_tri_vao);
                (gl.draw_arrays)(GL_TRIANGLES, 0, dyn_tri_count * 3);
            }

            // ── PASS 4: Front Glowing Wireframe (Mouse + Props + Rings + Whiskers) ──
            (gl.use_program)(self.prog_line);
            (gl.disable)(GL_CULL_FACE);
            (gl.depth_mask)(GL_FALSE);
            (gl.blend_func)(GL_SRC_ALPHA, GL_ONE);
            (gl.uniform1f)(self.ul_alpha, 0.90);
            (gl.uniform1f)(self.ul_skin, 1.0);
            (gl.bind_vertex_array)(self.stat_line_vao);
            (gl.draw_arrays)(GL_LINES, 0, (E_COUNT * 2) as c_int);
            if dyn_line_count > 0 {
                (gl.uniform1f)(self.ul_skin, 0.0);
                (gl.bind_vertex_array)(self.dyn_line_vao);
                (gl.draw_arrays)(GL_LINES, 0, dyn_line_count * 2);
            }

            // ── PASS 5: Glowing Vertices + Eye Halos + Motes + 3D Particles ──
            (gl.use_program)(self.prog_point);
            (gl.uniform_matrix4fv)(self.up_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.uniform3fv)(self.up_eye, 1, eye_pos.as_ptr());
            (gl.uniform1f)(self.up_scale, (mvw.min(mvh) as f32) / 140.0);
            (gl.uniform1f)(self.up_time, t);
            (gl.uniform1f)(self.up_busy, busy_val);
            (gl.uniform1f)(self.up_alert, alert_val);
            (gl.uniform1f)(self.up_pulse, brain.pulse);
            (gl.uniform1f)(self.up_glitch, pose.glitch);
            (gl.uniform3fv)(self.up_eyemood, 1, pose.eye_mood.as_ptr());
            (gl.uniform_matrix4fv)(self.up_bones, 15, GL_FALSE, bones.as_ptr() as *const f32);
            (gl.uniform4f)(self.up_emorph, pose.eye_open_l, pose.eye_open_r, pose.eye_happy, pose.eye_focus);
            (gl.uniform4f)(self.up_mmorph, pose.eye_gaze[0], pose.eye_gaze[1], pose.sniff, pose.breath);

            (gl.disable)(GL_DEPTH_TEST);
            (gl.blend_func)(GL_ONE, GL_ONE);
            (gl.uniform1f)(self.up_alpha, 0.30);
            (gl.uniform1f)(self.up_skin, 1.0);
            (gl.bind_vertex_array)(self.stat_pt_vao);
            (gl.draw_arrays)(GL_POINTS, 0, V_COUNT as c_int);

            (gl.enable)(GL_DEPTH_TEST);
            (gl.uniform1f)(self.up_alpha, 0.94);
            (gl.draw_arrays)(GL_POINTS, 0, V_COUNT as c_int);

            (gl.uniform1f)(self.up_skin, 0.0);
            (gl.bind_vertex_array)(self.dyn_pt_vao);
            (gl.draw_arrays)(GL_POINTS, 0, dyn_pt_count as c_int);

            // ── PASS 6: Crisp 2D Holographic Chat / Job HUD Overlay (if open) ──
            if !hud_verts.is_empty() {
                let count = (hud_verts.len() / 6).min(MAX_HUD_VERTS);
                (gl.viewport)(0, 0, full_w, full_h);
                (gl.disable)(GL_DEPTH_TEST);
                (gl.disable)(GL_CULL_FACE);
                (gl.blend_func)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
                (gl.use_program)(self.prog_hud);
                (gl.uniform2f)(self.uh_screen, full_w as f32, full_h as f32);
                (gl.bind_vertex_array)(self.hud_vao);
                (gl.bind_buffer)(GL_ARRAY_BUFFER, self.hud_vbo);
                (gl.buffer_sub_data)(GL_ARRAY_BUFFER, 0, (count * 6 * 4) as isize, hud_verts.as_ptr() as *const c_void);
                (gl.draw_arrays)(GL_TRIANGLES, 0, count as c_int);
            }

            (gl.depth_mask)(GL_TRUE);
            (gl.bind_vertex_array)(0);
        }
    }
}
