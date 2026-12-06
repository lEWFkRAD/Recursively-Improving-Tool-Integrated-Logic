(() => {
  var __toBinary = Uint8Array.fromBase64 || /* @__PURE__ */ (() => {
    var table = new Uint8Array(128);
    for (var i = 0; i < 64; i++) table[i < 26 ? i + 65 : i < 52 ? i + 71 : i < 62 ? i - 4 : i * 4 - 205] = i;
    return (base64) => {
      var n = base64.length, bytes = new Uint8Array((n - (base64[n - 1] == "=") - (base64[n - 2] == "=")) * 3 / 4 | 0);
      for (var i2 = 0, j = 0; i2 < n; ) {
        var c0 = table[base64.charCodeAt(i2++)], c1 = table[base64.charCodeAt(i2++)];
        var c2 = table[base64.charCodeAt(i2++)], c3 = table[base64.charCodeAt(i2++)];
        bytes[j++] = c0 << 2 | c1 >> 4;
        bytes[j++] = c1 << 4 | c2 >> 2;
        bytes[j++] = c2 << 6 | c3;
      }
      return bytes;
    };
  })();

  // node_modules/glassen/dist/chunk-TAHAJZYF.js
  var VERTEX = `#version 300 es
void main() { gl_Position = vec4(vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0); }`;
  function program(gl, fragment, name, vertex = VERTEX) {
    const compile = (type, text) => {
      const s = gl.createShader(type);
      gl.shaderSource(s, text);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
        const reason = gl.getShaderInfoLog(s);
        gl.deleteShader(s);
        throw new Error(`${name}: ${reason}`);
      }
      return s;
    };
    const p = gl.createProgram();
    const shaders = [];
    try {
      shaders.push(compile(gl.VERTEX_SHADER, vertex));
      shaders.push(compile(gl.FRAGMENT_SHADER, fragment));
      for (const shader of shaders) gl.attachShader(p, shader);
      gl.linkProgram(p);
      if (!gl.getProgramParameter(p, gl.LINK_STATUS))
        throw new Error(`${name}: ${gl.getProgramInfoLog(p)}`);
      return p;
    } catch (error) {
      gl.deleteProgram(p);
      throw error;
    } finally {
      for (const shader of shaders) gl.deleteShader(shader);
    }
  }

  // node_modules/glassen/dist/chunk-QFN7IPGW.js
  var PREPARE = `// Shared glass optics. A host binds seven geometry and four appearance vec4 slots and the scene texture beneath the lens.
// Coordinates run downwards in the core's canvas, independent of display density.
vec2 orbLight(float angle) { return vec2(sin(angle),-cos(angle)); }
vec4 orbInverse(vec4 m) { return vec4(m.w,-m.y,-m.z,m.x)/(m.x*m.w-m.y*m.z); }

// Contained sources can breathe past one part of the same elastic surface.
float orbContentCoverage(vec3 surface, float time) {
    float inside=1.0-smoothstep(-3.0,3.0,surface.x);
    float pulse=pow(max(sin(time*0.33-0.6),0.0),4.0);
    vec2 direction=orbLight(0.85+0.8*sin(time*0.17));
    float plume=0.42+0.5*pow(max(dot(surface.yz,direction),0.0),3.0)*pulse;
    float escape=plume*exp(-max(surface.x,0.0)/125.0);
    return max(inside,escape);
}

// Raster hosts can prepare lens-constant values in the vertex stage.
#ifndef ORB_LIGHT
#define ORB_LIGHT orbLight(U[2].w)
#define ORB_INVERSE orbInverse(U[1])
#endif

`;
  var orb_glsl_default = PREPARE + `

    vec3 circle(vec2 p, vec2 center, float radius) {
        vec2 offset = p-center;
        float distance = length(offset);
        return vec3(distance-radius,offset/max(distance,0.0001));
    }

    vec3 field(vec2 p) {
#ifdef ORB_SHAPE_SCALE
        if (ORB_SHAPE_SCALE>0.0) {
            vec3 custom = shapeField(p/ORB_SHAPE_SCALE);
            return vec3(custom.x*ORB_SHAPE_SCALE,custom.yz);
        }
#endif
        vec3 result = circle(p,vec2(0.0),U[0].z);
        for (int i=3; i<7; i++) {
            vec3 next = circle(p,U[i].xy,U[i].z);
            float k = U[2].z*clamp(0.5-0.5*dot(result.yz,next.yz),0.0,1.0);
            if (k<0.0001) {
                if (next.x<result.x) result=next;
            } else {
                float h = clamp(0.5+0.5*(result.x-next.x)/k,0.0,1.0);
                result = mix(result,next,h);
                result.x -= k*h*(1.0-h);
            }
        }
        return result;
    }

        float profile(float depth, float height) {
        float t = clamp(depth/height,0.0,1.0);
        return 1.0-sqrt(t*(2.0-t));
    }

    vec4 spectrum(vec2 source, vec2 spread) {
        vec3 color = vec3(0.0);
        float alpha = 0.0;
        for (int i=0; i<7; i++) {
            float wavelength = 1.0-float(i)/3.0;
            vec4 texel = tap((source+spread*wavelength)/U[0].y);
            vec3 rgb = texel.rgb+P[0].rgb*(1.0-texel.a);
            color += rgb*vec3(max(wavelength,0.0)*0.5,
                               (1.0-abs(wavelength))/3.0,
                               max(-wavelength,0.0)*0.5);
            alpha += texel.a/7.0;
        }
        return vec4(color,alpha);
    }

    float gaussianTail(float x) {
        x = clamp(x,-2.0,2.0);
        float q = x*x;
        return (((0.0029544830322265625*q-0.034454345703125)*q+0.168212890625)*q-0.560546875)*x+0.5;
    }

    float highlight(float d, float aa, vec2 normal, vec2 direction, float height, float spread, float amount, float taper) {
        float depth = -d;
        float falloff = mix(depth<height ? 1.0 : 0.0,1.0-clamp(depth/height,0.0,1.0),taper);
        float band = clamp(0.5+depth/aa,0.0,1.0)*clamp(0.5+(height-depth)/aa,0.0,1.0);
        float angular = clamp((dot(normal,direction)-cos(spread))/(1.0-cos(spread)),0.0,1.0);
        float h = falloff*band*angular;
        return h/(1.0+(1.0/amount-2.0)*(1.0-h));
    }

    vec2 vector(vec2 v) {
        vec4 inverse = ORB_INVERSE;
        return vec2(dot(inverse.xy,v),dot(inverse.zw,v));
    }

    vec4 pixel(vec2 position) {
        float canvas = U[0].y;
        vec2 middle = vec2(canvas*0.5);
        vec2 q = position-middle-U[2].xy;
        vec2 p = vec2(dot(U[1].xy,q),dot(U[1].zw,q));
        vec3 surface = field(p);
        float d = surface.x;
        float aa = max(fwidth(d),0.0001);
        float inside = clamp(0.5-d/aa,0.0,1.0);
        vec2 normal = surface.yz/max(length(surface.yz),0.0001);
        vec4 base = baseTap(position/canvas);
        float outsideFade = 100.0;
        // Beyond the edge, transparent content on black with no outer shadow contributes
        // nothing. Keep derivative quads around the edge intact for refracted texture taps.
        if (d>max(outsideFade,2.0*aa) && base.a==0.0 && P[1].y==0.0 && dot(P[0].rgb,P[0].rgb)==0.0) {
            return vec4(0.0);
        }
        base = vec4(base.rgb+P[0].rgb*(1.0-base.a),1.0);
        vec4 outside = vec4(mix(base.rgb,vec3(P[3].y),P[1].y*gaussianTail((d-P[1].w)/P[1].z)),1.0);
        outside.a = 1.0;
        float backdrop = 1.0;
        vec4 color = outside;
        // Refraction cannot affect pixels outside the lens. Leave complete derivative quads
        // around its edge so implicit texture gradients retain the same mip selection.
        if (d<=max(outsideFade,2.0*aa)) {
            float depth = max(-d,0.0);
            float bend = -P[0].w*profile(depth,100.0);
            float fringe = P[1].x*profile(depth-50.0,300.0);
            vec4 scene = spectrum(position+vector(normal*bend),vector(vec2(-normal.y,normal.x)*fringe));
            float luminance = dot(scene.rgb,vec3(0.2126,0.7152,0.0722));
            // Face tint and inner shadow shade the backdrop, not opaque artwork beneath it.
            scene.rgb += vec3(P[2].y-P[2].z*luminance)*(1.0-scene.a);
            backdrop = 1.0-inside*scene.a;
            color = mix(outside,scene,inside);
        }
        float ring = field(p+vec2(0.0,-200.0)).x;
        float shadow = P[2].x*clamp(gaussianTail(ring/54.0*0.70710659)-gaussianTail((ring+60.0)/54.0*0.70710659),0.0,1.0);
        color.rgb *= 1.0-shadow*backdrop;
        vec2 key = ORB_LIGHT;
        vec2 edge = vec2(key.y,-key.x);
        float bevel = highlight(d,aa,normal,edge,54.0,2.0944,0.02,0.75)+highlight(d,aa,normal,-edge,54.0,2.0944,0.02,0.75);
        color.rgb *= vec3(1.0)-0.8*bevel*(vec3(3.0)-2.0*color.rgb);
        color.rgb *= 1.0-0.01*(1.0-clamp(d/outsideFade,0.0,1.0))*backdrop;
        float sharp = highlight(d,aa,normal,key,6.0,1.0472,0.08,1.0)+highlight(d,aa,normal,-key,6.0,1.0472,0.08,1.0);
        float diffuse = highlight(d,aa,normal,key,108.0,2.0944,P[3].x,1.0)+highlight(d,aa,normal,-key,108.0,2.0944,P[3].x,1.0);
        color.rgb += vec3(P[2].w*(sharp+diffuse-sharp*diffuse));
        // P[3].z selects a scene already drawn by the host, rather than a flat backdrop.
        vec3 underlying = mix(P[0].rgb,base.rgb,P[3].z);
        color.rgb = clamp(color.rgb,vec3(0.0),vec3(1.0));
        vec3 coverage = max((underlying-color.rgb)/max(underlying,vec3(0.00001)),
                              (color.rgb-underlying)/max(vec3(1.0)-underlying,vec3(0.00001)));
        float alpha = max(inside,clamp(max(coverage.r,max(coverage.g,coverage.b)),0.0,1.0));
        return vec4(color.rgb-underlying*(1.0-alpha),alpha);
    }
`;

  // node_modules/glassen/dist/chunk-RI7EI26K.js
  var import_meta = {};
  var GlassLattice = class {
    __destroy_into_raw() {
      const ptr = this.__wbg_ptr;
      this.__wbg_ptr = 0;
      GlassLatticeFinalization.unregister(this);
      return ptr;
    }
    free() {
      const ptr = this.__destroy_into_raw();
      wasm.__wbg_glasslattice_free(ptr, 0);
    }
    /**
     * @returns {Float32Array}
     */
    cells() {
      try {
        const retptr = wasm.__wbindgen_add_to_stack_pointer(-16) >>> 0;
        wasm.glasslattice_cells(retptr, this.__wbg_ptr);
        var r0 = getDataViewMemory0().getInt32(retptr + 4 * 0, true);
        var r1 = getDataViewMemory0().getInt32(retptr + 4 * 1, true);
        var v1 = getArrayF32FromWasm0(r0, r1).slice();
        wasm.__wbindgen_export(r0, r1 * 4, 4);
        return v1;
      } finally {
        wasm.__wbindgen_add_to_stack_pointer(16);
      }
    }
    /**
     * @param {number} level
     */
    constructor(level) {
      const ret = wasm.glasslattice_new(level);
      this.__wbg_ptr = ret;
      GlassLatticeFinalization.register(this, this.__wbg_ptr, this);
      return this;
    }
  };
  if (Symbol.dispose) GlassLattice.prototype[Symbol.dispose] = GlassLattice.prototype.free;
  var GlassShape = class {
    __destroy_into_raw() {
      const ptr = this.__wbg_ptr;
      this.__wbg_ptr = 0;
      GlassShapeFinalization.unregister(this);
      return ptr;
    }
    free() {
      const ptr = this.__destroy_into_raw();
      wasm.__wbg_glassshape_free(ptr, 0);
    }
    /**
     * @param {Uint8Array | number[]} alpha
     * @param {number} resolution
     */
    constructor(alpha, resolution) {
      try {
        const retptr = wasm.__wbindgen_add_to_stack_pointer(-16) >>> 0;
        const val2 = +resolution;
        const ptr0 = passArray8ToWasm0(alpha, wasm.__wbindgen_export2);
        const len0 = WASM_VECTOR_LEN;
        wasm.glassshape_new(retptr, ptr0, len0, val2);
        var r0 = getDataViewMemory0().getInt32(retptr + 4 * 0, true);
        var r1 = getDataViewMemory0().getInt32(retptr + 4 * 1, true);
        var r2 = getDataViewMemory0().getInt32(retptr + 4 * 2, true);
        if (r2) {
          throw takeFromExternrefTable0(r1);
        }
        this.__wbg_ptr = r0;
        GlassShapeFinalization.register(this, this.__wbg_ptr, this);
        return this;
      } finally {
        wasm.__wbindgen_add_to_stack_pointer(16);
      }
    }
    /**
     * @returns {number}
     */
    pixels_len() {
      const ret = wasm.glassshape_pixels_len(this.__wbg_ptr);
      return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    pixels_ptr() {
      const ret = wasm.glassshape_pixels_ptr(this.__wbg_ptr);
      return ret >>> 0;
    }
  };
  if (Symbol.dispose) GlassShape.prototype[Symbol.dispose] = GlassShape.prototype.free;
  var Orb = class {
    __destroy_into_raw() {
      const ptr = this.__wbg_ptr;
      this.__wbg_ptr = 0;
      OrbFinalization.unregister(this);
      return ptr;
    }
    free() {
      const ptr = this.__destroy_into_raw();
      wasm.__wbg_orb_free(ptr, 0);
    }
    clear_shape() {
      wasm.orb_clear_shape(this.__wbg_ptr);
    }
    /**
     * @returns {number}
     */
    frame_len() {
      const ret = wasm.orb_frame_len(this.__wbg_ptr);
      return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    frame_ptr() {
      const ret = wasm.orb_frame_ptr(this.__wbg_ptr);
      return ret >>> 0;
    }
    /**
     * @param {number} now
     */
    grab(now) {
      wasm.orb_grab(this.__wbg_ptr, now);
    }
    /**
     * @param {number} now
     * @param {number} x
     * @param {number} y
     * @param {number} size
     * @param {boolean} reduced
     * @returns {boolean}
     */
    hit(now, x, y, size, reduced) {
      const ret = wasm.orb_hit(this.__wbg_ptr, now, x, y, size, reduced);
      return ret !== 0;
    }
    /**
     * @param {number} now
     * @param {number} x
     * @param {number} y
     */
    move_by(now, x, y) {
      wasm.orb_move_by(this.__wbg_ptr, now, x, y);
    }
    constructor() {
      const ret = wasm.orb_new();
      this.__wbg_ptr = ret;
      OrbFinalization.register(this, this.__wbg_ptr, this);
      return this;
    }
    /**
     * @returns {number}
     */
    position_ptr() {
      const ret = wasm.orb_position_ptr(this.__wbg_ptr);
      return ret >>> 0;
    }
    /**
     * @param {number} x
     * @param {number} y
     * @param {number} size
     */
    pull(x, y, size) {
      wasm.orb_pull(this.__wbg_ptr, x, y, size);
    }
    /**
     * @param {number} now
     * @param {number} vx
     * @param {number} vy
     * @param {number} size
     */
    release(now, vx, vy, size) {
      wasm.orb_release(this.__wbg_ptr, now, vx, vy, size);
    }
    /**
     * @param {GlassShape} shape
     */
    set_shape(shape) {
      _assertClass(shape, GlassShape);
      wasm.orb_set_shape(this.__wbg_ptr, shape.__wbg_ptr);
    }
    /**
     * @param {number} now
     * @param {number} size
     * @param {boolean} reduced
     */
    write_frame(now, size, reduced) {
      wasm.orb_write_frame(this.__wbg_ptr, now, size, reduced);
    }
    /**
     * @param {number} now
     * @param {boolean} reduced
     */
    write_position(now, reduced) {
      wasm.orb_write_position(this.__wbg_ptr, now, reduced);
    }
  };
  if (Symbol.dispose) Orb.prototype[Symbol.dispose] = Orb.prototype.free;
  function orb_appearance(dark, refraction, dispersion, shadow, highlights) {
    try {
      const retptr = wasm.__wbindgen_add_to_stack_pointer(-16) >>> 0;
      wasm.orb_appearance(retptr, dark, refraction, dispersion, shadow, highlights);
      var r0 = getDataViewMemory0().getInt32(retptr + 4 * 0, true);
      var r1 = getDataViewMemory0().getInt32(retptr + 4 * 1, true);
      var v1 = getArrayF32FromWasm0(r0, r1).slice();
      wasm.__wbindgen_export(r0, r1 * 4, 4);
      return v1;
    } finally {
      wasm.__wbindgen_add_to_stack_pointer(16);
    }
  }
  function orb_canvas() {
    const ret = wasm.orb_canvas();
    return ret;
  }
  function __wbg_get_imports() {
    const import0 = {
      __proto__: null,
      __wbg_Error_208446807d0d1e30: function(arg0, arg1) {
        const ret = Error(getStringFromWasm0(arg0, arg1));
        return ret;
      },
      __wbg___wbindgen_throw_4c88d8bf264fd984: function(arg0, arg1) {
        throw new Error(getStringFromWasm0(arg0, arg1));
      },
      __wbindgen_init_externref_table: function() {
        const table = wasm.__wbindgen_externrefs;
        table.set(0, void 0);
        table.set(1024, void 0);
        table.set(1025, null);
        table.set(1026, true);
        table.set(1027, false);
      }
    };
    return {
      __proto__: null,
      "./goo_core_bg.js": import0
    };
  }
  var GlassLatticeFinalization = typeof FinalizationRegistry === "undefined" ? { register: () => {
  }, unregister: () => {
  } } : new FinalizationRegistry((ptr) => wasm.__wbg_glasslattice_free(ptr, 1));
  var GlassShapeFinalization = typeof FinalizationRegistry === "undefined" ? { register: () => {
  }, unregister: () => {
  } } : new FinalizationRegistry((ptr) => wasm.__wbg_glassshape_free(ptr, 1));
  var OrbFinalization = typeof FinalizationRegistry === "undefined" ? { register: () => {
  }, unregister: () => {
  } } : new FinalizationRegistry((ptr) => wasm.__wbg_orb_free(ptr, 1));
  function _assertClass(instance, klass) {
    if (!(instance instanceof klass)) {
      throw new Error(`expected instance of ${klass.name}`);
    }
  }
  function getArrayF32FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getFloat32ArrayMemory0().subarray(ptr / 4, ptr / 4 + len);
  }
  var cachedDataViewMemory0 = null;
  function getDataViewMemory0() {
    if (cachedDataViewMemory0 === null || cachedDataViewMemory0.buffer.detached === true || cachedDataViewMemory0.buffer.detached === void 0 && cachedDataViewMemory0.buffer !== wasm.memory.buffer) {
      cachedDataViewMemory0 = new DataView(wasm.memory.buffer);
    }
    return cachedDataViewMemory0;
  }
  var cachedFloat32ArrayMemory0 = null;
  function getFloat32ArrayMemory0() {
    if (cachedFloat32ArrayMemory0 === null || cachedFloat32ArrayMemory0.byteLength === 0) {
      cachedFloat32ArrayMemory0 = new Float32Array(wasm.memory.buffer);
    }
    return cachedFloat32ArrayMemory0;
  }
  function getStringFromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return decodeText(getUint8ArrayMemory0().subarray(ptr, ptr + len));
  }
  var cachedUint8ArrayMemory0 = null;
  function getUint8ArrayMemory0() {
    if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
      cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
    }
    return cachedUint8ArrayMemory0;
  }
  function passArray8ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 1, 1) >>> 0;
    getUint8ArrayMemory0().set(arg, ptr / 1);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
  }
  function takeFromExternrefTable0(idx) {
    const value = wasm.__wbindgen_externrefs.get(idx);
    wasm.__wbindgen_export3(idx);
    return value;
  }
  var cachedTextDecoder = new TextDecoder("utf-8", { ignoreBOM: true });
  cachedTextDecoder.decode();
  var MAX_SAFARI_DECODE_BYTES = 2146435072;
  var numBytesDecoded = 0;
  function decodeText(bytes) {
    numBytesDecoded += bytes.length;
    if (numBytesDecoded >= MAX_SAFARI_DECODE_BYTES) {
      cachedTextDecoder = new TextDecoder("utf-8", { ignoreBOM: true });
      cachedTextDecoder.decode();
      numBytesDecoded = bytes.length;
    }
    return cachedTextDecoder.decode(bytes);
  }
  var WASM_VECTOR_LEN = 0;
  var wasmModule;
  var wasmInstance;
  var wasm;
  function __wbg_finalize_init(instance, module) {
    wasmInstance = instance;
    wasm = instance.exports;
    wasmModule = module;
    cachedDataViewMemory0 = null;
    cachedFloat32ArrayMemory0 = null;
    cachedUint8ArrayMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;
  }
  async function __wbg_load(module, imports) {
    if (typeof Response === "function" && module instanceof Response) {
      if (!module.ok) {
        throw new Error(`failed to fetch Wasm: ${module.status} ${module.statusText} fetching '${module.url}'`);
      }
      if (typeof WebAssembly.instantiateStreaming === "function") {
        try {
          return await WebAssembly.instantiateStreaming(module, imports);
        } catch (e) {
          const validResponse = expectedResponseType(module.type);
          if (validResponse && module.headers.get("Content-Type") !== "application/wasm") {
            console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n", e);
          } else {
            throw e;
          }
        }
      }
      const bytes = await module.arrayBuffer();
      return await WebAssembly.instantiate(bytes, imports);
    } else {
      const instance = await WebAssembly.instantiate(module, imports);
      if (instance instanceof WebAssembly.Instance) {
        return { instance, module };
      } else {
        return instance;
      }
    }
    function expectedResponseType(type) {
      switch (type) {
        case "basic":
        case "cors":
        case "default":
          return true;
      }
      return false;
    }
  }
  var __wbg_init_promise;
  async function __wbg_init(module_or_path) {
    if (wasm !== void 0) return wasm;
    if (__wbg_init_promise === void 0) {
      __wbg_init_promise = __wbg_init_once(module_or_path);
      __wbg_init_promise.catch(() => {
        __wbg_init_promise = void 0;
      });
    }
    return __wbg_init_promise;
  }
  async function __wbg_init_once(module_or_path) {
    if (module_or_path !== void 0) {
      if (Object.getPrototypeOf(module_or_path) === Object.prototype) {
        ({ module_or_path } = module_or_path);
      } else {
        console.warn("using deprecated parameters for the initialization function; pass a single object instead");
      }
    }
    if (module_or_path === void 0) {
      module_or_path = new URL("goo_core_bg.wasm", import_meta.url);
    }
    const imports = __wbg_get_imports();
    if (typeof module_or_path === "string" || typeof Request === "function" && module_or_path instanceof Request || typeof URL === "function" && module_or_path instanceof URL) {
      module_or_path = fetch(module_or_path);
    }
    const { instance, module } = await __wbg_load(await module_or_path, imports);
    return __wbg_finalize_init(instance, module);
  }
  var ready;
  var memory;
  var load = (module_or_path) => ready ??= __wbg_init(module_or_path === void 0 ? void 0 : { module_or_path }).then((exports) => {
    memory = exports.memory;
    return exports;
  }).catch((error) => {
    ready = null;
    throw error;
  });
  var Orb2 = class extends Orb {
    refresh() {
      if (this.buffer === memory.buffer) return;
      this.buffer = memory.buffer;
      this.geometry = new Float32Array(this.buffer, this.frame_ptr(), this.frame_len());
      this.translation = new Float64Array(this.buffer, this.position_ptr(), 2);
    }
    frame(now, size, reduced) {
      this.write_frame(now, size, reduced);
      this.refresh();
      return this.geometry;
    }
    position(now, reduced) {
      this.write_position(now, reduced);
      this.refresh();
      return this.translation;
    }
  };
  async function orbDefaults(dark = false) {
    await load();
    const p = orb_appearance(dark, NaN, NaN, NaN, NaN);
    return { refraction: p[3], dispersion: p[4], shadow: 1, highlights: 1, background: `rgb(${Array.from(p.slice(0, 3), (v) => v * 255).join(" ")})` };
  }
  async function initGlass(moduleOrPath) {
    await load(moduleOrPath);
  }
  function shapeFromAlpha(alpha, resolution) {
    const core = new GlassShape(alpha, resolution);
    let disposed = false;
    const live = () => {
      if (disposed) throw new Error("This glass shape has been destroyed.");
    };
    return {
      resolution,
      get pixels() {
        live();
        return new Float32Array(memory.buffer, core.pixels_ptr(), core.pixels_len());
      },
      apply(orb) {
        live();
        orb.set_shape(core);
      },
      destroy() {
        if (disposed) return;
        disposed = true;
        core.free();
      }
    };
  }
  var STRIDE = 56;
  function createGlass(gl, { maxTextures = 16 } = {}) {
    const limit = Math.min(maxTextures, gl.getParameter(gl.MAX_TEXTURE_IMAGE_UNITS));
    const vertex = `#version 300 es
    precision highp float;
    ${PREPARE}
    ${Array.from({ length: 14 }, (_, i) => `layout(location=${i}) in vec4 A${i};`).join("\n")}
    uniform vec2 VIEW;
    flat out vec4 U[7]; flat out vec4 P[4]; flat out vec4 SOURCE; flat out vec4 MAPPING; flat out vec2 SHAPE;
    out vec2 POSITION;
    void main() {
        ${Array.from({ length: 7 }, (_, i) => `U[${i}]=A${i};`).join("")}
        ${Array.from({ length: 4 }, (_, i) => `P[${i}]=A${i + 7};`).join("")}
        SOURCE=vec4(A12.xy,orbLight(A2.w)); MAPPING=A13; SHAPE=vec2(A12.z,A3.w);
        // Reuse circle padding without adding inter-stage bandwidth.
        vec4 inverse=orbInverse(A1);
        U[3].w=inverse.x; U[4].w=inverse.y; U[5].w=inverse.z; U[6].w=inverse.w;
        vec2 q=vec2(gl_VertexID&1,gl_VertexID>>1);
        POSITION=(q-0.5)*U[0].w+U[0].y*0.5;
        vec2 point=A11.xy+q*A11.zw;
        gl_Position=vec4(point/VIEW*vec2(2.0,-2.0)+vec2(-1.0,1.0),0,1);
    }`;
    const fragment = `#version 300 es
    precision highp float;
    flat in vec4 U[7]; flat in vec4 P[4]; flat in vec4 SOURCE; flat in vec4 MAPPING; flat in vec2 SHAPE;
    in vec2 POSITION; out vec4 o;
    ${Array.from({ length: limit }, (_, i) => `uniform sampler2D T${i};`).join("\n")}
    vec4 sampleTexture(vec2 uv,float index) {
        ${Array.from({ length: limit }, (_, i) => `if(index<${i + 0.5})return texture(T${i},uv);`).join("\n")}
        return vec4(0);
    }
    vec4 sampleSource(vec2 uv,float index,float flip) {
        uv=uv*MAPPING.xy+MAPPING.zw;
        if(any(lessThan(uv,vec2(0)))||any(greaterThan(uv,vec2(1))))return vec4(0);
        if(flip>0.5)uv.y=1.0-uv.y;
        return sampleTexture(uv,index);
    }
    vec3 shapeField(vec2 p) {
        vec2 uv=p/U[0].y+0.5;
        vec2 bounded=clamp(uv,vec2(0),vec2(1));
        vec3 field=sampleTexture(bounded,SHAPE.x).rgb;
        field.x+=length(uv-bounded)*U[0].y;
        return field;
    }
    #define ORB_SHAPE_SCALE SHAPE.y
    vec4 baseTap(vec2 uv) { return sampleSource(uv,SOURCE.x,SOURCE.y); }
    vec4 tap(vec2 uv) { return baseTap(uv); }
    #define ORB_LIGHT SOURCE.zw
    #define ORB_INVERSE vec4(U[3].w,U[4].w,U[5].w,U[6].w)
    ${orb_glsl_default}
    void main() { o=pixel(POSITION); }`;
    const pipeline = program(gl, fragment, "instanced glass", vertex), vao = gl.createVertexArray(), buffer = gl.createBuffer();
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    for (let i = 0; i < 14; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, 4, gl.FLOAT, false, STRIDE * 4, i * 16);
      gl.vertexAttribDivisor(i, 1);
    }
    const view = gl.getUniformLocation(pipeline, "VIEW");
    gl.useProgram(pipeline);
    for (let i = 0; i < limit; i++) gl.uniform1i(gl.getUniformLocation(pipeline, `T${i}`), i);
    let allocated = 0, viewWidth = 0, viewHeight = 0;
    function bind() {
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      gl.useProgram(pipeline);
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.activeTexture(gl.TEXTURE0);
    }
    function drawBound(data, count, textures, cssWidth, cssHeight) {
      if (!count) return;
      if (data.byteLength > allocated) {
        allocated = data.byteLength;
        gl.bufferData(gl.ARRAY_BUFFER, allocated, gl.DYNAMIC_DRAW);
      }
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, data.length === count * STRIDE ? data : data.subarray(0, count * STRIDE));
      if (limit === 1) gl.bindTexture(gl.TEXTURE_2D, textures[0]);
      else for (let i = 0; i < limit; i++) {
        gl.activeTexture(gl.TEXTURE0 + i);
        gl.bindTexture(gl.TEXTURE_2D, textures[i] ?? textures[0]);
      }
      if (viewWidth !== cssWidth || viewHeight !== cssHeight) {
        gl.uniform2f(view, cssWidth, cssHeight);
        viewWidth = cssWidth;
        viewHeight = cssHeight;
      }
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
    }
    return {
      limit,
      bind,
      drawBound,
      clear(width, height) {
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, width, height);
        gl.disable(gl.SCISSOR_TEST);
        gl.disable(gl.DEPTH_TEST);
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
      },
      draw(data, count, textures, cssWidth, cssHeight) {
        if (!count) return;
        bind();
        drawBound(data, count, textures, cssWidth, cssHeight);
      },
      dispose() {
        gl.deleteProgram(pipeline);
        gl.deleteBuffer(buffer);
        gl.deleteVertexArray(vao);
      }
    };
  }

  // node_modules/glassen/dist/chunk-BDML2NFY.js
  function createTexture(gl, width, height, { float = false, linear = true, mipmap = false } = {}) {
    const texture = gl.createTexture(), framebuffer = gl.createFramebuffer();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, mipmap ? gl.LINEAR_MIPMAP_LINEAR : linear ? gl.LINEAR : gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, linear ? gl.LINEAR : gl.NEAREST);
    for (const name of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, name, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, float ? gl.RGBA16F : gl.RGBA8, width, height, 0, gl.RGBA, float ? gl.HALF_FLOAT : gl.UNSIGNED_BYTE, null);
    gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
    if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
      gl.deleteTexture(texture);
      gl.deleteFramebuffer(framebuffer);
      throw new Error("Glass framebuffer allocation failed.");
    }
    if (mipmap) gl.generateMipmap(gl.TEXTURE_2D);
    return {
      texture,
      framebuffer,
      width,
      height,
      bytes: width * height * (float ? 8 : 4) * (mipmap ? 4 / 3 : 1),
      dispose() {
        gl.deleteTexture(texture);
        gl.deleteFramebuffer(framebuffer);
      }
    };
  }

  // node_modules/glassen/dist/chunk-ENQBMURK.js
  async function createMaskShape({ draw, resolution = 512 }) {
    if (!Number.isInteger(resolution) || resolution < 16 || resolution > 1024) throw new RangeError("Shape resolution must be an integer from 16 to 1024.");
    await load();
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = resolution;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    context.fillStyle = "white";
    draw(context, resolution);
    const rgba = context.getImageData(0, 0, resolution, resolution).data;
    return shapeFromAlpha(Uint8Array.from({ length: resolution * resolution }, (_, i) => rgba[i * 4 + 3]), resolution);
  }
  function createPathShape(path, { viewBox = [0, 0, 100, 100], padding = 0.12, resolution = 512, fillRule = "nonzero" } = {}) {
    if (viewBox.length !== 4 || !viewBox.every(Number.isFinite) || viewBox[2] <= 0 || viewBox[3] <= 0) throw new RangeError("A shape needs a finite, positive viewBox.");
    if (!Number.isFinite(padding) || padding <= 0 || padding >= 0.5) throw new RangeError("Shape padding must be between 0 and 0.5.");
    const outline = new Path2D(path);
    return createMaskShape({ resolution, draw(context, size) {
      const scale = size * (1 - 2 * padding) / Math.max(viewBox[2], viewBox[3]);
      context.translate(size / 2, size / 2);
      context.scale(scale, scale);
      context.translate(-viewBox[0] - viewBox[2] / 2, -viewBox[1] - viewBox[3] / 2);
      context.fill(outline, fillRule);
    } });
  }
  function createShapeTexture(gl, shape) {
    const texture = gl.createTexture();
    try {
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);
      for (const key of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, key, gl.LINEAR);
      for (const key of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, key, gl.CLAMP_TO_EDGE);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA16F, shape.resolution, shape.resolution, 0, gl.RGBA, gl.FLOAT, shape.pixels);
      return { texture, bytes: shape.resolution ** 2 * 8, dispose() {
        gl.deleteTexture(texture);
      } };
    } catch (error) {
      gl.deleteTexture(texture);
      throw error;
    }
  }
  function attachInput(element, entry, clock, reduced, wake, bounds = () => element.getBoundingClientRect()) {
    const abort = new AbortController(), { signal } = abort;
    let pointer = null, key = [0, 0];
    const end = (cancelled = false) => {
      if (!pointer) return;
      const p = pointer;
      pointer = null;
      const stale = performance.now() - p.t > 100;
      if (!p.move) entry.orb.release(clock(), cancelled || stale ? 0 : p.vx, cancelled || stale ? 0 : p.vy, entry.size);
      element.classList.remove("dragging");
      if (element.hasPointerCapture(p.id)) element.releasePointerCapture(p.id);
      wake();
    };
    element.addEventListener("pointerdown", (e) => {
      if (entry.options.interactive === false || e.button !== 0 || !e.isPrimary || pointer || e.target.closest("button,input,select,textarea,a,[contenteditable]")) return;
      const r = bounds();
      if (!entry.orb.hit(clock(), e.clientX - r.left - (r.width - entry.size) / 2, e.clientY - r.top - (r.height - entry.size) / 2, entry.size, reduced.matches)) return;
      const move = e.metaKey ? entry.options.onMove : void 0;
      e.preventDefault();
      keyEnd();
      if (!move) entry.orb.grab(clock());
      pointer = { move, id: e.pointerId, x: e.clientX, y: e.clientY, lastX: e.clientX, lastY: e.clientY, t: e.timeStamp, vx: 0, vy: 0 };
      element.setPointerCapture(e.pointerId);
      element.classList.add("dragging");
      wake();
    }, { signal });
    element.addEventListener("pointermove", (e) => {
      if (pointer?.id === e.pointerId && pointer.move) {
        entry.orb.move_by(clock(), e.clientX - pointer.lastX, e.clientY - pointer.lastY);
        pointer.lastX = e.clientX;
        pointer.lastY = e.clientY;
        wake();
        return;
      }
      const r = bounds();
      entry.look = [(e.clientX - r.left - r.width / 2) / (r.width / 2), (e.clientY - r.top - r.height / 2) / (r.height / 2)];
      entry.options.source?.look?.(entry.look);
      if (!pointer || pointer.id !== e.pointerId) return;
      const dt = (e.timeStamp - pointer.t) / 1e3;
      if (dt > 0) {
        pointer.vx = (e.clientX - pointer.lastX) / dt;
        pointer.vy = (e.clientY - pointer.lastY) / dt;
      }
      const dx = e.clientX - pointer.x, dy = e.clientY - pointer.y;
      entry.orb.pull(dx, dy, entry.size);
      Object.assign(pointer, { lastX: e.clientX, lastY: e.clientY, t: e.timeStamp });
      wake();
    }, { signal });
    for (const type of ["pointerup", "pointercancel", "lostpointercapture"]) element.addEventListener(type, (e) => {
      if (pointer?.id === e.pointerId) end(type !== "pointerup");
    }, { signal });
    element.addEventListener("keydown", (e) => {
      if (entry.options.interactive === false || pointer || e.target !== element) return;
      const direction = { ArrowLeft: [-15, 0], ArrowRight: [15, 0], ArrowUp: [0, -15], ArrowDown: [0, 15] }[e.key];
      if (!direction) return;
      e.preventDefault();
      if (e.metaKey && entry.options.onMove) {
        keyEnd();
        entry.orb.move_by(clock(), direction[0], direction[1]);
        wake();
        return;
      }
      if (key.every((v) => v === 0)) entry.orb.grab(clock());
      key = key.map((v, i) => v + direction[i]);
      entry.orb.pull(...key, entry.size);
      wake();
    }, { signal });
    const keyEnd = () => {
      if (key.some((v) => v !== 0)) {
        entry.orb.release(clock(), 0, 0, entry.size);
        key = [0, 0];
        wake();
      }
    };
    element.addEventListener("keyup", keyEnd, { signal });
    element.addEventListener("blur", () => {
      end(true);
      keyEnd();
    }, { signal });
    return { cancel() {
      end(true);
      keyEnd();
    }, destroy() {
      end(true);
      abort.abort();
    } };
  }
  function createScene(gl) {
    const limit = Math.min(16, gl.getParameter(gl.MAX_TEXTURE_IMAGE_UNITS));
    const pipeline = program(gl, `#version 300 es
        precision highp float;
        in vec2 uv; flat in vec2 source; out vec4 color;
        ${Array.from({ length: limit }, (_, i) => `uniform sampler2D T${i};`).join("\n")}
        void main() {
            vec2 p=vec2(uv.x,source.y>0.5?1.0-uv.y:uv.y);
            ${Array.from({ length: limit }, (_, i) => `if(source.x<${i + 0.5}){color=texture(T${i},p);return;}`).join("\n")}
            color=vec4(0);
        }`, "orb scene", `#version 300 es
        precision highp float;
        layout(location=0) in vec4 rect;
        layout(location=1) in vec2 binding;
        uniform vec2 view;
        out vec2 uv; flat out vec2 source;
        void main() {
            uv=vec2(gl_VertexID&1,gl_VertexID>>1);source=binding;
            gl_Position=vec4((rect.xy+uv*rect.zw)/view*vec2(2,-2)+vec2(-1,1),0,1);
        }`);
    const vao = gl.createVertexArray(), buffer = gl.createBuffer(), view = gl.getUniformLocation(pipeline, "view");
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    for (let i = 0; i < 2; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, i ? 2 : 4, gl.FLOAT, false, 24, i * 16);
      gl.vertexAttribDivisor(i, 1);
    }
    gl.useProgram(pipeline);
    for (let i = 0; i < limit; i++) gl.uniform1i(gl.getUniformLocation(pipeline, `T${i}`), i);
    let target = null, previous = [], data = new Float32Array(6), allocated = 0;
    return {
      get texture() {
        return target?.texture;
      },
      get bytes() {
        return target?.bytes ?? 0;
      },
      render(items, width, height, cssWidth, cssHeight) {
        const changed = !target || target.width !== width || target.height !== height;
        if (changed) {
          target?.dispose();
          target = createTexture(gl, width, height, { mipmap: true });
        }
        const next = [cssWidth, cssHeight, ...items.flatMap((item) => [item.texture, item.version, ...item.rect, item.flip])];
        if (!changed && next.length === previous.length && next.every((value, i) => value === previous[i])) return 0;
        previous = next;
        gl.bindFramebuffer(gl.FRAMEBUFFER, target.framebuffer);
        gl.viewport(0, 0, width, height);
        gl.disable(gl.SCISSOR_TEST);
        gl.disable(gl.DEPTH_TEST);
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.enable(gl.BLEND);
        gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
        gl.useProgram(pipeline);
        gl.bindVertexArray(vao);
        gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
        gl.uniform2f(view, cssWidth, cssHeight);
        if (data.length < items.length * 6) data = new Float32Array(items.length * 6);
        if (data.byteLength > allocated) {
          allocated = data.byteLength;
          gl.bufferData(gl.ARRAY_BUFFER, allocated, gl.DYNAMIC_DRAW);
        }
        let textures = [], count = 0, draws = 0;
        const flush = () => {
          if (!count) return;
          gl.bufferSubData(gl.ARRAY_BUFFER, 0, data.subarray(0, count * 6));
          for (let i = 0; i < limit; i++) {
            gl.activeTexture(gl.TEXTURE0 + i);
            gl.bindTexture(gl.TEXTURE_2D, textures[i] ?? textures[0]);
          }
          gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);
          draws++;
          count = 0;
          textures = [];
        };
        for (const item of items) {
          if (!textures.includes(item.texture) && textures.length === limit) flush();
          if (!textures.includes(item.texture)) textures.push(item.texture);
          data.set([...item.rect, textures.indexOf(item.texture), item.flip], count++ * 6);
        }
        flush();
        gl.bindTexture(gl.TEXTURE_2D, target.texture);
        gl.generateMipmap(gl.TEXTURE_2D);
        return draws;
      },
      present(width, height) {
        gl.bindFramebuffer(gl.READ_FRAMEBUFFER, target.framebuffer);
        gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, null);
        gl.blitFramebuffer(0, 0, target.width, target.height, 0, 0, width, height, gl.COLOR_BUFFER_BIT, gl.NEAREST);
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.viewport(0, 0, width, height);
      },
      dispose() {
        target?.dispose();
        gl.deleteProgram(pipeline);
        gl.deleteBuffer(buffer);
        gl.deleteVertexArray(vao);
      }
    };
  }
  function createBackdrop(gl) {
    let target = null;
    return {
      get bytes() {
        return target?.bytes ?? 0;
      },
      capture(width, height) {
        if (!target || target.width !== width || target.height !== height) {
          target?.dispose();
          target = createTexture(gl, width, height, { mipmap: true });
        }
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, target.texture);
        gl.copyTexSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 0, 0, width, height);
        gl.generateMipmap(gl.TEXTURE_2D);
        return target.texture;
      },
      dispose() {
        target?.dispose();
        target = null;
      }
    };
  }
  async function createOrbSurface(canvas, { onError = console.error, standalone = false } = {}) {
    await load();
    const gl = canvas.getContext("webgl2", { alpha: true, premultipliedAlpha: true, antialias: false });
    if (!gl) throw new Error("This browser cannot draw the glass: WebGL 2 is unavailable.");
    const maxTexture = gl.getParameter(gl.MAX_TEXTURE_SIZE);
    const reference = orb_canvas(), entries = /* @__PURE__ */ new Set(), contents = /* @__PURE__ */ new Set(), sources = /* @__PURE__ */ new Map(), shapes = /* @__PURE__ */ new Map(), abort = new AbortController(), { signal } = abort;
    const scheme = matchMedia("(prefers-color-scheme: dark)"), reduced = matchMedia("(prefers-reduced-motion: reduce)");
    let glass = createGlass(gl), scene = null, raf = 0, disposed = false, lost = false, canvasVisible = true, data = new Float32Array(STRIDE), previous = 0, paintScale = 0;
    const backdrop = createBackdrop(gl), start = performance.now(), clock = () => (performance.now() - start) / 1e3;
    const stats = { instances: 0, visible: 0, drawCalls: 0, sceneDrawCalls: 0, backdropCopies: 0, uploads: 0, frames: 0, cpuMs: 0, intervalMs: 0, textureBytes: 0 };
    const wake = () => {
      if (!raf && !disposed && !lost && !document.hidden) raf = requestAnimationFrame(draw);
    };
    const release = (source) => {
      const item = sources.get(source);
      if (!item || --item.refs) return;
      item.unsubscribe?.();
      source?.setActive?.(false, item);
      item.gpu ? item.gpu.dispose() : item.raw?.dispose();
      sources.delete(source);
    };
    const retain = (source) => {
      if (sources.has(source)) {
        sources.get(source).refs++;
        return;
      }
      sources.set(source, { refs: 1, version: void 0, raw: null, gpu: null, flip: 0, unsubscribe: source?.subscribe?.(wake), active: false });
    };
    const retainShape = (shape) => {
      if (!shape) return;
      const item = shapes.get(shape);
      if (item) item.refs++;
      else shapes.set(shape, { refs: 1, raw: null });
    };
    const releaseShape = (shape) => {
      const item = shapes.get(shape);
      if (!item || --item.refs) return;
      item.raw?.dispose();
      shapes.delete(shape);
    };
    const setShape = (entry, shape) => {
      if (shape) shape.apply(entry.orb);
      else entry.orb.clear_shape();
    };
    const appearance = (entry) => {
      const o = entry.options;
      entry.optics = orb_appearance(o.appearance === "dark" || (o.appearance ?? "system") === "system" && scheme.matches, o.refraction ?? NaN, o.dispersion ?? NaN, o.shadow ?? NaN, o.highlights ?? NaN);
      entry.element.dataset.appearance = entry.optics[13] ? "dark" : "light";
      entry.element.style.setProperty("--orb-paint-scale", entry.optics[15] / reference);
    };
    const resize = new ResizeObserver(wake);
    resize.observe(canvas);
    const intersection = new IntersectionObserver((records) => {
      for (const record of records) if (record.target === canvas) {
        canvasVisible = record.isIntersecting;
        if (!canvasVisible) {
          for (const entry of entries) entry.input.cancel();
          for (const [source, item] of sources) {
            if (item.active) source?.setActive?.(false, item);
            item.active = false;
          }
        }
      }
      wake();
    });
    intersection.observe(canvas);
    function draw(timestamp) {
      raf = 0;
      if (disposed || lost || document.hidden || !canvasVisible) return;
      const begin = performance.now(), dpr = devicePixelRatio || 1, now = (timestamp - start) / 1e3;
      const layouts = [];
      for (const entry of entries) {
        const position = entry.orb.position(now, reduced.matches);
        const x = position[0] - entry.position[0], y = position[1] - entry.position[1];
        if (x || y) entry.options.onMove?.({ x, y }, entry.element);
        entry.position[0] = position[0];
        entry.position[1] = position[1];
        const rect = entry.element.getBoundingClientRect(), size = (entry.options.shape ? Math.max : Math.min)(rect.width, rect.height);
        const geometry = entry.orb.frame(now, size, reduced.matches), extent = size * geometry[3] / reference;
        entry.size = size;
        layouts.push({ entry, rect, size, geometry, extent });
      }
      if (standalone && layouts.length) {
        const scale = layouts[0].geometry[3] / reference, rest = Math.ceil(layouts[0].entry.optics[15] / reference);
        const next = scale <= rest ? rest : Math.max(paintScale, Math.ceil(scale));
        if (next !== paintScale) {
          paintScale = next;
          canvas.style.setProperty("--orb-paint-scale", next);
        }
      }
      const bounds = canvas.getBoundingClientRect();
      const width = Math.max(1, Math.round(bounds.width * dpr)), height = Math.max(1, Math.round(bounds.height * dpr));
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      const visible = [], contentLayouts = [], requests = /* @__PURE__ */ new Map();
      const requestSource = (entry, size, width2 = size, height2 = size) => {
        entry.textureWidth = Math.max(1, Math.ceil(width2 * dpr));
        entry.textureHeight = Math.max(1, Math.ceil(height2 * dpr));
        const source = entry.options.source ?? null, pixels = Math.max(1, Math.ceil(size * dpr)), request = requests.get(source);
        if (!request || request.pixels < pixels) requests.set(source, { time: now, look: entry.look, reduced: reduced.matches, size, pixels, width: width2, height: height2, pixelWidth: entry.textureWidth, pixelHeight: entry.textureHeight });
      };
      for (const entry of contents) {
        const rect = entry.element.getBoundingClientRect(), size = Math.max(rect.width, rect.height);
        entry.rect = rect;
        if (!size || bounds.right < 0 || bounds.bottom < 0 || bounds.left > innerWidth || bounds.top > innerHeight || rect.right < bounds.left || rect.bottom < bounds.top || rect.left > bounds.right || rect.top > bounds.bottom) continue;
        contentLayouts.push({ entry, rect: [rect.left - bounds.left, rect.top - bounds.top, rect.width, rect.height] });
        requestSource(entry, size, rect.width, rect.height);
      }
      for (const { entry, rect, size, geometry, extent } of layouts) {
        const left = rect.left + (rect.width - extent) / 2, top = rect.top + (rect.height - extent) / 2;
        if (!size || left + extent < Math.max(0, bounds.left) || top + extent < Math.max(0, bounds.top) || left > Math.min(innerWidth, bounds.right) || top > Math.min(innerHeight, bounds.bottom)) continue;
        const sceneBacked = contents.size > 0 && !entry.options.source;
        visible.push({
          entry,
          geometry,
          left: left - bounds.left,
          top: top - bounds.top,
          extent,
          sceneBacked,
          mapping: sceneBacked ? [size / bounds.width, size / bounds.height, (rect.left + (rect.width - size) / 2 - bounds.left) / bounds.width, (rect.top + (rect.height - size) / 2 - bounds.top) / bounds.height] : [1, 1, 0, 0]
        });
        if (!sceneBacked) requestSource(entry, size);
      }
      visible.sort((a, b) => (a.entry.options.zIndex ?? 0) - (b.entry.options.zIndex ?? 0));
      stats.uploads = 0;
      stats.drawCalls = 0;
      stats.sceneDrawCalls = 0;
      stats.backdropCopies = 0;
      try {
        for (const [source, item] of sources) {
          const request = requests.get(source), active = !!request;
          if (active !== item.active) {
            source?.setActive?.(active, item);
            item.active = active;
          }
          if (!request) continue;
          request.owner = item;
          if (source?.createRenderer) {
            if (Math.max(request.pixelWidth, request.pixelHeight) > maxTexture) throw new Error("Content exceeds the GPU texture limit.");
            item.gpu ??= source.createRenderer(gl);
            const sample2 = item.gpu.render(request);
            item.raw = sample2.target;
            item.version = sample2.version;
            item.flip = 1;
            continue;
          }
          let sample = source?.sample?.(request);
          if (source?.draw) {
            item.canvas ??= document.createElement("canvas");
            if (item.canvas.width !== request.pixelWidth) item.canvas.width = request.pixelWidth;
            if (item.canvas.height !== request.pixelHeight) item.canvas.height = request.pixelHeight;
            const pen = item.canvas.getContext("2d");
            pen.setTransform(1, 0, 0, 1, 0, 0);
            pen.clearRect(0, 0, request.pixelWidth, request.pixelHeight);
            source.draw(pen, request);
            sample = { image: item.canvas, version: timestamp };
          }
          const rawWidth = sample?.image?.naturalWidth ?? sample?.image?.width ?? 0;
          const rawHeight = sample?.image?.naturalHeight ?? sample?.image?.height ?? 0;
          const image = rawWidth > 0 && rawHeight > 0 ? sample.image : null;
          const pixels = image ? rawWidth : 1, rows = image ? rawHeight : 1;
          if (Math.max(pixels, rows) > maxTexture) throw new Error(`Content exceeds the GPU texture limit (${pixels}px).`);
          const nearest = sample?.sampling === "nearest";
          if (!item.raw || item.raw.width !== pixels || item.raw.height !== rows || item.nearest !== nearest || !image && item.image) {
            item.raw?.dispose();
            item.raw = createTexture(gl, pixels, rows, { mipmap: !nearest, linear: !nearest });
            item.version = void 0;
            item.image = null;
            item.nearest = nearest;
          }
          if (image && (image !== item.image || !Object.is(sample.version, item.version))) {
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, item.raw.texture);
            gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
            gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
            gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, image);
            if (!nearest) gl.generateMipmap(gl.TEXTURE_2D);
            item.image = image;
            item.version = sample.version;
            stats.uploads++;
          }
        }
        if (contents.size) {
          if (width > maxTexture || height > maxTexture) throw new Error(`Scene exceeds the GPU texture limit (${maxTexture}px).`);
          scene ??= createScene(gl);
          const items = contentLayouts.map(({ entry, rect }) => {
            const item = sources.get(entry.options.source ?? null);
            return { rect, version: item.version, texture: item.raw.texture, flip: item.flip };
          });
          stats.sceneDrawCalls = scene.render(items, width, height, bounds.width, bounds.height);
        } else if (scene) {
          scene.dispose();
          scene = null;
        }
        glass.clear(width, height);
        scene?.present(width, height);
        if (data.length < visible.length * STRIDE) data = new Float32Array(visible.length * STRIDE);
        let count = 0, textures = [], dirty = [], background = scene?.texture;
        const flush = () => {
          if (count) {
            glass.draw(data, count, textures, bounds.width, bounds.height);
            stats.drawCalls++;
          }
          count = 0;
          textures = [];
        };
        for (const { entry, geometry, left, top, extent, sceneBacked, mapping } of visible) {
          if (sceneBacked && dirty.some((rect) => left < rect[0] + rect[2] && left + extent > rect[0] && top < rect[1] + rect[2] && top + extent > rect[1])) {
            flush();
            background = backdrop.capture(width, height);
            stats.backdropCopies++;
            dirty = [];
          }
          const item = sources.get(entry.options.source ?? null);
          const raw = sceneBacked ? background : item.raw.texture;
          const shape = entry.options.shape, field = shapes.get(shape);
          if (field && !field.raw) field.raw = createShapeTexture(gl, shape);
          const needed = field ? [raw, field.raw.texture] : [raw];
          if ((/* @__PURE__ */ new Set([...textures, ...needed])).size > glass.limit) flush();
          for (const texture of needed) if (!textures.includes(texture)) textures.push(texture);
          const offset = count * STRIDE;
          data.set(geometry, offset);
          data.set(entry.optics, offset + 28);
          data[offset + 42] = sceneBacked ? 1 : 0;
          data.set([left, top, extent, extent, textures.indexOf(raw), sceneBacked ? 1 : item.flip, field ? textures.indexOf(field.raw.texture) : 0, 0], offset + 44);
          data.set(mapping, offset + 52);
          count++;
          dirty.push([left, top, extent]);
        }
        flush();
        stats.frames++;
        stats.instances = entries.size;
        stats.visible = visible.length;
        stats.textureBytes = [...sources.values()].reduce((sum, s) => sum + (s.gpu?.bytes ?? s.raw?.bytes ?? 0), 0) + (scene?.bytes ?? 0) + backdrop.bytes + [...shapes.values()].reduce((sum, s) => sum + (s.raw?.bytes ?? 0), 0);
        stats.cpuMs = performance.now() - begin;
        stats.intervalMs = previous ? timestamp - previous : 0;
        previous = timestamp;
      } catch (error) {
        if (!gl.isContextLost()) onError(error);
        return;
      }
      if ((visible.length || contentLayouts.length) && !reduced.matches) wake();
    }
    const suspend = () => {
      for (const entry of entries) entry.input.cancel();
      for (const [source, item] of sources) {
        if (document.hidden) {
          source?.setActive?.(false, item);
          item.active = false;
        }
      }
      wake();
    };
    document.addEventListener("visibilitychange", suspend, { signal });
    reduced.addEventListener("change", wake, { signal });
    scheme.addEventListener("change", () => {
      for (const entry of [...entries, ...contents]) appearance(entry);
      wake();
    }, { signal });
    window.addEventListener("resize", wake, { signal });
    window.addEventListener("scroll", wake, { signal, capture: true, passive: true });
    canvas.parentElement.addEventListener("pointermove", (event) => {
      if (event.buttons) return;
      for (const entry of contents) {
        if (!entry.options.source?.look) continue;
        const r = entry.rect;
        if (!r?.width || !r.height || event.clientX < r.left || event.clientX > r.right || event.clientY < r.top || event.clientY > r.bottom) continue;
        entry.look = [(event.clientX - r.left) / r.width * 2 - 1, (event.clientY - r.top) / r.height * 2 - 1];
        entry.options.source?.look?.(entry.look);
        break;
      }
    }, { signal, passive: true });
    canvas.addEventListener("webglcontextlost", (event) => {
      event.preventDefault();
      lost = true;
      for (const item of shapes.values()) {
        item.raw?.dispose();
        item.raw = null;
      }
      cancelAnimationFrame(raf);
      raf = 0;
      for (const entry of entries) entry.input.cancel();
      for (const [source, item] of sources) {
        source?.setActive?.(false, item);
        item.active = false;
        item.gpu?.dispose();
        if (!item.gpu) item.raw?.dispose();
        item.raw = null;
        item.gpu = null;
      }
    }, { signal });
    canvas.addEventListener("webglcontextrestored", () => {
      backdrop.dispose();
      glass = createGlass(gl);
      scene = null;
      for (const item of shapes.values()) item.raw = null;
      for (const item of sources.values()) {
        item.raw = null;
        item.version = void 0;
        item.gpu = null;
      }
      lost = false;
      wake();
    }, { signal });
    return {
      stats,
      addContent(element, options = {}) {
        if (disposed) throw new Error("This glass surface has been disposed.");
        const entry = { element, options, look: [0, 0] };
        appearance(entry);
        retain(options.source ?? null);
        contents.add(entry);
        resize.observe(element);
        intersection.observe(element);
        wake();
        let removed = false;
        const mount = {
          update(next = {}) {
            if (removed) return;
            const old = entry.options.source ?? null;
            entry.options = { ...entry.options, ...next };
            const source = entry.options.source ?? null;
            if (source !== old) {
              release(old);
              retain(source);
            }
            appearance(entry);
            wake();
          },
          destroy() {
            if (removed) return;
            removed = true;
            contents.delete(entry);
            resize.unobserve(element);
            intersection.unobserve(element);
            release(entry.options.source ?? null);
            wake();
          }
        };
        entry.destroy = mount.destroy;
        return mount;
      },
      add(element, options = {}) {
        if (disposed) throw new Error("This glass surface has been disposed.");
        const entry = { element, options, orb: new Orb2(), size: 1, look: [0, 0], position: [0, 0] };
        try {
          setShape(entry, options.shape);
        } catch (error) {
          entry.orb.free();
          throw error;
        }
        retainShape(options.shape);
        appearance(entry);
        retain(options.source ?? null);
        entry.input = attachInput(element, entry, clock, reduced, wake);
        entries.add(entry);
        resize.observe(element);
        intersection.observe(element);
        wake();
        let removed = false;
        const mount = {
          update(next = {}) {
            if (removed) return;
            if (Object.hasOwn(next, "shape") && next.shape !== entry.options.shape) {
              setShape(entry, next.shape);
              retainShape(next.shape);
              releaseShape(entry.options.shape);
            }
            const old = entry.options.source ?? null;
            entry.options = { ...entry.options, ...next };
            const source = entry.options.source ?? null;
            if (source !== old) {
              release(old);
              retain(source);
            }
            if (entry.options.interactive === false) entry.input.cancel();
            appearance(entry);
            wake();
          },
          destroy() {
            if (removed) return;
            removed = true;
            entry.input.destroy();
            entry.orb.free();
            releaseShape(entry.options.shape);
            entries.delete(entry);
            resize.unobserve(element);
            intersection.unobserve(element);
            release(entry.options.source ?? null);
            wake();
          }
        };
        entry.destroy = mount.destroy;
        return mount;
      },
      destroy() {
        if (disposed) return;
        disposed = true;
        cancelAnimationFrame(raf);
        abort.abort();
        resize.disconnect();
        intersection.disconnect();
        for (const entry of [...entries, ...contents]) entry.destroy();
        entries.clear();
        contents.clear();
        glass.dispose();
        scene?.dispose();
        backdrop.dispose();
      }
    };
  }

  // node_modules/glassen/dist/goo_core_bg.wasm
  var goo_core_bg_default = __toBinary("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IBJEAAAAAAAA8H8gEUQAAAAAAADwf2EgEEQAAAAAAADwf2JzGyAAIABiIAEgAWFzGyEADAELIBAgESARIBFiGyIBIAEgECAQIBBiGyIQIAEgEGQbIgC9IQcCQCABIBAgASAQYxsiEL0iCEL/////////B1YNACAIUA0BAkAgB0L/////////B1YNAAJAIAdQRQ0ARAAAAAAAAAAAIQAMAwsgB7oiACAAoiAIuiIAIACioJ/8ByIJQgGGIgogB0IBhiIHfCAHIAp9fiAIQgGGIgggCH58IgtCP4ciDEIBfCIHIAx8IQ0gDCAJhSAMfUIDhkIEhCEIIAxCA4ZCfIUhDiAJIAd9IQcgDEIChiAJQgKGfUIDhCEKIAkgDHynQQFzIQMgCyEJA0AgCiAOfCEKIANBAXMhAyAHIA18IQcgCSIPIAh9IQkgCEIIfCEIIAkgD4VCAFUNAAsCQCAJIAyDQgAgDyALQgBTG3wiCVANAAJAQgAgCX0gClINACADrUIBgyAHfL8hAAwECyAJIAp8Qn+FQj+IIAd8IQcLIAe/IQAMAgsgCCAIeSIJQjV8hkL/////////B4MgCUI0hn1CgICAgICAgOAAfCEICwJAAkACQAJAIAcgCH1CgICAgICAgNgBVg0AAkBCgICAgICAgPg/IAdCgICAgICAgPj/AIN9Ig0gB3wiD78iECAQoiISIAggDXwiDr8iASABoiIToCIRnyIARAAAAAAAAOA/IBGjoiAQIBAgEpoQjgEgASABIBOaEI4BoCATIBIgEaGgoCAAIAAgEZoQjgGhoiIQIAAgEKAiECAAoaG9Qv///////////wCDIBC9IglCgICAgICAgPj/AIN9IgpC8P///////6cDfEJfVg0AIApCgICAgICAgJgGfEKB////////9wJUDQQLIAC9IglCNIinIQMCQAJAAkACQCAJQv////////8HgyIKQgFWDQACQAJAIAmnDgIAAQALIANBgHhqIQNC/v///////w8hCQwCCyADQYB4aiEDQv////////8PIQkMAQsgCkL+////////B3wiCUKAgICAgICACFENASADQYF4aiEDCyAJQn98IQkMAQsgA0GAeGohA0L/////////DyEJCyAOQjSIpyAPQjSIpyIEayIFQQJqIQYgCEL/////////B4NCgICAgICAgAiEIQgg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ABBwKAIAIQ8gCiAEIAhBuIrAABBwKAIAIRAgCEF/aiEJIAYgDSAHQciKwAAQbysDACAToCAGIA0gCiAEIAhB2IrAABBwKAIAQeiKwAAQbysDACAPIA5suKChIAcgEGtBAXS4oyIUIBIgESAIQfiKwAAQbysDAGUNAAsgCEEBaiIJIARPDQQgCiAJQQJ0aiAHNgIAIBIgESAJQZiLwAAQbyAUOQMAIAUoAhggBSgCHCAIQQJqQaiLwAAQb0L/////////9/8ANwMAIAdBAWohBwwACwsgCiABQbiLwAAQTgALIAsgBSgCHBB2AAsgBSgCFCAJEIIBIAsgCkEEQQQQPyAFKAIIIAYQggEgBUEgaiQADwsgCSAEQYiLwAAQTgALnAUCA38FfiMAQbABayIDJAACQCACQoCAgICAgICAwABaDQAgACACQgGGWg0AAkACQCACIAJCf3wiBoNQDQAgAiACeaciBEF+aiIFrSIHhiIIQoCAgICAgICAIFgNAiAIQoCAgICAgICAwABaDQIgACAIQgGGIglaDQIgA0GgAWpCAEKAgICAgICAgIB/IAl9IgIgCUIAEGEgA0GQAWogAykDoAEiBiADKQOoASIKIAlCABA1IANBgAFqIAYgCkIBhCAAQgGGQgAQNSACIAMpA5gBfSADKQOQASIAQgBSrX0hAkIAIAB9IQAgAykDiAEhBiADKQOAASEKAkAgBSABaiIFQT9JDQACQCABIARqQb9/aiIEQT9uQQFqQQNxIgFFDQADQCADQfAAaiAGQgAgACACEDUgBUFBaiEFIApCAYggAykDeHwhBiADKQNwIQogAUF/aiIBDQALCyAEQb0BSQ0AA0AgA0HgAGogBkIAIAAgAhA1IANB0ABqIAMpA2giBiAKQgGIfCIKIAogBlStIAAgAhA1IANBwABqIAMpA1giBiADKQNgQgGIfCIKIAogBlStIAAgAhA1IANBMGogAykDSCIGIAMpA1BCAYh8IgogCiAGVK0gACACEDUgAykDQEIBiCADKQM4fCEGIAMpAzAhCiAFQYR+aiIFQT5LDQALCyADQSBqIAogBiAFEEogA0EQaiAAIAIgBiAFQT9zrYhCABA1IAMgAykDGCADKQMoQv///////////wCDfCADKQMQIgIgAykDIEJ+g3wgAlStfEICfEIAIAlCABA1IAMpAwgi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biAAKAIIIQQMAgsgBiAEQQQgAhANIQQMAQsgACACEG4gACgCACEECwJAIAQNACAAQRBqIQQMBAtBACAENgLolEBBACADNgKIlUBBACgCjJVAIQILIAIgA08NA0EAKALolEAgAkECdGogAUEBajYCAEEAIAJBAWoiAjYCjJVACyABIAJPDQJBAEEAKALolEAgAUECdGooAgA2ApCVQEEAQQAoAoSVQEEBajYChJVAQQAoApSVQCECIABBIGokACACIAFqDwtBACECCyAEIAI2AgALAAuDBAECfyAAIAFqIQICQAJAAkAgACgCBCIDQQFxDQAgA0ECcUUNASAAKAIAIgMgAWohAQJAIAAgA2siAEEAKALAlEBHDQAgAigCBEEDcUEDRw0BQQAgATYCuJRAIAIgAigCBEF+cTYCBCAAIAFBAXI2AgQgAiABNgIADwsgACADEB4LAkACQAJAIAIoAgQiA0ECcQ0AIAJBACgCxJRARg0CIAJBACgCwJRARg0EIAIgA0F4cSIDEB4gACADIAFqIgFBAXI2AgQgACABaiABNgIAIABBACgCwJRARw0BQQAgATYCuJRADwsgAiADQX5xNgIEIAAgAUEBcjYCBCAAIAFqIAE2AgALAkAgAUGAAkkNACAAIAEQIg8LAkACQEEAKAKwlEAiAkEBIAFBA3Z0IgNxDQBBACACIANyNgKwlEAgAUH4AXFBqJLAAGoiASECDAELIAFB+AFxIgFBqJLAAGohAiABQbCSwABqKAIAIQELIAIgADYCCCABIAA2AgwgACACNgIMIAAgATYCCA8LQQAgADYCxJRAQQBBACgCvJRAIAFqIgE2AryUQCAAIAFBAXI2AgQgAEEAKALAlEBHDQBBAEEANgK4lEBBAEEANgLAlEALDwtBACAANgLAlEBBAEEAKAK4lEAgAWoiATYCuJRAIAAgAUEBcjYCBCAAIAFqIAE2AgALmQUCAn8MfSMAQSBrIgYkAEMAAD5DIQgCQCACvUIBhkL/////////b1YNAEQAAAAAAOB1QEQAAAAAAAAAACACIAJEAAAAAAAAAABjGyICIAJEAAAAAADgdUBkG7YhCAtDAACAQCEJAkAgA71CAYZC/////////29WDQBEAAAAAAAAKEBEAAAAAAAAAAAgAyADRAAAAAAAAAAAYxsiAiACRAAAAAAAAChAZBu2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AwJAIAEoAgBFDQAgAyACEGpBACEDCyAAIAI2AgQgACADNgIACzUBAn8gASgCCCECIAEoAgQhAwJAIAEoAgBFDQAgAyACEGtBACEDCyAAIAI2AgQgACADNgIACzUBAn8gASgCCCECIAEoAgQhAwJAIAEoAgBFDQAgAyACEHpBACEDCyAAIAI2AgQgACADNgIACzUBAn8gASgCCCECIAEoAgQhAwJAIAEoAgBFDQAgAyACEHtBACEDCyAAIAI2AgQgACADNgIACzABAX8gACgCDBBxAkAgAEF/Rg0AIAAgACgCBEF/aiIBNgIEIAENACAAQRBBBBBFCwsrAAJAIAIgBGwgA2oiBCABSQ0AIAQgAUGIh8AAEE4ACyAAIARBA3RqKwMACy0CAX8BfiMAQRBrIgEkACAAKQIAIQIgASAANgIMIAEgAjcCBCABQQRqEJABAAspACAAIAAoAgBBf2o2AgAgASABKAIAQX9qIgA2AgACQCAADQAgARBWCwspACAAIAAoAgBBf2o2AgAgASABKAIAQX9qIgA2AgACQCAADQAgARBnCwsmAQF/AkAgAEUNACAAIAAoAgAiAUF/ajYCACABQQFHDQAgABBUCwslAQF/AkAgASAAKAIAIAAoAggiAmtNDQAgACACIAFBCEEIEFMLCygBAX8CQAJAIAENAEEEIQIMAQsgARADIQILIAAgATYCBCAAIAI2AgALHQACQCACIAFJDQAgAiABIAMQTgALIAAgAkEDdGoLHQACQCACIAFJDQAgAiABIAMQTgALIAAgAkECdGoLIQEBfyAAIAAoAgAiAUF/ajYCAAJAIAFBAUcNACAAEFQLCxoAAkAgAiABSQ0AIAIgASADEE4ACyAAIAJqCx4BAX8gACAAKAIAQX9qIgE2AgACQCABDQAgABBdCwsbAQF/AkAgASAAEHUiAg0AIAAgARCJAQALIAILFwACQCABQQlJDQAgASAAEB0PCyAAEAMLFgACQCAARQ0AIAAgARCJAQALEIMBAAscACABKAIAIAAoAgAgACgCBCABKAIEKAIMEQkACxEAIAAgAUEBdEEBciACEFkACxgCAX8BbyAAIAEQACEDEBoiAiADJgEgAgsTACAAIAAoAgBBAWo2AgAgARBzCxMAIAAgACgCAEF/ajYCACABEHMLGgAgAEEAKQKgjEA3AgggAEEAKQKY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");

  // glassen-entry.js
  window.__glassen = { initGlass, createGlassSurface: createOrbSurface, createPathShape, glassDefaults: orbDefaults, wasmBytes: goo_core_bg_default };
})();
