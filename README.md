# m00dtool-mutracer

**Render MuTracer (External)** is a m00d API 1 generator. It runs [MuTracer](https://github.com/pissang/mutracer) in a native Rust worker with its own wgpu device. MuTracer’s built-in **oidn-webgpu** denoiser uses the same GPU and the bundled HDR, albedo and normal model.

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
| Samples | 1–16,384 per pixel, default 64. Progress and partial frames appear during sampling. |
| Bounces | 1–20 scattering events, default 8. Glass and deep reflections can benefit from more. |
| Mesh | Draft, Medium, Fine or Ultra controls m00d’s SDF meshing. |
| Denoise (OIDN) | On by default. Filters the final HDR frame with albedo and normal guides before exposure and tone mapping. |
| Sky Color | Lights the scene and fills the background when the modeller has no HDRI. Environment strength applies to both. |
| Tone Map and Exposure | None, Neutral, AgX or ACES and ±8 stops. Choose None for unbounded linear HDR. |

## Rendering details

- The worker handles two requests concurrently. Each session keeps a prepared scene for camera edits and reuses the accumulation for exposure or tone changes. Large live views start with a single sample at up to 512 pixels on the long side. The final frame always uses the requested dimensions.
- The worker reflects Z, reverses face winding and splits corners for independent normals and material indices. It supports perspective and parallel cameras, OpenPBR materials, emission, a finite matte floor, sphere and rectangular lights, and a distant disk for soft suns. Glass tint uses a reference depth of 100 m00d units. Subsurface scattering uses the same radius on all three channels.
- An equirectangular HDRI supplies lighting, reflections and background with the modeller’s rotation. The input panorama is capped at 2,048 pixels on the long side. Images are opaque and use m00d’s linear RGBA shared-memory format.
- OIDN uses 512-pixel tiles to limit scratch memory. The worker checks MuTracer’s denoising report before labelling the final frame as filtered. If memory is tight, reduce the image dimensions or mesh detail.
- MuTracer’s native SDK is experimental. The pinned revision passes its native compiler checks. Newer browser-oriented changes on upstream main broke those checks during development.

## Development

```sh
node worker/build.mjs
node worker/build.mjs test
```

The build helper prepares the MuTracer path dependency and sets the native archive path for Cargo. The Unix integration tests launch the worker and use real shared-memory segments and a GPU. They cover progressive handoff, OIDN, exposure, lighting, camera changes, cancellation, simultaneous requests and HDRI rotation. After a manual rebuild, use m00d’s pack build command to refresh trust.

The worker SDK, test driver, tone curves, icon and example scene are adapted from m00d’s Solstrale example pack. MuTracer is by Yi Shen under the [MIT license](https://github.com/pissang/mutracer/blob/60ac81be70d04c319d9f460bfe8f272a9d8caa83/LICENSE). See its [native notices](https://github.com/pissang/mutracer/blob/60ac81be70d04c319d9f460bfe8f272a9d8caa83/native/THIRD_PARTY_NOTICES.md) for TinyBVH, oidn-webgpu and the Apache-2.0 OIDN weights.
