// Glassen bundle entry — bundled by esbuild into renderer/glassen-bundle.js
// (npm run build:glassen). The WASM core is inlined as bytes via esbuild's
// binary loader because the renderer is sandboxed and loaded over file://,
// where fetching a sibling .wasm asset is unreliable; initGlass accepts a
// BufferSource directly, so no preload/fs bridge is needed.
import { initGlass, createGlassSurface, createPathShape, glassDefaults } from 'glassen';
import wasmBytes from 'glassen/wasm/goo_core_bg.wasm';

window.__glassen = { initGlass, createGlassSurface, createPathShape, glassDefaults, wasmBytes };
