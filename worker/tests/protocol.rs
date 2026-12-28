//! The worker as m00d has it: started, sent requests with their pictures and triangles in shared
//! memory, and read. It draws with the machine's GPU.
#![cfg(unix)]

mod driver;

use std::process::Command;

use driver::{Segment, Tables, Worker};
use serde_json::{Value, json};

fn start() -> Worker {
    let command = Command::new(env!("CARGO_BIN_EXE_m00dtool-mutracer-worker"));
    let worker = Worker::start(
        command,
        &["progress", "cancel", "release", "concurrent", "partial"],
    );
    let features = worker.hello["features"].as_array().unwrap();
    assert!(
        features.contains(&json!("partial")) && worker.hello["at_once"] == 2,
        "{}",
        worker.hello
    );
    worker
}

/// A ball of 100 in radius, `around` faces about its middle.
fn ball(around: u32) -> Tables {
    let down = around / 2;
    let at = |x: u32, y: u32| {
        let (turn, tilt) = (
            x as f32 / around as f32 * std::f32::consts::TAU,
            y as f32 / down as f32 * std::f32::consts::PI,
        );
        [tilt.sin() * turn.sin(), tilt.cos(), tilt.sin() * turn.cos()]
    };
    let (mut positions, mut triangles, mut normals) = (Vec::new(), Vec::new(), Vec::new());
    for y in 0..down {
        for x in 0..around {
            let corners = [at(x, y), at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)];
            let first = positions.len() as u32;
            positions.extend(corners.map(|p| p.map(|c| c * 100.0)));
            // At the poles two corners are one, and one of the two triangles is none.
            for (index, triangle) in [[0, 2, 1], [0, 3, 2]].into_iter().enumerate() {
                if (index == 0 && y == 0) || (index == 1 && y + 1 == down) {
                    continue;
                }
                triangles.push(triangle.map(|corner| first + corner));
                normals.push(
                    <[f32; 9]>::try_from(triangle.map(|c| corners[c as usize]).as_flattened())
                        .unwrap(),
                );
            }
        }
    }
    let mut tables = Tables::default();
    tables.floats("positions", &positions);
    tables.indices("triangles", &triangles);
    tables.floats("normals", &normals);
    tables.indices("material", &vec![[0]; triangles.len()]);
    // A matte, of no reflection.
    let mut material = [0.0; 20];
    material[..4].copy_from_slice(&[0.8, 0.8, 0.8, 0.5]);
    material[6] = 1.5;
    tables.floats("materials", &[material]);
    tables
}

/// The ball in white light from the right, looked at from the front.
struct Shot {
    tables: Tables,
    geometry: Segment,
    output: Segment,
    size: (u32, u32),
}

impl Shot {
    fn new(size: (u32, u32), around: u32) -> Self {
        let tables = ball(around);
        let geometry = Segment::holding(&tables.bytes);
        let output = Segment::new((size.0 * size.1 * 16) as usize);
        Self {
            tables,
            geometry,
            output,
            size,
        }
    }

    fn request(&self, id: u64, samples: u32, live: bool) -> Value {
        let mut geometry = self.tables.layout.clone();
        let said = json!({
            "shm": self.geometry.name, "key": "ball", "bytes": self.tables.bytes.len(),
            "draft": false, "bounds": { "center": [0, 0, 0], "radius": 100.0 }, "lowest": -100.0,
        });
        geometry.extend(said.as_object().unwrap().clone());
        json!({
            "id": id, "node": "render", "scale": 1.0, "domain": "Linear",
            "params": {
                "canvasWidth": 0, "canvasHeight": 0, "samples": samples, "bounces": 4, "detail": "Medium",
                "denoise": false, "backgroundColor": [0.1, 0.1, 0.1, 1.0], "toneMap": "None",
                "exposure": 0.0,
            },
            "inputs": [],
            "outputs": [{
                "name": "image", "shm": self.output.name,
                "width": self.size.0, "height": self.size.1,
            }],
            "live": live,
            "scene": {
                "name": "scene", "canvas": [self.size.0, self.size.1],
                "camera": camera(0.0),
                "lights": [{
                    "kind": "sun", "position": [0, 0, 0], "x": [0, 0, 1], "y": [0, 1, 0],
                    "z": [-1, 0, 0], "light": [2, 2, 2], "angle": 1.0,
                }],
                "floor": null,
                "environment": { "strength": 1.0, "turn": 0.0 },
                "geometry": geometry,
            },
        })
    }

    fn pixel(&self, pixels: &[f32], x: f32, y: f32) -> [f32; 4] {
        let (width, height) = (self.size.0 as f32, self.size.1 as f32);
        let at = ((y * height) as usize * self.size.0 as usize + (x * width) as usize) * 4;
        pixels[at..at + 4].try_into().unwrap()
    }
}

/// From the front, turned about the ball by some degrees.
fn camera(turn: f64) -> Value {
    let (sin, cos) = turn.to_radians().sin_cos();
    json!({
        "position": [-400.0 * sin, 0, -400.0 * cos], "right": [cos, 0, -sin], "up": [0, 1, 0],
        "forward": [sin, 0, cos], "target": [0, 0, 0], "distance": 400.0, "half_width": 0.36,
        "parallel": false, "lens_radius": 0.0,
    })
}

#[test]
fn renders_progressively_and_filters_the_last_sample() {
    let mut worker = start();
    let shot = Shot::new((160, 120), 48);
    worker.send(&shot.request(1, 32, false));
    let mut last = 0.;
    loop {
        let line = worker.next();
        if line.get("ok").is_some() {
            assert_eq!(line["ok"], true, "{line}");
            break;
        }
        if line["partial"] == true {
            let p = line["progress"].as_f64().unwrap();
            assert!(p > last && p <= 1.);
            last = p;
            assert!(
                shot.output
                    .floats()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[3] == 1.)
            );
            worker.send(&json!({"taken":1}));
        }
    }
    assert!(last > 0.);
    let raw = shot.output.floats();
    let lit = shot.pixel(&raw, 0.7, 0.5)[0];
    let dark = shot.pixel(&raw, 0.3, 0.5)[0];
    let sky = shot.pixel(&raw, 0.02, 0.02)[0];
    assert!(
        (sky - 0.1).abs() < 0.002 && lit > dark + 0.12,
        "{lit} {dark} {sky}"
    );

    let mut denoise = shot.request(2, 32, false);
    denoise["params"]["denoise"] = json!(true);
    worker.send(&denoise);
    let reply = worker.reply(2);
    assert_eq!(reply["status"], "32 / 32 samples · OIDN", "{reply}");
    let filtered = shot.output.floats();
    assert!(filtered.iter().all(|v| v.is_finite()));
    assert_ne!(filtered, raw);
    assert!(shot.pixel(&filtered, 0.7, 0.5)[0] > dark + 0.12);

    let mut brighter = shot.request(3, 32, false);
    brighter["params"]["exposure"] = json!(1.);
    worker.send(&brighter);
    assert_eq!(worker.reply(3)["ok"], true);
    for (a, b) in raw
        .as_chunks::<4>()
        .0
        .iter()
        .zip(shot.output.floats().as_chunks::<4>().0.iter())
    {
        assert_eq!([a[0] * 2., a[1] * 2., a[2] * 2., 1.], *b);
    }
}

#[test]
fn hdr_bypasses_the_saved_curve_on_live_and_denoised_frames() {
    let mut worker = start();
    let shot = Shot::new((384, 256), 32);
    let mut request = shot.request(1, 16, true);
    request["params"]["toneMap"] = json!("Neutral");
    request["params"]["hdrOutput"] = json!(true);
    request["params"]["exposure"] = json!(1.);
    request["params"]["denoise"] = json!(true);
    // A 0.1 sky at 20x intensity, then one stop of exposure, gives 4.
    request["scene"]["environment"]["strength"] = json!(20.);
    worker.send(&request);
    let mut preview = false;
    let mut progress = false;
    loop {
        let line = worker.next();
        if line["partial"] == true {
            let sky = shot.pixel(&shot.output.floats(), 0.02, 0.02);
            assert!((sky[0] - 4.).abs() < 0.01, "{line} {sky:?}");
            if line["status"] == "Viewport preview" {
                preview = true;
            } else {
                progress = true;
            }
            worker.send(&json!({"taken":1}));
        } else if line.get("ok").is_some() {
            assert_eq!(line["status"], "16 / 16 samples · OIDN", "{line}");
            break;
        }
    }
    assert!(preview && progress);
    let hdr = shot.output.floats();
    assert!(shot.pixel(&hdr, 0.02, 0.02)[0] > 3.);

    request["id"] = json!(2);
    request["params"]["hdrOutput"] = json!(false);
    worker.send(&request);
    assert_eq!(worker.reply(2)["ok"], true);
    assert!(shot.output.floats().iter().all(|v| (0.0..=1.0).contains(v)));

    // Existing graphs with Tone Map set to None keep the same output.
    request["id"] = json!(3);
    request["params"]
        .as_object_mut()
        .unwrap()
        .remove("hdrOutput");
    request["params"]["toneMap"] = json!("None");
    worker.send(&request);
    assert_eq!(worker.reply(3)["ok"], true);
    assert!(hdr == shot.output.floats());
}

#[test]
fn cancel_then_change_to_a_parallel_camera() {
    let mut worker = start();
    let shot = Shot::new((515, 515), 32);
    worker.send(&shot.request(1, 16384, true));
    loop {
        let line = worker.next();
        assert!(line.get("ok").is_none(), "{line}");
        if line["partial"] == true {
            assert_eq!(line["status"], "Viewport preview");
            assert!(
                shot.output
                    .floats()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[3] == 1.)
            );
            worker.send(&json!({"cancel":1}));
            worker.send(&json!({"taken":1}));
            break;
        }
    }
    assert_eq!(worker.reply(1)["cancelled"], true);
    let mut next = shot.request(2, 8, true);
    next["scene"]["camera"] = camera(-90.);
    next["scene"]["camera"]["parallel"] = json!(true);
    next["scene"]["camera"]["half_width"] = json!(200.);
    worker.send(&next);
    let reply = worker.reply(2);
    assert_eq!(reply["ok"], true, "{reply}");
    let out = shot.output.floats();
    let center = shot.pixel(&out, 0.5, 0.5)[0];
    let outside = shot.pixel(&out, 0.77, 0.5)[0];
    assert!(
        center > 0.3 && (outside - 0.1).abs() < 0.002,
        "{center} {outside}"
    );
}

#[test]
fn a_lens_blurs_what_is_off_its_focus() {
    let mut worker = start();
    let shot = Shot::new((160, 120), 48);
    // Just right of the ball's outline, on the side the light is from.
    let mut beside = |id: u64, radius: f64, distance: f64| {
        let mut request = shot.request(id, 64, false);
        request["scene"]["camera"]["lens_radius"] = json!(radius);
        request["scene"]["camera"]["distance"] = json!(distance);
        worker.send(&request);
        let reply = worker.reply(id);
        assert_eq!(reply["ok"], true, "{reply}");
        shot.pixel(&shot.output.floats(), 0.93, 0.5)[0]
    };
    let pinhole = beside(1, 0.0, 400.0);
    assert!((pinhole - 0.1).abs() < 0.002, "{pinhole}");
    // Focused on the ball the lens leaves its outline where it was.
    let sharp = beside(2, 15.0, 400.0);
    assert!((sharp - 0.1).abs() < 0.01, "{sharp}");
    // Focused well in front of it, the ball is spread over the sky beside it.
    let soft = beside(3, 15.0, 50.0);
    assert!(soft > 0.15, "{soft}");
}

#[test]
fn settling_after_a_preview_matches_a_direct_oidn_render() {
    // Odd dimensions exercise both clipped edges of the enlarged preview.
    let shot = Shot::new((643, 359), 48);
    let mut request = shot.request(1, 4, true);
    request["params"]["denoise"] = json!(true);
    let mut live = start();
    live.send(&request);
    loop {
        let line = live.next();
        assert!(line.get("ok").is_none(), "{line}");
        if line["partial"] == true {
            assert_eq!(line["status"], "Viewport preview");
            let pixels = shot.output.floats();
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 1.));
            let rows = pixels.as_chunks::<{ 643 * 4 }>().0;
            assert!(
                rows.chunks(3)
                    .all(|block| block.iter().all(|row| row == &block[0]))
            );
            live.send(&json!({"taken":1}));
            break;
        }
    }
    assert_eq!(live.reply(1)["status"], "4 / 4 samples · OIDN");
    let settled = shot.output.floats();
    live.close();

    let mut direct = start();
    request["live"] = json!(false);
    direct.send(&request);
    assert_eq!(direct.reply(1)["status"], "4 / 4 samples · OIDN");
    assert!(
        settled == shot.output.floats(),
        "preview affected final pixels"
    );
}

#[test]
fn preview_and_progress_can_be_filtered_independently() {
    let mut worker = start();
    let shot = Shot::new((384, 256), 48);
    let mut reference = None;
    for (i, (master, preview, progress)) in [
        (true, false, false),
        (true, true, false),
        (true, true, true),
        (true, false, true),
        (false, true, true),
    ]
    .into_iter()
    .enumerate()
    {
        let id = i as u64 + 1;
        let mut request = shot.request(id, 16, true);
        // Force a fresh preview of identical geometry for pixel comparisons.
        request["scene"]["geometry"]["key"] = json!(id.to_string());
        request["params"]["denoise"] = json!(master);
        request["params"]["denoisePreview"] = json!(preview);
        request["params"]["denoiseProgress"] = json!(progress);
        worker.send(&request);
        let mut saw_preview = false;
        let mut saw_progress = false;
        loop {
            let line = worker.next();
            let status = line["status"].as_str().unwrap_or_default();
            let filtered = status.ends_with(" · OIDN");
            if line["partial"] == true {
                if status.starts_with("Viewport preview") {
                    assert_eq!(filtered, master && preview, "{line}");
                    saw_preview = true;
                } else {
                    assert_eq!(filtered, master && progress, "{line}");
                    saw_progress = true;
                }
                worker.send(&json!({"taken":id}));
            } else if line.get("ok").is_some() {
                assert_eq!(line["ok"], true, "{line}");
                assert_eq!(filtered, master, "{line}");
                assert!(saw_preview && saw_progress);
                break;
            }
        }
        let pixels = shot.output.floats();
        let expected = reference.get_or_insert_with(|| pixels.clone());
        assert_eq!(
            *expected == pixels,
            master,
            "unexpected final pixels for {id}"
        );
    }
}

#[test]
fn remeshing_reuses_the_panorama_and_refreshes_changed_lighting() {
    let shots = [Shot::new((128, 96), 32), Shot::new((128, 96), 48)];
    let mut worker = start();
    let mut pixels = vec![[0.05_f32, 0.1, 0.15, 1.]; 64 * 32];
    pixels[14 * 64 + 24] = [800., 150., 10., 1.];
    let warm = Segment::holding(bytemuck::cast_slice(&pixels));
    let cool = Segment::holding(bytemuck::cast_slice(&[[0.1_f32, 0.3, 0.9, 1.]; 64 * 32]));
    // Compare every cached result with an independent first upload. A strong
    // local light in the map exercises the sampling CDF as well as the sky.
    for (i, (map, strength, turn)) in [
        (Some((&warm, "warm")), 1.0, 0.0),
        (Some((&warm, "warm")), 1.0, 0.0),
        (Some((&warm, "warm")), 1.0, 90.0),
        (Some((&cool, "cool")), 1.0, 90.0),
        (Some((&cool, "cool")), 0.25, 90.0),
        (Some((&cool, "cool")), 0.25, 0.0),
        (None, 0.25, 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        let id = i as u64 + 1;
        let shot = &shots[i % 2];
        let mut request = shot.request(id, 8, false);
        request["scene"]["geometry"]["key"] = json!(format!("mesh-{}", i % 2));
        let env = &mut request["scene"]["environment"];
        env["strength"] = json!(strength);
        env["turn"] = json!(turn);
        if let Some((map, key)) = map {
            env["image"] = json!({"shm":map.name,"key":key,"width":64,"height":32});
        }
        worker.send(&request);
        let reply = worker.reply(id);
        assert_eq!(reply["ok"], true, "{reply}");
        let reused = shot.output.floats();
        let mut fresh = start();
        fresh.send(&request);
        let reply = fresh.reply(id);
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(
            reused == shot.output.floats(),
            "lighting differed on move {id}"
        );
    }
}

#[test]
fn panorama_follows_the_modeller_turn() {
    let mut worker = start();
    let shot = Shot::new((128, 96), 32);
    let mut pixels = Vec::new();
    for y in 0..32 {
        for x in 0..64 {
            pixels.extend([x as f32 / 64., y as f32 / 32., 0.125, 1.]);
        }
    }
    let map = Segment::holding(bytemuck::cast_slice(&pixels));
    for (id, turn) in [(1, 0.), (2, 90.)] {
        let mut request = shot.request(id, 4, false);
        request["scene"]["environment"] = json!({
            "strength":2.0, "turn":turn,
            "image":{"shm":map.name,"key":"ramp","width":64,"height":32}
        });
        worker.send(&request);
        let reply = worker.reply(id);
        assert_eq!(reply["ok"], true, "{reply}");
        let out = shot.output.floats();
        let left = shot.pixel(&out, 0.02, 0.02);
        let right = shot.pixel(&out, 0.98, 0.02);
        let expected = 1. + turn as f32 / 180.;
        assert!(
            left[0] < expected
                && right[0] > expected
                && left[1] < 1.
                && (left[2] - 0.25).abs() < 0.002,
            "{turn}: {left:?} {right:?}"
        );
    }
}

#[test]
fn independent_viewport_finishes_while_a_node_awaits_acknowledgment() {
    let mut worker = start();
    let slow = Shot::new((256, 192), 48);
    let fast = Shot::new((64, 64), 48);
    worker.send(&slow.request(1, 16384, false));
    loop {
        let line = worker.next();
        assert!(line.get("ok").is_none(), "{line}");
        if line["partial"] == true {
            break;
        }
    }
    let held = slow.output.floats();
    let mut live = fast.request(2, 8, true);
    live["scene"]["environment"]["strength"] = json!(0.);
    let light = &mut live["scene"]["lights"][0];
    light["kind"] = json!("point");
    light["position"] = json!([0, 0, -300]);
    light["radius"] = json!(20.);
    light["radiance"] = json!([200, 200, 200]);
    worker.send(&live);
    loop {
        let line = worker.next();
        if line["partial"] == true {
            assert_eq!(line["id"], 2);
            worker.send(&json!({"taken":2}));
        }
        if line.get("ok").is_some() {
            assert_eq!(line["id"], 2, "{line}");
            assert_eq!(line["ok"], true, "{line}");
            break;
        }
    }
    assert_eq!(held, slow.output.floats());
    let image = fast.output.floats();
    assert!(fast.pixel(&image, 0.5, 0.5)[0] > 0.1);
    assert_eq!(fast.pixel(&image, 0.02, 0.02)[0], 0.);
    worker.send(&json!({"cancel":1}));
    worker.send(&json!({"taken":1}));
    assert_eq!(worker.reply(1)["cancelled"], true);
}

/// Worker-only latency from request to the first picture of each move.
/// Keep the display size fixed and alternate meshes to change the vertex count.
#[test]
#[ignore = "interactive Metal/Vulkan timing"]
fn viewport_latency() {
    use std::time::{Duration, Instant};
    let mut worker = start();
    let mut id = 0;
    for side in [768, 1024] {
        let shots = [Shot::new((side, side), 108), Shot::new((side, side), 110)];
        for (moving_mesh, filtered) in [(false, false), (true, false), (false, true), (true, true)]
        {
            let mut times = Vec::new();
            for i in 0..28 {
                id += 1;
                let index = if moving_mesh { i % 2 } else { 0 };
                let mut req = shots[index].request(id, 64, true);
                req["params"]["denoise"] = json!(true);
                req["params"]["denoisePreview"] = json!(filtered);
                req["scene"]["geometry"]["key"] = json!(index.to_string());
                req["scene"]["geometry"]["draft"] = json!(moving_mesh);
                req["scene"]["camera"] = camera(i as f64);
                let t = Instant::now();
                worker.send(&req);
                loop {
                    let line = worker.next();
                    assert!(line.get("ok").is_none(), "{line}");
                    if line["partial"] == true {
                        break;
                    }
                }
                if i >= 4 {
                    times.push(t.elapsed());
                }
                worker.send(&json!({"taken":id}));
                std::thread::sleep(Duration::from_millis(2));
                worker.send(&json!({"cancel":id}));
                assert_eq!(worker.reply(id)["cancelled"], true);
            }
            times.sort();
            eprintln!(
                "{side} mesh change {moving_mesh} filtered {filtered}: median {:?} p90 {:?}",
                times[12], times[21]
            );
        }
    }
}
