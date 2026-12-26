//! m00d API 1 renderer using MuTracer's native wgpu engine and oidn-webgpu.
mod look;
mod m00d_worker;
mod world;

use anyhow::{Context, Result, bail, ensure};
use look::Look;
use m00d_worker::{Light, Outputs, Request, Scene};
use mutracer_native::api::{
    DENOISE_OIDN_WEBGPU, DenoiserOptions, Engine, PixelKind, Render, RenderSettings, RenderSize,
    RenderStatus,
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

struct Session {
    engine: Engine,
    render: Render,
    preview: Option<Render>,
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
        let index = pool.iter().position(|s| s.key.as_ref() == Some(&key));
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
                preview: None,
                key: None,
            }
        }
    };
    // Discard on failure, including terminal device loss. Cancellation leaves
    // the engine usable, with no further batches submitted until requested.
    if !request.cancelled() {
        session.prepare(&scene, key, settings, request.bool("denoise"))?;
        session.follow(request, outputs, scene.geometry.draft)?;
    }
    idle.lock().unwrap().push(session);
    Ok(())
}

impl Session {
    fn prepare(
        &mut self,
        scene: &Scene,
        key: WorldKey,
        settings: RenderSettings,
        denoise: bool,
    ) -> Result<()> {
        let space = Space::new(&scene.geometry);
        let RenderSize::Fixed { width, height } = settings.size else {
            unreachable!()
        };
        if self.key.as_ref() != Some(&key) {
            let native = space.build(scene, key.sky)?;
            self.engine.set_scene_object(&native)?;
            self.key = Some(key);
        }
        self.engine
            .set_camera(Some(space.camera(&scene.camera, width, height)))?;
        if settings.max_samples < self.render.settings()?.max_samples {
            self.render.restart()?;
        }
        self.render.set_settings(settings)?;
        self.render.set_denoiser(denoise.then(|| DenoiserOptions {
            backend: DENOISE_OIDN_WEBGPU,
            max_tile_size: 512,
            ..Default::default()
        }))?;
        self.engine.update()?;
        Ok(())
    }

    // While orbiting, m00d can cancel as soon as it sees a picture. Trace one
    // smaller sample on the same prepared scene before submitting a large frame.
    fn preview(&mut self, request: &Request, outputs: &mut Outputs, look: &Look) -> Result<()> {
        let output = &outputs.images[0];
        let scale = output.width.max(output.height).div_ceil(512);
        if scale == 1 || self.render.samples() > 0 || request.cancelled() {
            return Ok(());
        }
        let settings = RenderSettings {
            size: RenderSize::Fixed {
                width: output.width.div_ceil(scale),
                height: output.height.div_ceil(scale),
            },
            max_samples: 1,
            ..self.render.settings()?
        };
        let preview = match &self.preview {
            Some(p) => {
                p.set_settings(settings)?;
                p
            }
            None => self.preview.insert(Render::new(&self.engine, settings)?),
        };
        let mut reported = Instant::now();
        while !request.cancelled() {
            match preview.refine()? {
                RenderStatus::Finished => {
                    write(preview, outputs, look, PixelKind::Hdr, scale)?;
                    outputs.partial(0., "Viewport preview");
                    break;
                }
                RenderStatus::Error | RenderStatus::Idle => break,
                _ => {}
            }
            if reported.elapsed() >= Duration::from_millis(500) {
                outputs.progress(f32::NAN, "Preparing viewport");
                reported = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    fn follow(&mut self, request: &Request, outputs: &mut Outputs, draft: bool) -> Result<()> {
        let look = Look::new(request.str("toneMap"), request.f32("exposure").into());
        if request.live && outputs.can_show() {
            self.preview(request, outputs, &look)?;
        }
        let total = self.render.settings()?.max_samples;
        let prefix = if draft { "Draft · " } else { "" };
        let mut next = Instant::now();
        let mut reported = Instant::now();
        let mut shown = 0;
        while !request.cancelled() {
            let state = self.render.refine()?;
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
                    let (kind, suffix) = if request.bool("denoise") {
                        // PixelKind::Denoised can fall back to raw HDR. Require
                        // confirmation that OIDN filtered the final accumulation.
                        let report = self
                            .render
                            .denoise_report()
                            .context("Missing OIDN result")?;
                        if let Some(error) = report.error {
                            bail!("OIDN: {error}");
                        }
                        ensure!(report.samples == total, "Stale OIDN result");
                        (PixelKind::Denoised, " · OIDN")
                    } else {
                        (PixelKind::Hdr, "")
                    };
                    if outputs.wait_writable() && !request.cancelled() {
                        write(&self.render, outputs, &look, kind, 1)?;
                        outputs.status = Some(format!("{prefix}{total} / {total} samples{suffix}"));
                    }
                    return Ok(());
                }
            };
            if state == RenderStatus::Converging
                && samples > shown
                && Instant::now() >= next
                && outputs.can_show()
            {
                write(&self.render, outputs, &look, PixelKind::Hdr, 1)?;
                outputs.partial(progress, &status);
                shown = samples;
                reported = Instant::now();
                next = reported + Duration::from_millis(100);
            } else if reported.elapsed() >= Duration::from_millis(500) {
                outputs.progress(progress, &status);
                reported = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

// Only live previews are enlarged. All other frames are copied at native resolution.
fn write(
    render: &Render,
    outputs: &mut Outputs,
    look: &Look,
    kind: PixelKind,
    scale: u32,
) -> Result<()> {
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
    out.pixels
        .par_chunks_exact_mut(out.width as usize * 4)
        .enumerate()
        .for_each(|(y, row)| {
            let start = (y / scale) * stride;
            let input = &image.data[start..start + stride];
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
        });
    Ok(())
}
