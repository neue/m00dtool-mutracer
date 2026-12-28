# m00dtool-mutracer

**Render MuTracer** is a m00d API 1 generator. It runs [MuTracer](https://github.com/pissang/mutracer) in a native Rust worker with its own wgpu device. MuTracer’s built-in **oidn-webgpu** denoiser uses the same GPU and the bundled HDR, albedo and normal model.

![The example scene at 16 samples with OIDN](tests/render-mutracer.png)

## Build and use

Install Git, current stable Rust, Node.js 24 or later with npm, and a C++20 compiler. On Apple silicon use macOS 14 or newer with the Xcode command line tools. The pack has been tested on an M1 Max with Metal. Linux x64 Vulkan and Windows x64 are upstream targets and remain untested here.

From this folder, with m00d on your PATH, run

```sh
m00d packs build m00dtool-mutracer --packs-dir ..
m00d --packs-dir ..
```

If m00d already scans the parent folder, use `packs build m00dtool-mutracer` from its console. The build fetches a [pinned native SDK revision](https://github.com/pissang/mutracer/tree/60ac81be70d04c319d9f460bfe8f272a9d8caa83/native), installs its locked build tools, compiles the render core with scriptc, verifies the TinyBVH headers and builds the Rust executable. The SDK and build cache live under `worker/target/`. Node and npm are only used at build time. The worker needs no browser, separate OIDN installation or runtime downloads.

Find the node under **Generators**. Choose either connection.

- Connect **SDF Modeller → scene** to MuTracer’s **scene** input and use its **image** output in the graph.
- Connect MuTracer’s **engine** output to **SDF Modeller → engine** to render in the modeller. The modeller supplies its scene directly.

Open [the example graph](tests/render-mutracer.json) or render it from this folder with

```sh
m00d render tests/render-mutracer.json --packs-dir .. -n MuTracer -o example.png
```

## Controls

| Setting | Behaviour |
| --- | --- |
| Width and height | Zero uses the scene dimensions. Set one side to preserve aspect ratio. |
| Camera | Editor uses the modeller’s view. A camera of the scene renders that camera’s view, with its depth of field when that is on. |
| Samples | 1–16,384 per pixel, default 64. Progress and partial frames appear during sampling. |
| Bounces | 1–20 scattering events, default 8. Glass and deep reflections can benefit from more. |
| Mesh | Draft, Medium, Fine or Ultra controls m00d’s SDF meshing. |
| Denoise (OIDN) | Master switch, on by default. Filters the final HDR frame with albedo and normal guides before exposure and tone mapping. |
| Denoise Preview | Off by default. Filters the first live picture during camera or object motion. This adds latency to each move. |
| Denoise Progress | Off by default. Filters each full-size intermediate picture shown while samples accumulate. Sampling pauses during filtering. |
| Sky Color | Lights the scene and fills the background when the modeller has no HDRI. Environment strength applies to both. |
| HDR Output | Off by default. Under **Look**, enable it to preserve scene-linear highlights above 1.0 in previews, progressive updates and final images, including OIDN output. Turning it off restores the saved tone map. |
| Tone Map and Exposure | Neutral (default), AgX, ACES or None. HDR Output hides and bypasses Tone Map. None also gives linear HDR for existing graphs. Exposure applies in both modes, from −8 to +8 stops. |

For compositing, enable **Look → HDR Output** and leave **Exposure** at 0. Export as OpenEXR to retain floating-point values. The modeller’s 8-bit artboard can still clip highlights. To export the example graph in HDR, run

```sh
m00d render tests/render-mutracer.json --packs-dir .. -n MuTracer --set 2.hdrOutput=true -o example.exr
```

## Rendering details

Leave **Denoise (OIDN)** on and enable both additional switches to filter every displayed frame. For faster dragging with cleaner updates after release, enable only **Denoise Progress** alongside the master switch. A filtered frame carries the **· OIDN** suffix.

- The worker handles two requests concurrently. Each session keeps a prepared scene for camera edits and reuses the accumulation for exposure or tone changes.
- When the camera or scene changes, large live views start with one sample at up to 320 pixels on the long side. After showing it, the worker gives m00d 20 ms to cancel a stale view, or 150 ms to replace a temporary draft mesh. It then resizes the same render target to the requested dimensions. Downstream renders start at full size immediately.
- The worker reflects Z, reverses face winding and splits corners for independent normals and material indices. It supports perspective and parallel cameras, OpenPBR materials, emission, a finite matte floor, sphere and rectangular lights, and a distant disk for soft suns. Glass tint uses a reference depth of 100 m00d units. Subsurface scattering uses the same radius on all three channels.
- An equirectangular HDRI supplies lighting, reflections and background with the modeller’s rotation. The input panorama is capped at 2,048 pixels on the long side. Once loaded, it stays on the session’s GPU through object moves and panorama rotations. A different image, size or environment strength requires a fresh upload. Images are opaque and use m00d’s linear RGBA shared-memory format.
- OIDN uses 512-pixel tiles to limit scratch memory. Each session keeps its full-size filter across moves. Filtered previews use a separate small filter so switching resolutions during a drag keeps both filters warm. First use and output size changes still require setup. The worker checks MuTracer’s denoising report before labelling any frame as filtered.
- MuTracer’s native SDK is experimental. The pinned revision passes its native compiler checks. Newer browser-oriented changes on upstream main broke those checks during development.

## Development

```sh
node worker/build.mjs
node worker/build.mjs test
```

The build helper prepares the MuTracer path dependency and sets the native archive path for Cargo. After a manual rebuild, use m00d’s pack build command to refresh trust.

Moving an SDF object can change the number of triangles in the whole mesh. During native compilation, [material-offset.patch](worker/material-offset.patch) places the starting offset of the triangle material table in the ray tracing uniform. This lets MuTracer reuse the compiled shader across vertex counts. The build cache includes the patch content so changing it rebuilds the native core. The worker still prepares the new mesh, and changes to shader features can require a new pipeline.

The native [host patch](worker/resident-environment.patch) reuses the last published HDRI, its importance sampling distribution and the background texture. The [render core patch](worker/environment-power.patch) carries the matching light sampling power into the rebuilt scene. A one-pixel reference keeps the scene descriptor small. The worker checks m00d’s image key, dimensions and strength before using this path. A session still preparing its first panorama falls back to the full image.

The GPU test in [remesh.rs](worker/tests/remesh.rs) changes the vertex count and checks the compilation counter and visible material colours. The Unix integration tests launch the worker and use real shared-memory segments and a GPU. They cover progressive handoff, OIDN, exposure, lighting, camera changes, cancellation, simultaneous requests and cached HDRI results against fresh uploads.

To time camera and mesh updates with and without preview denoising on a warm worker, run the following on Unix. It measures from request to first preview, excluding the time m00d spends generating each mesh and displaying the returned image.

```sh
node worker/build.mjs test --test protocol viewport_latency -- --ignored --nocapture
```

The worker SDK, test driver, tone curves, icon and example scene are adapted from m00d’s Solstrale example pack. MuTracer is by Yi Shen under the [MIT license](https://github.com/pissang/mutracer/blob/60ac81be70d04c319d9f460bfe8f272a9d8caa83/LICENSE). See its [native notices](https://github.com/pissang/mutracer/blob/60ac81be70d04c319d9f460bfe8f272a9d8caa83/native/THIRD_PARTY_NOTICES.md) for TinyBVH, oidn-webgpu and the Apache-2.0 OIDN weights.
