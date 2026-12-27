//! m00d API 1 renderer using MuTracer's native wgpu engine and oidn-webgpu.
mod look;
mod m00d_worker;
mod world;

use anyhow::{Context, Result, bail, ensure};
use look::Look;
use m00d_worker::{Light, Outputs, Request, Scene};
use mutracer_native::api::{
    Camera, DENOISE_OIDN_WEBGPU, DenoiserOptions, Engine, PixelKind, Render, RenderSettings,
    RenderSize, RenderStatus,
};
use rayon::prelude::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use world::Space;

// A viewport and a downstream node may both be active. Each owns its device
// while working. Keep the last scenes for camera changes and look adjustments.
fn main() {
    let idle = Mutex::new(Vec::new());
    m00d_worker::run_at_once(2, |request, outputs| {
        draw(&idle, request, outputs).map_err(|e| format!("MuTracer: {e:#}"))
    })
}

#[derive(PartialEq)]
struct WorldKey {
    geometry: String,
    bounds: ([f64; 3], f64, Option<f64>),
    floor: Option<[f64; 3]>,
    lights: Vec<Light>,
    image: Option<(String, u32, u32)>,
    sky: [f32; 3],
    strength: f64,
    turn: f64,
}

impl WorldKey {
    fn same_hdri(&self, other: &Self) -> bool {
        // Image keys identify shared-memory pixels across requests. MuTracer
        // bakes intensity into the map, but applies rotation in the ray uniform.
        self.image.is_some() && self.image == other.image && self.strength == other.strength
    }
}

struct Session {
    engine: Engine,
    render: Render,
    filtered_preview: Option<Render>,
    camera: Option<Camera>,
    key: Option<WorldKey>,
}

fn draw(idle: &Mutex<Vec<Session>>, request: &Request, outputs: &mut Outputs) -> Result<()> {
    ensure!(request.node == "render", "Unknown node {}", request.node);
    let output = outputs.images.first().context("Missing output image")?;
    let (width, height) = (output.width, output.height);
    let scene = request.scene().map_err(anyhow::Error::msg)?;
    let env = &scene.environment;
    let key = WorldKey {
        geometry: scene.geometry.key.to_owned(),
        bounds: (
            scene.geometry.center,
            scene.geometry.radius,
            scene.geometry.lowest,
        ),
        floor: scene.floor,
        lights: scene.lights.clone(),
        image: env
            .image
            .as_ref()
            .map(|i| (i.key.to_owned(), i.width, i.height)),
        sky: if env.image.is_some() {
            [0.; 3]
        } else {
            let color = request
                .params
                .get("backgroundColor")
                .context("Missing sky color")?;
            std::array::from_fn(|i| color[i].as_f64().unwrap_or(0.) as f32)
        },
        strength: env.strength,
        turn: env.turn,
    };
    outputs.progress(f32::NAN, "Preparing MuTracer");
    let settings = RenderSettings {
        max_samples: request.f32("samples").clamp(1., 16384.) as u32,
        bounces: request.f32("bounces").clamp(1., 20.) as u32,
        size: RenderSize::Fixed { width, height },
        batch_samples: true,
        bevel: false,
        ..Default::default()
    };
    let cached = {
        let mut pool = idle.lock().unwrap();
        let index = pool
            .iter()
            .position(|s| s.key.as_ref() == Some(&key))
            .or_else(|| {
                pool.iter()
                    .position(|s| s.key.as_ref().is_some_and(|old| old.same_hdri(&key)))
            });
        match index {
            Some(i) => Some(pool.swap_remove(i)),
            None => pool.pop(),
        }
    };
    let mut session = match cached {
        Some(s) => s,
        None => {
            let engine = Engine::new(Default::default()).context("Opening the GPU")?;
            let render = Render::new(&engine, settings.clone())?;
            Session {
                engine,
                render,
                filtered_preview: None,
                camera: None,
                key: None,
            }
        }
    };
    // Discard on failure, including terminal device loss. Cancellation leaves
    // the engine usable, with no further batches submitted until requested.
    if !request.cancelled() {
        session.run(request, outputs, &scene, key, settings)?;
    }
    idle.lock().unwrap().push(session);
    Ok(())
}

impl Session {
    fn run(
        &mut self,
        request: &Request,
        outputs: &mut Outputs,
        scene: &Scene,
        key: WorldKey,
        settings: RenderSettings,
    ) -> Result<()> {
        let space = Space::new(&scene.geometry);
        let RenderSize::Fixed { width, height } = settings.size else {
            unreachable!()
        };
        let camera = space.camera(&scene.camera, width, height);
        let changed = self.key.as_ref() != Some(&key);
        if changed {
            let reuse = self.key.as_ref().is_some_and(|old| old.same_hdri(&key))
                && self.engine.scene_published();
            let native = space.build(scene, key.sky, reuse)?;
            if reuse {
                self.engine.set_scene_reusing_environment(&native)?;
            } else {
                self.engine.set_scene_object(&native)?;
            }
            self.key = Some(key);
        }
        let previous = self.render.settings()?;
        let new_view = changed || self.camera != Some(camera) || previous.size != settings.size;
        self.engine.set_camera(Some(camera))?;
        self.camera = Some(camera);
        // HDR is a display choice. Keep the accumulation and the saved curve.
        let curve = if request.bool("hdrOutput") {
            "None"
        } else {
            request.str("toneMap")
        };
        let look = Look::new(curve, request.f32("exposure").into());
        // Detaching OIDN discards its full-size GPU filter. Keep it attached
        // and collect raw previews before automatic filtering can start.
        let oidn = request.bool("denoise").then(|| DenoiserOptions {
            backend: DENOISE_OIDN_WEBGPU,
            max_tile_size: 512,
            ..Default::default()
        });
        self.render.set_denoiser(oidn.clone())?;
        let filter_preview = oidn.is_some() && request.bool("denoisePreview");
        if !filter_preview {
            self.filtered_preview = None;
        }
        let scale = width.max(height).div_ceil(320);
        if new_view && scale > 1 && request.live && outputs.can_show() {
            let preview = RenderSettings {
                size: RenderSize::Fixed {
                    width: width.div_ceil(scale),
                    height: height.div_ceil(scale),
                },
                // Collect one sample below the automatic denoising threshold.
                max_samples: 2,
                batch_samples: false,
                ..settings.clone()
            };
            // MuTracer prepares every attached target on a scene change.
            // Keep them small during motion. Only filtered previews need a
            // separate handle, since each handle caches one OIDN image size.
            self.render.set_settings(preview.clone())?;
            let target = if filter_preview {
                if let Some(render) = &self.filtered_preview {
                    render.set_settings(preview)?;
                    render
                } else {
                    let render = Render::new(&self.engine, preview)?;
                    render.set_denoiser(oidn)?;
                    self.filtered_preview.insert(render)
                }
            } else {
                &self.render
            };
            self.engine.update()?;
            Self::preview(target, request, outputs, &look, scale, filter_preview)?;
            // m00d cancels a stale move once it has a picture. Avoid queuing
            // full-size GPU work just before that cancellation. Draft meshes
            // are replaced after 150 ms of inactivity in m00d's scene run.
            let grace = if scene.geometry.draft { 150 } else { 20 };
            let until = Instant::now() + Duration::from_millis(grace);
            while Instant::now() < until {
                if request.cancelled() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        } else if previous.size == settings.size && settings.max_samples < previous.max_samples {
            self.render.restart()?;
        }
        self.render.set_settings(settings)?;
        self.engine.update()?;
        // Small viewports use their first full-size update as the preview.
        let filter_first = filter_preview && request.live && scale == 1;
        self.follow(request, outputs, scene.geometry.draft, &look, filter_first)
    }

    fn preview(
        render: &Render,
        request: &Request,
        outputs: &mut Outputs,
        look: &Look,
        scale: u32,
        filter: bool,
    ) -> Result<()> {
        let mut reported = Instant::now();
        let mut collecting = false;
        while !request.cancelled() {
            if !collecting {
                match render.refine()? {
                    RenderStatus::Converging | RenderStatus::Finished => collecting = true,
                    RenderStatus::Error | RenderStatus::Idle => bail!("Viewport preview stopped"),
                    _ => {}
                }
            }
            // collect polls the pending batch without scheduling another.
            // If the GPU was busy at submission, retry refine next time.
            if collecting && render.collect()? {
                if render.samples() > 0 {
                    if filter && !filter_current(render, request)? {
                        return Ok(());
                    }
                    let suffix = write_frame(render, outputs, look, filter, scale)?;
                    outputs.partial(0., &format!("Viewport preview{suffix}"));
                    break;
                }
                collecting = false;
            }
            if reported.elapsed() >= Duration::from_millis(500) {
                outputs.progress(f32::NAN, "Preparing viewport");
                reported = Instant::now();
            }
            std::thread::sleep(Duration::from_micros(300));
        }
        Ok(())
    }

    fn follow(
        &self,
        request: &Request,
        outputs: &mut Outputs,
        draft: bool,
        look: &Look,
        filter_first: bool,
    ) -> Result<()> {
        let total = self.render.settings()?.max_samples;
        let denoise = request.bool("denoise");
        let filter_progress = denoise && request.bool("denoiseProgress");
        let prefix = if draft { "Draft · " } else { "" };
        let mut next = Instant::now();
        let mut reported = Instant::now();
        let mut shown = 0;
        let mut converging = false;
        while !request.cancelled() {
            // refine immediately queues the next batch, and read_pixels
            // drains it. Collect a due picture before submitting more work.
            if converging
                && Instant::now() >= next
                && outputs.can_show()
                && self.render.collect()?
            {
                let samples = self.render.samples();
                if samples > shown && samples < total {
                    let filter = filter_progress || (filter_first && shown == 0);
                    if filter && !filter_current(&self.render, request)? {
                        return Ok(());
                    }
                    let suffix = write_frame(&self.render, outputs, look, filter, 1)?;
                    outputs.partial(
                        samples as f32 / total as f32,
                        &format!("{prefix}{samples} / {total} samples{suffix}"),
                    );
                    shown = samples;
                    reported = Instant::now();
                    next = reported + Duration::from_millis(100);
                }
            }
            let state = self.render.refine()?;
            converging = state == RenderStatus::Converging;
            let samples = self.render.samples();
            let progress = samples as f32 / total as f32;
            let status = match state {
                RenderStatus::Error | RenderStatus::Idle => {
                    bail!(
                        "{}",
                        self.engine
                            .last_error()
                            .unwrap_or_else(|| format!("Render stopped ({state:?})"))
                    )
                }
                RenderStatus::Preparing => "Preparing scene".to_owned(),
                RenderStatus::Compiling => "Compiling shaders".to_owned(),
                RenderStatus::Denoising => "Denoising with OIDN".to_owned(),
                RenderStatus::Converging => format!("{prefix}{samples} / {total} samples"),
                RenderStatus::Finished => {
                    ensure!(
                        samples == total,
                        "Finished after {samples} of {total} samples"
                    );
                    if outputs.wait_writable() && !request.cancelled() {
                        let suffix = write_frame(&self.render, outputs, look, denoise, 1)?;
                        outputs.status = Some(format!("{prefix}{total} / {total} samples{suffix}"));
                    }
                    return Ok(());
                }
            };
            if reported.elapsed() >= Duration::from_millis(500) {
                outputs.progress(progress, &status);
                reported = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

// Pause sampling only for frames m00d is ready to display. A filter after
// every GPU batch would spend time denoising images nobody sees.
fn filter_current(render: &Render, request: &Request) -> Result<bool> {
    while !request.cancelled() {
        if render.denoise_current()? {
            return Ok(true);
        }
        if let Some(error) = render.denoise_report().and_then(|r| r.error) {
            bail!("OIDN: {error}");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(false)
}

// Only live previews are enlarged. All other frames are copied at native resolution.
fn write_frame(
    render: &Render,
    outputs: &mut Outputs,
    look: &Look,
    filtered: bool,
    scale: u32,
) -> Result<&'static str> {
    let (kind, suffix) = if filtered {
        // PixelKind::Denoised can fall back to raw HDR. Check every frame.
        let report = render.denoise_report().context("Missing OIDN result")?;
        if let Some(error) = report.error {
            bail!("OIDN: {error}");
        }
        ensure!(report.samples == render.samples(), "Stale OIDN result");
        (PixelKind::Denoised, " · OIDN")
    } else {
        (PixelKind::Hdr, "")
    };
    let image = render.read_pixels(kind)?;
    let out = outputs.images.first_mut().context("Output is in use")?;
    ensure!(
        image.width == out.width.div_ceil(scale)
            && image.height == out.height.div_ceil(scale)
            && image.data.len() == image.width as usize * image.height as usize * 4,
        "Unexpected readback size"
    );
    let scale = scale as usize;
    let stride = image.width as usize * 4;
    let row_len = out.width as usize * 4;
    out.pixels
        .par_chunks_mut(row_len * scale)
        .zip(image.data.par_chunks_exact(stride))
        .for_each(|(rows, input)| {
            let (row, repeats) = rows.split_at_mut(row_len);
            for (src, block) in input
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row.chunks_mut(4 * scale))
            {
                let [r, g, b] = look.of([src[0], src[1], src[2]]);
                for pixel in block.as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&[r, g, b, 1.]);
                }
            }
            for repeat in repeats.chunks_exact_mut(row_len) {
                repeat.copy_from_slice(row);
            }
        });
    Ok(suffix)
}
