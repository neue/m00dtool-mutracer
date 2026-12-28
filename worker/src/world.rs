//! Convert m00d's left-handed scene to MuTracer's right-handed OpenPBR scene.
use crate::m00d_worker::{self as host, LightKind};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use mutracer_native::{api::Camera, scene_api::*};
use std::f32::consts::{FRAC_PI_2, PI};

// Keep the objects close to the origin and at a scale suitable for ray offsets.
#[derive(Clone, Copy)]
pub struct Space {
    center: [f64; 3],
    scale: f32,
}

fn direction([x, y, z]: [f64; 3]) -> Vec3 {
    Vec3::new(x as f32, y as f32, -z as f32)
}

impl Space {
    pub fn new(g: &host::Geometry) -> Self {
        Self {
            center: g.center,
            scale: (2.0 / g.radius.max(1e-6)) as f32,
        }
    }

    fn point(self, p: [f64; 3]) -> Vec3 {
        direction(std::array::from_fn(|i| p[i] - self.center[i])) * self.scale
    }

    pub fn camera(self, c: &host::Camera, width: u32, height: u32) -> Camera {
        let half = c.half_width as f32;
        let aspect = height as f32 / width as f32;
        let x = half * self.scale;
        let y = x * aspect;
        let forward = direction(c.forward);
        // A parallel lens can move back along its axis without changing framing.
        let origin = if c.parallel {
            self.point(c.target) - forward * (self.point(c.target).length() + 10.)
        } else {
            self.point(c.position)
        };
        Camera {
            projection: u32::from(c.parallel),
            fov: if c.parallel {
                45.
            } else {
                (2. * (half * aspect).atan()).to_degrees()
            },
            near_clip: 0.0001,
            far_clip: origin.length() + 10000.,
            left: -x,
            right: x,
            bottom: -y,
            top: y,
            world_matrix: Mat4::from_cols(
                direction(c.right).extend(0.),
                direction(c.up).extend(0.),
                (-forward).extend(0.),
                origin.extend(1.),
            )
            .to_cols_array(),
            f_stop: self.f_stop(c, half * aspect),
            focus_distance: c.distance as f32 * self.scale,
            ..Default::default()
        }
    }

    /// The f-stop that opens MuTracer's lens as wide as the scene's camera has its own, or 0,
    /// which is no lens, for a pinhole and for a parallel view. MuTracer has no width for its
    /// lens: it makes one of the f-stop and a focal length, which it has from the angle seen
    /// (`tan` of half of it, up and down) on its sensor, 24 mm high, a unit being a metre.
    fn f_stop(self, c: &host::Camera, tan: f32) -> f32 {
        let radius = c.lens_radius as f32 * self.scale;
        if c.parallel || radius <= 0. {
            return 0.;
        }
        let focal = 0.5 * Camera::default().sensor_height / tan;
        focal / (2. * radius) / 1000.
    }

    fn material(self, m: &host::Material) -> Result<OpenPbrMaterial> {
        let mut material = OpenPbrMaterial::default();
        let v = &mut material.values;
        v.color = m.color;
        v.roughness = m.roughness;
        v.metalness = m.metallic;
        v.ior = m.ior.max(1.);
        v.transmission = m.transmission;
        v.layers.transmission_color = m.color;
        v.layers.transmission_depth = 100. * self.scale;
        v.layers.specular_weight = m.specular;
        v.layers.coat_weight = m.coat;
        v.layers.coat_roughness = m.coat_roughness;
        v.layers.subsurface_weight = m.subsurface;
        v.layers.subsurface_color = m.subsurface_color;
        v.layers.subsurface_radius = m.subsurface_radius * self.scale;
        v.layers.subsurface_radius_scale = [1.; 3];
        // Emission already includes the emitter's share in blended faces.
        v.emission_strength = m.emission.into_iter().fold(0., f32::max);
        if v.emission_strength > 0. {
            v.emission = m.emission.map(|c| c / v.emission_strength);
        }
        if m.subsurface_anisotropy != 0. {
            // MT_MAT_SUBSURFACE_ANISOTROPY in mutracer-material-properties.h
            material.set_float(21, [m.subsurface_anisotropy, 0., 0.])?;
        }
        Ok(material)
    }

    fn light(self, l: &host::Light) -> Light {
        let mut transform = Mat4::from_cols(
            direction(l.x).extend(0.),
            direction(l.y).extend(0.),
            (-direction(l.z)).extend(0.),
            self.point(l.position).extend(1.),
        );
        match l.kind {
            LightKind::Sun { angle } if angle > 0.01 => {
                // A distant disk subtends the sun's cone. Its projected solid
                // angle is pi sin²(angle), so irradiance stays fixed as it grows.
                let a = (angle.min(60.) as f32).to_radians();
                let distance = 500.;
                transform.w_axis = (-direction(l.z) * distance).extend(1.);
                Light::Disk {
                    color: l.light.map(|v| v as f32),
                    intensity: 1. / (PI * a.sin().powi(2)),
                    radius: distance * a.tan(),
                    normalize: false,
                    transform,
                }
            }
            LightKind::Sun { .. } => Light::Directional {
                color: l.light.map(|v| v as f32),
                intensity: 1.,
                transform,
            },
            LightKind::Point { radius, radiance } => Light::Sphere {
                color: radiance.map(|v| v as f32),
                intensity: 1.,
                radius: radius as f32 * self.scale,
                transform,
            },
            LightKind::Area { half, radiance } => Light::Rect {
                color: radiance.map(|v| v as f32),
                intensity: 1.,
                width: 2. * half[0] as f32 * self.scale,
                height: 2. * half[1] as f32 * self.scale,
                spread: 1.,
                transform,
                texture: None,
            },
        }
    }

    pub fn build(self, source: &host::Scene, sky: [f32; 3], reuse_hdri: bool) -> Result<Scene> {
        let mut scene = Scene::new();
        let g = &source.geometry;
        ensure!(
            !g.triangles.is_empty() && !g.materials.is_empty(),
            "The scene has no faces"
        );
        let materials = g
            .materials
            .iter()
            .map(|m| Ok(scene.add_material(self.material(m)?)?))
            .collect::<Result<Vec<_>>>()?;

        // m00d supplies normals per corner and materials per face. Split
        // vertices to keep both, reversing the winding after reflecting Z.
        // Each native geometry is limited to four million vertices.
        const CHUNK: usize = 1_000_000;
        for (chunk, triangles) in g.triangles.chunks(CHUNK).enumerate() {
            let mut positions = Vec::with_capacity(9 * triangles.len());
            let mut normals = Vec::with_capacity(9 * triangles.len());
            let mut indices = Vec::with_capacity(3 * triangles.len());
            for (local, tri) in triangles.iter().enumerate() {
                let face = chunk * CHUNK + local;
                let material = g.material[face];
                ensure!(
                    (material as usize) < materials.len(),
                    "Invalid face material"
                );
                for i in [0, 2, 1] {
                    let p = g
                        .positions
                        .get(tri[i] as usize)
                        .ok_or_else(|| anyhow::anyhow!("Invalid vertex index"))?;
                    positions.extend(self.point(p.map(f64::from)).to_array());
                    let [x, y, z] = g.normals[face][i];
                    normals.extend([x, y, -z]);
                    indices.push(material);
                }
            }
            let mut geo = Geometry::new(positions, (0..indices.len() as u32).collect::<Vec<_>>());
            geo.normals = normals.into();
            if materials.len() > 1 {
                geo.material_indices = indices.into();
            }
            let mut mesh = Mesh::new(scene.add_geometry(geo)?, materials[0]);
            if materials.len() > 1 {
                mesh.materials.clone_from(&materials);
            }
            scene.add_mesh(mesh)?;
        }
        if let Some((lowest, color)) = g.lowest.zip(source.floor) {
            let y = (lowest - self.center[1]) as f32 * self.scale;
            let r = 2000.;
            let floor = Geometry::new(
                vec![-r, y, -r, -r, y, r, r, y, r, r, y, -r],
                vec![0, 1, 2, 0, 2, 3],
            );
            let mut matte = OpenPbrMaterial::default();
            matte.values.color = color.map(|v| v as f32);
            matte.values.roughness = 1.;
            matte.values.layers.specular_weight = 0.;
            let floor = Mesh::new(scene.add_geometry(floor)?, scene.add_material(matte)?);
            scene.add_mesh(floor)?;
        }
        for light in &source.lights {
            scene.add_light(self.light(light))?;
        }
        environment(&mut scene, &source.environment, sky, reuse_hdri)?;
        Ok(scene)
    }
}

fn environment(
    scene: &mut Scene,
    env: &host::Environment,
    sky: [f32; 3],
    reuse_hdri: bool,
) -> Result<()> {
    let (width, height, mut pixels) = match &env.image {
        // Keep the same texture roles in the descriptor. The native host
        // binds the previously published textures in place of this pixel.
        Some(_) if reuse_hdri => (1, 1, vec![0., 0., 0., 1.]),
        Some(image) => (image.width, image.height, image.pixels.to_vec()),
        None => (16, 8, [sky[0], sky[1], sky[2], 1.].repeat(16 * 8)),
    };
    // Environment radiance comes from premultiplied RGB. A transparent
    // texel supplies no light, but the resulting sky is always opaque.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        for c in &mut pixel[..3] {
            *c = if c.is_finite() { c.max(0.) } else { 0. };
        }
        pixel[3] = 1.;
    }
    let texture = scene.add_texture(Texture {
        pixels: TexturePixels::Rgba32F(pixels.into()),
        width,
        height,
        uv: 0,
        scale: [1.; 2],
        offset: [0.; 2],
        wrap: [0; 2],
        flip_y: false,
        udim: false,
    })?;
    scene.set_environment(Environment {
        texture: Some(texture),
        background: Some(texture),
        ..Default::default()
    })?;
    // MuTracer places the centre at +X. m00d's front (+Z) became -Z.
    let rotation = FRAC_PI_2 + (env.turn as f32).to_radians();
    let intensity = env.strength.max(0.) as f32;
    scene.set_environment_settings(EnvironmentSettings {
        intensity,
        rotation,
        background_intensity: intensity,
        background_rotation: rotation,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRONT: host::Camera = host::Camera {
        position: [0., 0., -900.],
        right: [1., 0., 0.],
        up: [0., 1., 0.],
        forward: [0., 0., 1.],
        target: [0.; 3],
        distance: 900.,
        half_width: 0.5,
        parallel: false,
        lens_radius: 0.,
    };

    /// MuTracer's lens, by its own sum (`cameraApertureRadius`): how wide it is open, in units.
    fn radius(camera: &Camera) -> f32 {
        let focal = 0.5 * camera.sensor_height * camera.zoom / (camera.fov.to_radians() / 2.).tan();
        focal / (2. * camera.f_stop) / 1000. / camera.meters_per_unit
    }

    #[test]
    fn the_lens_is_the_scenes() {
        let space = Space { center: [0.; 3], scale: 0.01 };
        // A pinhole has none, and neither has a parallel view.
        assert_eq!(space.camera(&FRONT, 200, 100).f_stop, 0.);
        let open = host::Camera { lens_radius: 12.5, ..FRONT };
        assert_eq!(space.camera(&host::Camera { parallel: true, ..open }, 200, 100).f_stop, 0.);
        // One that is open is as wide, as many times smaller, and sharp as far ahead.
        for size in [(200, 100), (100, 200)] {
            let seen = space.camera(&open, size.0, size.1);
            assert!((radius(&seen) - 0.125).abs() < 1e-6, "{}", radius(&seen));
            assert_eq!(seen.focus_distance, 9.);
        }
    }
}
