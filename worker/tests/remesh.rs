//! Exercise the actual native shader cache without depending on GPU timing.
use mutracer_native::{
    api::{ConvergeOptions, Engine, PixelKind, Render, RenderSettings, RenderSize},
    scene_api::{Geometry, Mesh, OpenPbrMaterial, Scene},
};

// Two visible triangles. Adding off-screen triangles moves the material table
// within the attribute buffer without changing anything the camera sees.
fn scene(extra: u32) -> anyhow::Result<Scene> {
    let mut scene = Scene::new();
    let mut materials = Vec::new();
    for color in [[1., 0., 0.], [0., 1., 0.]] {
        let mut material = OpenPbrMaterial::default();
        material.values.emission = color;
        material.values.emission_strength = 1.;
        materials.push(scene.add_material(material)?);
    }
    let mut positions = Vec::new();
    let mut ids = Vec::new();
    for i in 0..2 + extra {
        let x = i as f32 - 0.5;
        positions.extend([x - 0.5, -1., -2., x + 0.5, -1., -2., x, 1., -2.]);
        ids.extend([i % 2; 3]);
    }
    let mut geometry = Geometry::new(positions, (0..ids.len() as u32).collect::<Vec<_>>());
    geometry.material_indices = ids.into();
    let mut mesh = Mesh::new(scene.add_geometry(geometry)?, materials[0]);
    mesh.materials = materials;
    scene.add_mesh(mesh)?;
    Ok(scene)
}

#[test]
fn changing_vertex_count_keeps_the_pipeline_and_reads_the_new_material_plane() -> anyhow::Result<()>
{
    let engine = Engine::new(Default::default())?;
    let render = Render::new(
        &engine,
        RenderSettings {
            size: RenderSize::Fixed {
                width: 64,
                height: 64,
            },
            max_samples: 1,
            bounces: 1,
            ..Default::default()
        },
    )?;
    let draw = |extra| -> anyhow::Result<_> {
        engine.set_scene_object(&scene(extra)?)?;
        engine.update()?;
        render.converge(ConvergeOptions::new(1))?;
        let image = render.read_pixels(PixelKind::Hdr)?;
        let at = |x: usize| {
            let offset = 4 * (32 * 64 + x);
            (image.data[offset], image.data[offset + 1])
        };
        let (red, green) = (at(13), at(51));
        assert!(red.0 > 0.9 && red.1 < 0.1, "left triangle {red:?}");
        assert!(green.1 > 0.9 && green.0 < 0.1, "right triangle {green:?}");
        Ok(engine.diagnostics())
    };
    let initial = draw(0)?;
    assert!(initial.compilations_started > 0);
    for extra in [3, 1, 0] {
        let after = draw(extra)?;
        assert_eq!(after.compilations_started, initial.compilations_started);
        assert!(after.pipeline_cache_hits > initial.pipeline_cache_hits);
    }
    Ok(())
}
