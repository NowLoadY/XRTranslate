//! Real-time 3D-lit portrait bust rendered via ordered Bayer dithering into
//! Unicode Braille sub-pixels (`U+2800..U+28FF`).
//!
//! Pipeline:
//! 1. **3D Rigid Head Kinematics**: 6-DOF spring-damper rig (translation +
//!    yaw/pitch/roll) stepped at a fixed 25 Hz internal simulation rate, with
//!    automatic OSC push-cadence adaptation (`push_interval_s` EMA) to avoid
//!    temporal strobing at 1.2s–1.5s chatbox intervals.
//! 2. **3D Verlet Hair Simulation**: 10 multi-node 3D hair strands with gravity,
//!    head-rotated rest-pose springs, asynchronous wind turbulence, 3D head
//!    ellipsoid collision, and iterative distance constraints.
//! 3. **3D Normal-Lit Continuous-Luminance Renderer**: 2x2 supersampled
//!    depth-buffered (`zbuf`) analytical 3D raycast for shoulders, neck,
//!    jawline rim, crown/swept bangs with Kajiya-Kay anisotropic hair highlight,
//!    and depth-tested 3D Verlet hair ribbons.
//! 4. **Ordered 4x4 Bayer Dithering**: Maps the continuous `[0.0, 1.0]`
//!    luminance framebuffer deterministically into pure fixed-width Braille
//!    cells sized dynamically to the available chatbox budget.

use super::{AvatarPreset, PetMood, PetSettings, REFRESH_INTERVAL};
use std::time::{Duration, Instant};

const STEP: f32 = 0.04; // 25 Hz fixed-step 3D physics
/// Canonical simulation seconds to advance per OSC push when rate-limited,
/// preventing temporal aliasing (strobing) at ~1-1.5s chatbox cadences while
/// running at 1:1 real time when push rates are fast (<= 0.35s).
const TARGET_SIM_STRIDE_PER_PUSH: f32 = 0.35;
const MAX_COLS: usize = 36;
const MAX_ROWS: usize = 9;
const STRAND_NODES: usize = 6;
const STRAND_COUNT: usize = 10;
const PARTICLE_COUNT: usize = 24;

/// Picks `(cols, rows)` that maximizes usable portrait resolution within the
/// available `(budget, lines)` while maintaining a clean bust aspect ratio.
fn choose_canvas_grid(budget: usize, lines: usize) -> Option<(usize, usize)> {
    let max_rows = lines.min(MAX_ROWS);
    if max_rows < 4 {
        return None;
    }
    let mut best: Option<(usize, usize, f32)> = None;
    for rows in 4..=max_rows {
        let cols = (budget.saturating_sub(rows - 1) / rows).min(MAX_COLS);
        if cols < 12 {
            continue;
        }
        let w_px = (cols * 2) as f32;
        let h_px = (rows * 4) as f32;
        let aspect = w_px / h_px;
        // Portrait bust + flowing hair + weather margins look best around 1.1..1.7.
        let aspect_weight = if aspect < 1.0 {
            aspect * 0.82
        } else if aspect <= 1.75 {
            1.0
        } else {
            (1.75 / aspect).powf(0.55)
        };
        let bust_scale = (h_px / 21.0).min(w_px / 26.0);
        let chars_used = (rows * cols + rows - 1) as f32;
        let score = bust_scale * 100.0 + chars_used * 0.45 * aspect_weight;
        if best.is_none_or(|(_, _, s)| score > s) {
            best = Some((cols, rows, score));
        }
    }
    best.map(|(cols, rows, _)| (cols, rows))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WeatherKind {
    Clear,
    Rain,
    Snow,
    Signal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransitionKind {
    ScanlineWipe,
    BlockDissolve,
}

#[derive(Clone, Copy)]
struct WeatherParticle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    phase: f32,
    depth: f32, // 0.0 = far background, 1.0 = foreground
}

/// Normalized 4x4 Bayer ordered dithering threshold matrix in `[0.0, 1.0)`.
const BAYER_4X4: [[f32; 4]; 4] = [
    [0.5 / 16.0, 8.5 / 16.0, 2.5 / 16.0, 10.5 / 16.0],
    [12.5 / 16.0, 4.5 / 16.0, 14.5 / 16.0, 6.5 / 16.0],
    [3.5 / 16.0, 11.5 / 16.0, 1.5 / 16.0, 9.5 / 16.0],
    [15.5 / 16.0, 7.5 / 16.0, 13.5 / 16.0, 5.5 / 16.0],
];

// --- Lightweight 3D Math ----------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    fn len_sq(self) -> f32 {
        self.dot(self)
    }

    fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    fn norm(self) -> Self {
        let l = self.len();
        if l > 1e-5 {
            self.scale(1.0 / l)
        } else {
            Self::new(0.0, 0.0, 1.0)
        }
    }
}

/// 3x3 orthonormal rotation matrix built from yaw (Y), pitch (X), roll (Z).
/// Coordinate convention: +X right, +Y down, +Z toward camera.
#[derive(Clone, Copy)]
struct Rot3 {
    m: [[f32; 3]; 3],
}

impl Rot3 {
    fn from_euler(yaw: f32, pitch: f32, roll: f32) -> Self {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let (sr, cr) = roll.sin_cos();
        // R = Ry(yaw) * Rx(pitch) * Rz(roll)
        Self {
            m: [
                [cy * cr + sy * sp * sr, -cy * sr + sy * sp * cr, sy * cp],
                [cp * sr, cp * cr, -sp],
                [-sy * cr + cy * sp * sr, sy * sr + cy * sp * cr, cy * cp],
            ],
        }
    }

    fn mul_vec(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * v.x + self.m[0][1] * v.y + self.m[0][2] * v.z,
            self.m[1][0] * v.x + self.m[1][1] * v.y + self.m[1][2] * v.z,
            self.m[2][0] * v.x + self.m[2][1] * v.y + self.m[2][2] * v.z,
        )
    }

    /// Transpose multiplication (inverse rotation for orthonormal matrix).
    fn mul_vec_inv(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * v.x + self.m[1][0] * v.y + self.m[2][0] * v.z,
            self.m[0][1] * v.x + self.m[1][1] * v.y + self.m[2][1] * v.z,
            self.m[0][2] * v.x + self.m[1][2] * v.y + self.m[2][2] * v.z,
        )
    }
}

// --- 2nd-Order Spring & 3D Verlet Hair --------------------------------------

#[derive(Clone, Copy)]
struct Spring {
    pos: f32,
    vel: f32,
    stiffness: f32,
    damping: f32,
}

impl Spring {
    const fn new(stiffness: f32, damping: f32) -> Self {
        Self {
            pos: 0.0,
            vel: 0.0,
            stiffness,
            damping,
        }
    }

    fn step(&mut self, target: f32, dt: f32) {
        let accel = (target - self.pos) * self.stiffness - self.vel * self.damping;
        self.vel += accel * dt;
        self.pos += self.vel * dt;
    }
}

#[derive(Clone, Copy)]
struct Strand3D {
    /// Local anchor on the head surface (head-local coordinates).
    anchor: Vec3,
    /// Local rest growth direction (unit vector).
    rest_dir: Vec3,
    seg_len: f32,
    root_radius: f32,
    tip_radius: f32,
    phase: f32,
    nodes: [Vec3; STRAND_NODES],
    prev: [Vec3; STRAND_NODES],
}

impl Strand3D {
    fn new(
        anchor: Vec3,
        rest_dir: Vec3,
        seg_len: f32,
        root_radius: f32,
        tip_radius: f32,
        phase: f32,
        head_center: Vec3,
    ) -> Self {
        let dir = rest_dir.norm();
        let mut nodes = [Vec3::default(); STRAND_NODES];
        for (i, node) in nodes.iter_mut().enumerate() {
            *node = head_center.add(anchor).add(dir.scale(seg_len * i as f32));
        }
        Self {
            anchor,
            rest_dir: dir,
            seg_len,
            root_radius,
            tip_radius,
            phase,
            nodes,
            prev: nodes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        head_center: Vec3,
        rot: Rot3,
        wind: Vec3,
        gravity: f32,
        stiff_scale: f32,
        wind_damp: f32,
        clock: f32,
        dt: f32,
    ) {
        let world_anchor = head_center.add(rot.mul_vec(self.anchor));
        let world_rest = rot.mul_vec(self.rest_dir);
        self.nodes[0] = world_anchor;
        self.prev[0] = world_anchor;

        let damping = if stiff_scale > 1.5 { 0.80_f32 } else { 0.87_f32 };
        let dt2 = dt * dt;

        for i in 1..STRAND_NODES {
            let cur = self.nodes[i];
            let prev = self.prev[i];
            let vel = cur.sub(prev).scale(damping);

            // Rest-pose spring preserves silhouette volume while allowing fluid sway.
            let target = self.nodes[i - 1].add(world_rest.scale(self.seg_len));
            let stiffness = ((22.0 - i as f32 * 2.2).max(9.0)) * stiff_scale;
            let flutter = (clock * 3.1 + self.phase + i as f32 * 0.65).sin() * 4.5 * wind_damp;
            let wind_scale = i as f32 * 0.42 * wind_damp;
            let force = Vec3::new(
                (target.x - cur.x) * stiffness + (wind.x * wind_scale + flutter),
                (target.y - cur.y) * stiffness + gravity + wind.y * wind_scale,
                (target.z - cur.z) * stiffness + wind.z * wind_scale,
            );

            self.prev[i] = cur;
            self.nodes[i] = cur.add(vel).add(force.scale(dt2));
        }

        // Iterative distance constraints + 3D head-ellipsoid collision.
        let head_col_r = Vec3::new(4.9, 5.1, 4.6);
        for _ in 0..4 {
            self.nodes[0] = world_anchor;
            for i in 1..STRAND_NODES {
                let p0 = self.nodes[i - 1];
                let p1 = self.nodes[i];
                let delta = p1.sub(p0);
                let dist = delta.len().max(0.001);
                let diff = (dist - self.seg_len) / dist;
                if i == 1 {
                    self.nodes[i] = p1.sub(delta.scale(diff));
                } else {
                    self.nodes[i - 1] = p0.add(delta.scale(diff * 0.22));
                    self.nodes[i] = p1.sub(delta.scale(diff * 0.78));
                }

                // Keep hair outside the 3D head core so strands drape around the face.
                let rel = rot.mul_vec_inv(self.nodes[i].sub(head_center));
                let ex = rel.x / head_col_r.x;
                let ey = rel.y / head_col_r.y;
                let ez = rel.z / head_col_r.z;
                let d2 = ex * ex + ey * ey + ez * ez;
                if d2 < 1.0 && d2 > 1e-5 {
                    let inv = 1.0 / d2.sqrt();
                    let pushed_local = Vec3::new(rel.x * inv, rel.y * inv, rel.z * inv);
                    self.nodes[i] = head_center.add(rot.mul_vec(pushed_local));
                }
            }
        }
    }
}

// --- Autonomous Choreography & Stage ----------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum MotionMode {
    CalmIdle,
    GlanceAndHold,
    CuriousTilt,
    WarmNod,
    SoftHairFlick,
    ContentSigh,
    ShyGlance,
    SleepyDoze,
    MusicGroove,
}

/// A single human keyframe pose at time `t` (seconds).
/// Offsets are relative to neutral posture; neck-pivot kinematics & breathing
/// are layered on top automatically.
#[derive(Clone, Copy)]
struct KeyPose {
    t: f32,
    lean_x: f32,
    lean_y: f32,
    yaw: f32,
    pitch: f32,
    roll: f32,
    shoulder: f32,
    wind_x: f32,
}

fn smoothstep5(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

fn eval_track(t: f32, keys: &[KeyPose], side: f32) -> KeyPose {
    let last = keys[keys.len() - 1];
    if t <= keys[0].t {
        return mirror_pose(keys[0], side);
    }
    if t >= last.t {
        return mirror_pose(last, side);
    }
    for win in keys.windows(2) {
        let a = win[0];
        let b = win[1];
        if t >= a.t && t <= b.t {
            let u = smoothstep5((t - a.t) / (b.t - a.t).max(1e-4));
            let lerp = |x: f32, y: f32| x + (y - x) * u;
            return mirror_pose(
                KeyPose {
                    t,
                    lean_x: lerp(a.lean_x, b.lean_x),
                    lean_y: lerp(a.lean_y, b.lean_y),
                    yaw: lerp(a.yaw, b.yaw),
                    pitch: lerp(a.pitch, b.pitch),
                    roll: lerp(a.roll, b.roll),
                    shoulder: lerp(a.shoulder, b.shoulder),
                    wind_x: lerp(a.wind_x, b.wind_x),
                },
                side,
            );
        }
    }
    mirror_pose(last, side)
}

fn mirror_pose(p: KeyPose, side: f32) -> KeyPose {
    KeyPose {
        t: p.t,
        lean_x: p.lean_x * side,
        lean_y: p.lean_y,
        yaw: p.yaw * side,
        pitch: p.pitch,
        roll: p.roll * side,
        shoulder: p.shoulder,
        wind_x: p.wind_x * side,
    }
}

pub(crate) struct AvatarStage {
    mood: PetMood,
    preset: AvatarPreset,
    mode: MotionMode,
    mode_side: f32,
    mode_time: f32,
    mode_duration: f32,
    clock: f32,
    head_x: Spring,
    head_y: Spring,
    head_yaw: Spring,
    head_pitch: Spring,
    head_roll: Spring,
    shoulder_lift: Spring,
    strands: [Strand3D; STRAND_COUNT],
    weather: WeatherKind,
    weather_time: f32,
    weather_duration: f32,
    particles: [WeatherParticle; PARTICLE_COUNT],
    transition: Option<(TransitionKind, f32, f32)>, // (kind, elapsed, duration)
    random: u64,
    accumulated: f32,
    push_interval_s: f32,
    last_visible: Option<Instant>,
}

fn build_strands(preset: AvatarPreset, base_center: Vec3) -> [Strand3D; STRAND_COUNT] {
    match preset {
        AvatarPreset::Female => [
            // 4 left cascading locks (outer -> cheek-framing)
            Strand3D::new(
                Vec3::new(-5.4, -2.6, -1.2),
                Vec3::new(-0.38, 0.91, -0.14),
                2.25,
                1.25,
                0.55,
                0.0,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(-5.1, -1.2, -0.2),
                Vec3::new(-0.26, 0.96, 0.05),
                2.15,
                1.15,
                0.50,
                0.9,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(-4.5, 0.0, 1.4),
                Vec3::new(-0.14, 0.98, 0.12),
                1.95,
                1.05,
                0.45,
                1.8,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(-3.8, -3.6, 2.2),
                Vec3::new(-0.20, 0.95, 0.22),
                1.65,
                0.95,
                0.40,
                2.6,
                base_center,
            ),
            // 4 right cascading locks (outer -> cheek-framing)
            Strand3D::new(
                Vec3::new(5.4, -2.6, -1.2),
                Vec3::new(0.38, 0.91, -0.14),
                2.25,
                1.25,
                0.55,
                0.4,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(5.1, -1.2, -0.2),
                Vec3::new(0.26, 0.96, 0.05),
                2.15,
                1.15,
                0.50,
                1.3,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(4.5, 0.0, 1.4),
                Vec3::new(0.14, 0.98, 0.12),
                1.95,
                1.05,
                0.45,
                2.2,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(3.8, -3.6, 2.2),
                Vec3::new(0.20, 0.95, 0.22),
                1.65,
                0.95,
                0.40,
                3.0,
                base_center,
            ),
            // Expressive top ahoge crest + swept side-bang accent
            Strand3D::new(
                Vec3::new(0.3, -5.7, 0.4),
                Vec3::new(0.45, -0.88, 0.14),
                0.90,
                0.85,
                0.38,
                3.7,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(-1.8, -4.8, 3.3),
                Vec3::new(-0.30, 0.90, 0.30),
                1.25,
                0.90,
                0.38,
                4.4,
                base_center,
            ),
        ],
        AvatarPreset::Male => [
            // Clean, cohesive structured short hair — hugs head contour cleanly
            // with zero messy outward antenna spikes.
            // 1. Clean temple & sideburn locks (hugging face sides neatly)
            Strand3D::new(
                Vec3::new(-5.1, -2.0, 0.8),
                Vec3::new(-0.08, 0.98, 0.14),
                0.78,
                1.05,
                0.55,
                0.0,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(5.1, -2.0, 0.8),
                Vec3::new(0.08, 0.98, 0.14),
                0.78,
                1.05,
                0.55,
                0.6,
                base_center,
            ),
            // 2. Clean short nape hair (stays tucked behind neck, no outward spikes)
            Strand3D::new(
                Vec3::new(-3.9, 0.2, -1.8),
                Vec3::new(-0.12, 0.97, -0.18),
                0.72,
                1.10,
                0.55,
                1.2,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(3.9, 0.2, -1.8),
                Vec3::new(0.12, 0.97, -0.18),
                0.72,
                1.10,
                0.55,
                1.8,
                base_center,
            ),
            // 3. Sculpted side-parted swept front bangs (layered cleanly across forehead)
            Strand3D::new(
                Vec3::new(-2.8, -4.6, 3.2),
                Vec3::new(0.25, 0.92, 0.28),
                0.72,
                1.10,
                0.55,
                2.4,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(-0.6, -4.9, 3.6),
                Vec3::new(0.32, 0.90, 0.28),
                0.76,
                1.15,
                0.55,
                3.0,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(1.8, -4.7, 3.3),
                Vec3::new(0.28, 0.92, 0.26),
                0.74,
                1.10,
                0.55,
                3.6,
                base_center,
            ),
            // 4. Upper crown volume locks (sleekly swept right, hugging the crown)
            Strand3D::new(
                Vec3::new(-2.6, -5.2, 0.4),
                Vec3::new(0.88, -0.42, 0.18),
                0.68,
                1.15,
                0.60,
                4.2,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(0.2, -5.5, 0.2),
                Vec3::new(0.92, -0.34, 0.15),
                0.68,
                1.15,
                0.60,
                4.8,
                base_center,
            ),
            Strand3D::new(
                Vec3::new(2.6, -4.9, -0.4),
                Vec3::new(0.75, 0.62, -0.16),
                0.68,
                1.15,
                0.55,
                5.4,
                base_center,
            ),
        ],
    }
}

impl AvatarStage {
    pub(crate) fn new(seed: u64, mood: PetMood, preset: AvatarPreset) -> Self {
        // Canonical 3D portrait space: head rests near origin `(0, 0, 0)` and
        // scales cleanly to fill any `(cols, rows)` budget at raster time.
        let base_center = Vec3::new(0.0, 0.0, 0.0);
        let strands = build_strands(preset, base_center);

        let mut stage = Self {
            mood,
            preset,
            mode: MotionMode::CalmIdle,
            mode_side: 1.0,
            mode_time: 0.0,
            mode_duration: 4.5,
            clock: 0.0,
            head_x: Spring::new(22.0, 6.2),
            head_y: Spring::new(26.0, 6.6),
            head_yaw: Spring::new(20.0, 5.8),
            head_pitch: Spring::new(22.0, 6.0),
            head_roll: Spring::new(22.0, 6.0),
            shoulder_lift: Spring::new(18.0, 5.6),
            strands,
            weather: WeatherKind::Clear,
            weather_time: 0.0,
            weather_duration: 14.0,
            particles: [WeatherParticle {
                x: 0.0,
                y: 0.0,
                vx: 0.0,
                vy: 0.0,
                phase: 0.0,
                depth: 0.5,
            }; PARTICLE_COUNT],
            transition: None,
            random: seed.max(1),
            accumulated: 0.0,
            push_interval_s: REFRESH_INTERVAL.as_secs_f32(),
            last_visible: None,
        };
        stage.init_weather(WeatherKind::Clear, false);
        stage.pick_mode(false);
        stage
    }

    pub(crate) fn pause(&mut self) {
        self.last_visible = None;
    }

    fn roll(&mut self) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random
    }

    fn roll_f32(&mut self) -> f32 {
        (self.roll() % 1000) as f32 / 1000.0
    }

    fn trigger_transition(&mut self) {
        let kind = match self.roll() % 2 {
            0 => TransitionKind::ScanlineWipe,
            _ => TransitionKind::BlockDissolve,
        };
        let duration = match kind {
            TransitionKind::ScanlineWipe => 0.72,
            TransitionKind::BlockDissolve => 0.64,
        };
        self.transition = Some((kind, 0.0, duration));
    }

    fn init_weather(&mut self, kind: WeatherKind, with_transition: bool) {
        self.weather = kind;
        self.weather_time = 0.0;
        self.weather_duration = match kind {
            WeatherKind::Clear => 14.0 + self.roll_f32() * 6.0,
            WeatherKind::Rain => 15.0 + self.roll_f32() * 6.0,
            WeatherKind::Snow => 16.0 + self.roll_f32() * 6.0,
            WeatherKind::Signal => 10.0 + self.roll_f32() * 4.0,
        };
        // Normalized `[0.0, 1.0]` particle coordinates adapt seamlessly to any canvas size.
        for i in 0..PARTICLE_COUNT {
            let rx = self.roll_f32();
            let ry = self.roll_f32();
            let rphase = self.roll_f32() * std::f32::consts::TAU;
            let depth = 0.25 + 0.75 * self.roll_f32();
            let (vx, vy) = match kind {
                WeatherKind::Rain => (-0.22 - depth * 0.14, 0.85 + depth * 0.55),
                WeatherKind::Snow => (-0.04 - depth * 0.03, 0.14 + depth * 0.11),
                WeatherKind::Clear => (0.045 + depth * 0.03, -0.03 + (rx - 0.5) * 0.03),
                WeatherKind::Signal => (0.0, -0.32 - depth * 0.26),
            };
            self.particles[i] = WeatherParticle {
                x: rx,
                y: ry,
                vx,
                vy,
                phase: rphase,
                depth,
            };
        }
        if with_transition {
            self.trigger_transition();
        }
    }

    fn pick_next_weather(&mut self) {
        const WEATHERS: &[WeatherKind] = &[
            WeatherKind::Clear,
            WeatherKind::Rain,
            WeatherKind::Snow,
            WeatherKind::Signal,
        ];
        let mut next = WEATHERS[(self.roll() as usize) % WEATHERS.len()];
        if next == self.weather {
            let idx = WEATHERS.iter().position(|&k| k == next).unwrap_or(0);
            next = WEATHERS[(idx + 1) % WEATHERS.len()];
        }
        self.init_weather(next, true);
    }

    fn step_weather(&mut self, dt: f32) {
        self.weather_time += dt;
        if self.weather_time >= self.weather_duration {
            self.pick_next_weather();
        }
        if let Some((kind, elapsed, duration)) = self.transition {
            let next_t = elapsed + dt;
            if next_t >= duration {
                self.transition = None;
            } else {
                self.transition = Some((kind, next_t, duration));
            }
        }
        let clock = self.clock;
        for p in &mut self.particles {
            let sway = match self.weather {
                WeatherKind::Snow => (clock * 1.6 + p.phase).sin() * 0.07,
                WeatherKind::Clear => (clock * 0.8 + p.phase).sin() * 0.03,
                _ => 0.0,
            };
            p.x = (p.x + (p.vx + sway) * dt).rem_euclid(1.0);
            p.y = (p.y + p.vy * dt).rem_euclid(1.0);
        }
    }

    fn pick_mode(&mut self, music: bool) {
        // Realistic human idle & mood choreography: grounded stillness, natural
        // breathing, intentional glances, poised holds, and occasional gestures.
        const HAPPY_IDLE_POOL: &[MotionMode] = &[
            MotionMode::CalmIdle,
            MotionMode::WarmNod,
            MotionMode::CuriousTilt,
            MotionMode::GlanceAndHold,
            MotionMode::SoftHairFlick,
            MotionMode::ContentSigh,
        ];
        const HAPPY_MUSIC_POOL: &[MotionMode] = &[
            MotionMode::MusicGroove,
            MotionMode::WarmNod,
            MotionMode::SoftHairFlick,
            MotionMode::CuriousTilt,
        ];
        const SHY_POOL: &[MotionMode] = &[
            MotionMode::ShyGlance,
            MotionMode::CalmIdle,
            MotionMode::GlanceAndHold,
        ];
        const SLEEPY_POOL: &[MotionMode] = &[
            MotionMode::SleepyDoze,
            MotionMode::ContentSigh,
            MotionMode::CalmIdle,
        ];
        const MUSIC_POOL: &[MotionMode] = &[
            MotionMode::MusicGroove,
            MotionMode::WarmNod,
            MotionMode::SoftHairFlick,
            MotionMode::GlanceAndHold,
        ];
        const NATURAL_POOL: &[MotionMode] = &[
            MotionMode::CalmIdle,
            MotionMode::GlanceAndHold,
            MotionMode::CuriousTilt,
            MotionMode::WarmNod,
            MotionMode::SoftHairFlick,
            MotionMode::ContentSigh,
            MotionMode::ShyGlance,
        ];

        let pool = match self.mood {
            PetMood::Happy if music => HAPPY_MUSIC_POOL,
            PetMood::Happy => HAPPY_IDLE_POOL,
            PetMood::Shy => SHY_POOL,
            PetMood::Sleepy => SLEEPY_POOL,
            PetMood::Natural if music => MUSIC_POOL,
            PetMood::Natural => NATURAL_POOL,
        };

        let mut next = pool[(self.roll() as usize) % pool.len()];
        if next == self.mode && pool.len() > 1 {
            let idx = pool.iter().position(|&m| m == next).unwrap_or(0);
            next = pool[(idx + 1) % pool.len()];
        }

        self.mode = next;
        self.mode_side = if self.roll() % 2 == 0 { 1.0 } else { -1.0 };
        self.mode_time = 0.0;
        self.mode_duration = match next {
            MotionMode::CalmIdle => 4.2 + self.roll_f32() * 2.2,
            MotionMode::GlanceAndHold => 5.0,
            MotionMode::CuriousTilt => 4.8,
            MotionMode::WarmNod => 4.4,
            MotionMode::SoftHairFlick => 4.6,
            MotionMode::ContentSigh => 5.0,
            MotionMode::ShyGlance => 5.4,
            MotionMode::SleepyDoze => 6.4,
            MotionMode::MusicGroove => 5.6,
        };
    }

    fn tick(&mut self, music: bool) {
        self.clock += STEP;
        self.mode_time += STEP;
        let music_mode = matches!(
            self.mode,
            MotionMode::MusicGroove | MotionMode::WarmNod | MotionMode::SoftHairFlick
        );
        if self.mode_time >= self.mode_duration
            || (music && self.mood == PetMood::Natural && !music_mode)
        {
            self.pick_mode(music);
            // Occasional light scanline/halftone transition on act shifts.
            if self.transition.is_none() && (self.roll() % 3 == 0) {
                self.trigger_transition();
            }
        }
        self.step_weather(STEP);

        // Keyframe pose tracks with real human timing (anticipation, ease, hold, settle).
        const GLANCE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
            KeyPose { t: 0.85, lean_x: 0.5, lean_y: -0.1, yaw: 0.36, pitch: -0.04, roll: 0.07, shoulder: 0.0, wind_x: -6.0 },
            KeyPose { t: 3.1, lean_x: 0.5, lean_y: -0.1, yaw: 0.34, pitch: -0.03, roll: 0.06, shoulder: 0.0, wind_x: 4.0 },
            KeyPose { t: 4.1, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 5.0 },
            KeyPose { t: 5.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
        ];
        const CURIOUS_TILT_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
            KeyPose { t: 0.9, lean_x: 0.8, lean_y: 0.1, yaw: 0.14, pitch: -0.07, roll: 0.23, shoulder: 0.15, wind_x: -8.0 },
            KeyPose { t: 3.2, lean_x: 0.8, lean_y: 0.1, yaw: 0.14, pitch: -0.06, roll: 0.22, shoulder: 0.15, wind_x: 5.0 },
            KeyPose { t: 4.2, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 4.0 },
            KeyPose { t: 4.8, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
        ];
        const WARM_NOD_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.08, pitch: -0.03, roll: 0.05, shoulder: 0.0, wind_x: 0.0 },
            KeyPose { t: 0.42, lean_x: 0.0, lean_y: 0.45, yaw: 0.08, pitch: 0.22, roll: 0.05, shoulder: 0.12, wind_x: 0.0 },
            KeyPose { t: 0.92, lean_x: 0.0, lean_y: -0.15, yaw: 0.08, pitch: -0.05, roll: 0.06, shoulder: -0.08, wind_x: 3.0 },
            KeyPose { t: 1.32, lean_x: 0.0, lean_y: 0.32, yaw: 0.08, pitch: 0.16, roll: 0.05, shoulder: 0.08, wind_x: 0.0 },
            KeyPose { t: 1.85, lean_x: 0.0, lean_y: -0.1, yaw: 0.10, pitch: -0.03, roll: 0.08, shoulder: -0.05, wind_x: 4.0 },
            KeyPose { t: 4.4, lean_x: 0.0, lean_y: -0.05, yaw: 0.08, pitch: -0.02, roll: 0.06, shoulder: 0.0, wind_x: 2.0 },
        ];
        const HAIR_FLICK_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
            // Subtle anticipation
            KeyPose { t: 0.65, lean_x: -0.5, lean_y: 0.2, yaw: -0.18, pitch: 0.08, roll: -0.10, shoulder: 0.1, wind_x: -5.0 },
            // One clean flick
            KeyPose { t: 1.25, lean_x: 0.9, lean_y: -0.35, yaw: 0.28, pitch: -0.10, roll: 0.18, shoulder: -0.18, wind_x: 28.0 },
            // Smooth settle into calm pose while Verlet hair finishes swinging
            KeyPose { t: 2.2, lean_x: 0.35, lean_y: -0.1, yaw: 0.16, pitch: -0.04, roll: 0.09, shoulder: -0.05, wind_x: 6.0 },
            KeyPose { t: 4.6, lean_x: 0.15, lean_y: 0.0, yaw: 0.08, pitch: 0.0, roll: 0.04, shoulder: 0.0, wind_x: 2.0 },
        ];
        const CONTENT_SIGH_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
            // Deep inhale: shoulders rise gently, chin lifts slightly
            KeyPose { t: 1.5, lean_x: 0.0, lean_y: -0.65, yaw: 0.05, pitch: -0.15, roll: 0.05, shoulder: -0.85, wind_x: 5.0 },
            KeyPose { t: 2.0, lean_x: 0.0, lean_y: -0.60, yaw: 0.05, pitch: -0.14, roll: 0.06, shoulder: -0.80, wind_x: 4.0 },
            // Relaxed exhale & settle
            KeyPose { t: 3.3, lean_x: 0.2, lean_y: 0.35, yaw: 0.08, pitch: 0.06, roll: 0.09, shoulder: 0.30, wind_x: 2.0 },
            KeyPose { t: 5.0, lean_x: 0.0, lean_y: 0.05, yaw: 0.04, pitch: 0.02, roll: 0.04, shoulder: 0.05, wind_x: 0.0 },
        ];
        const SHY_GLANCE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, shoulder: 0.0, wind_x: 0.0 },
            KeyPose { t: 1.0, lean_x: -0.6, lean_y: 0.65, yaw: -0.32, pitch: 0.20, roll: -0.14, shoulder: -0.55, wind_x: 3.0 },
            KeyPose { t: 3.1, lean_x: -0.6, lean_y: 0.68, yaw: -0.30, pitch: 0.21, roll: -0.14, shoulder: -0.50, wind_x: 2.0 },
            // Quick shy peek back toward camera
            KeyPose { t: 4.1, lean_x: -0.2, lean_y: 0.40, yaw: -0.06, pitch: 0.12, roll: -0.08, shoulder: -0.30, wind_x: 0.0 },
            KeyPose { t: 5.4, lean_x: -0.1, lean_y: 0.20, yaw: -0.04, pitch: 0.06, roll: -0.04, shoulder: -0.15, wind_x: 0.0 },
        ];
        const SLEEPY_DOZE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.2, yaw: 0.04, pitch: 0.08, roll: 0.05, shoulder: 0.1, wind_x: 0.0 },
            // Gradual heavy-headed droop
            KeyPose { t: 3.4, lean_x: 0.35, lean_y: 1.45, yaw: 0.12, pitch: 0.34, roll: 0.20, shoulder: 0.35, wind_x: 0.0 },
            // Realistic sudden reflex catch
            KeyPose { t: 3.78, lean_x: -0.1, lean_y: -0.35, yaw: -0.02, pitch: -0.08, roll: -0.02, shoulder: -0.25, wind_x: -6.0 },
            // Groggy pause then start drooping again
            KeyPose { t: 4.7, lean_x: 0.0, lean_y: 0.15, yaw: 0.02, pitch: 0.06, roll: 0.04, shoulder: 0.05, wind_x: 0.0 },
            KeyPose { t: 6.4, lean_x: 0.2, lean_y: 0.85, yaw: 0.08, pitch: 0.20, roll: 0.12, shoulder: 0.20, wind_x: 0.0 },
        ];

        let pose = match self.mode {
            MotionMode::CalmIdle => KeyPose {
                t: self.mode_time,
                lean_x: 0.0,
                lean_y: 0.0,
                yaw: (self.clock * 0.28).sin() * 0.08,
                pitch: (self.clock * 0.22).cos() * 0.03,
                roll: (self.clock * 0.24).sin() * 0.04,
                shoulder: 0.0,
                wind_x: 0.0,
            },
            MotionMode::GlanceAndHold => eval_track(self.mode_time, GLANCE_KEYS, self.mode_side),
            MotionMode::CuriousTilt => eval_track(self.mode_time, CURIOUS_TILT_KEYS, self.mode_side),
            MotionMode::WarmNod => eval_track(self.mode_time, WARM_NOD_KEYS, self.mode_side),
            MotionMode::SoftHairFlick => eval_track(self.mode_time, HAIR_FLICK_KEYS, self.mode_side),
            MotionMode::ContentSigh => eval_track(self.mode_time, CONTENT_SIGH_KEYS, self.mode_side),
            MotionMode::ShyGlance => eval_track(self.mode_time, SHY_GLANCE_KEYS, self.mode_side),
            MotionMode::SleepyDoze => eval_track(self.mode_time, SLEEPY_DOZE_KEYS, self.mode_side),
            MotionMode::MusicGroove => {
                // Downbeat-accented realistic musical nod + gentle shoulder groove.
                let phase = (self.mode_time % 0.92) / 0.92;
                let downbeat = if phase < 0.28 {
                    smoothstep5(phase / 0.28)
                } else {
                    1.0 - smoothstep5((phase - 0.28) / 0.72)
                };
                let bar = (self.mode_time * std::f32::consts::TAU / 3.68).sin();
                KeyPose {
                    t: self.mode_time,
                    lean_x: bar * 1.15,
                    lean_y: downbeat * 0.75 - 0.15,
                    yaw: bar * 0.18,
                    pitch: -0.04 + downbeat * 0.19,
                    roll: bar * 0.13,
                    shoulder: downbeat * 0.35 - 0.1,
                    wind_x: -bar * 10.0,
                }
            }
        };

        // Natural physiological breathing (~3.9s cycle): chest/shoulders lead, head follows subtly.
        let breath_chest = (self.clock * std::f32::consts::TAU / 3.9).sin();
        let breath_head = ((self.clock - 0.25) * std::f32::consts::TAU / 3.9).sin();

        // Biomechanical neck-pivot coupling: rolling/pitching arcs the head around the neck base.
        let neck_arc_x = pose.roll.sin() * 2.1 + pose.yaw.sin() * 0.55;
        let neck_arc_y = (1.0 - pose.roll.cos()) * 1.1 + pose.pitch.sin() * 0.85;

        let tx = pose.lean_x + neck_arc_x;
        let ty = pose.lean_y + neck_arc_y - breath_head * 0.24;
        let tyaw = pose.yaw;
        let tpitch = pose.pitch - breath_head * 0.025;
        let troll = pose.roll;
        let tshoulder = pose.shoulder - breath_chest * 0.30;

        // Gentle organic ambient breeze coupled with current weather.
        let weather_wind = match self.weather {
            WeatherKind::Rain => -12.0 + (self.clock * 2.1).sin() * 5.0,
            WeatherKind::Snow => -4.0 + (self.clock * 0.7).sin() * 3.0,
            WeatherKind::Signal => (self.clock * 1.3).sin() * 5.5,
            WeatherKind::Clear => 0.0,
        };
        let ambient_breeze =
            (self.clock * 0.65).sin() * 6.5 + (self.clock * 1.45 + 1.1).sin() * 3.5 + weather_wind;
        let wind = Vec3::new(
            ambient_breeze + pose.wind_x,
            -1.0 + (self.clock * 0.9).cos() * 1.2,
            (self.clock * 0.5).cos() * 2.5,
        );

        self.head_x.step(tx, STEP);
        self.head_y.step(ty, STEP);
        self.head_yaw.step(tyaw, STEP);
        self.head_pitch.step(tpitch, STEP);
        self.head_roll.step(troll, STEP);
        self.shoulder_lift.step(tshoulder, STEP);

        let center = Vec3::new(self.head_x.pos, self.head_y.pos, 0.0);
        let rot = Rot3::from_euler(self.head_yaw.pos, self.head_pitch.pos, self.head_roll.pos);
        let (gravity, stiff_scale, wind_damp) = match self.preset {
            AvatarPreset::Female => (30.0, 1.0, 1.0),
            // Structured short hair: holds clean silhouette with subtle springiness.
            AvatarPreset::Male => (5.5, 4.4, 0.26),
        };
        for strand in &mut self.strands {
            strand.step(
                center,
                rot,
                wind,
                gravity,
                stiff_scale,
                wind_damp,
                self.clock,
                STEP,
            );
        }
    }

    pub(crate) fn render(
        &mut self,
        settings: PetSettings,
        budget: usize,
        lines: usize,
        music: bool,
        now: Instant,
    ) -> Option<String> {
        if self.mood != settings.mood || self.preset != settings.avatar {
            *self = Self::new(self.random, settings.mood, settings.avatar);
        }
        let (cols, rows) = choose_canvas_grid(budget, lines)?;

        let raw_delta = self
            .last_visible
            .replace(now)
            .map_or(Duration::ZERO, |last| {
                now.saturating_duration_since(last)
                    .min(REFRESH_INTERVAL * 2)
            })
            .as_secs_f32();
        if (0.03..=4.0).contains(&raw_delta) {
            self.push_interval_s = self.push_interval_s * 0.75 + raw_delta * 0.25;
        }
        let time_scale =
            (TARGET_SIM_STRIDE_PER_PUSH / self.push_interval_s.max(STEP)).clamp(0.15, 1.0);
        self.accumulated += raw_delta * time_scale;
        while self.accumulated + f32::EPSILON >= STEP {
            self.accumulated -= STEP;
            self.tick(music);
        }

        Some(self.rasterize(cols, rows))
    }

    fn rasterize(&self, cols: usize, rows: usize) -> String {
        let w_px = cols * 2;
        let h_px = rows * 4;
        let n = w_px * h_px;
        let mut luma = vec![0.0_f32; n];
        let mut zbuf = vec![-1.0e6_f32; n];

        // Scale canonical 3D bust space to fill the full dynamic canvas cleanly.
        let scale = (h_px as f32 / 21.0).min(w_px as f32 / 25.0).max(0.85);
        let origin_x = w_px as f32 * 0.5;
        let origin_y = h_px as f32 * 0.44;

        let head_center = Vec3::new(self.head_x.pos, self.head_y.pos, 0.0);
        let rot = Rot3::from_euler(self.head_yaw.pos, self.head_pitch.pos, self.head_roll.pos);
        let shoulder_x = self.head_x.pos * 0.28;
        let shoulder_y = (h_px as f32 - origin_y) / scale + 1.0 + self.shoulder_lift.pos;
        let neck_x = head_center.x * 0.55 + shoulder_x * 0.45;
        let hair_shear =
            (-self.head_x.vel * 0.05 - self.head_roll.pos * 0.75).clamp(-0.65, 0.65);

        // 3-point studio lighting (+X right, +Y down, +Z toward camera).
        let key_light = Vec3::new(-0.52, -0.58, 0.63).norm();
        let rim_light = Vec3::new(0.76, -0.32, -0.56).norm();
        let view_dir = Vec3::new(0.0, 0.0, 1.0);
        let half_key = key_light.add(view_dir).norm();

        // 2x2 sub-pixel supersampling offsets for clean AA into ordered dithering.
        const SS_OFFSETS: [(f32, f32); 4] =
            [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

        for py in 0..h_px {
            for px in 0..w_px {
                let mut acc_luma = 0.0_f32;
                let mut best_z = -1.0e6_f32;

                for &(ox, oy) in &SS_OFFSETS {
                    let fx = (px as f32 + ox - origin_x) / scale;
                    let fy = (py as f32 + oy - origin_y) / scale;
                    let (s_luma, s_z) = sample_bust_3d(
                        self.preset,
                        fx,
                        fy,
                        head_center,
                        rot,
                        shoulder_x,
                        shoulder_y,
                        neck_x,
                        hair_shear,
                        key_light,
                        rim_light,
                        view_dir,
                        half_key,
                    );
                    acc_luma += s_luma;
                    if s_z > best_z {
                        best_z = s_z;
                    }
                }

                let idx = py * w_px + px;
                luma[idx] = acc_luma * 0.25;
                zbuf[idx] = best_z;
            }
        }

        // Depth-tested 3D Verlet hair ribbons projected from canonical space -> pixel space.
        for strand in &self.strands {
            let seg_count = (STRAND_NODES - 1) as f32;
            for i in 0..(STRAND_NODES - 1) {
                let a_c = strand.nodes[i];
                let b_c = strand.nodes[i + 1];
                let a = Vec3::new(origin_x + a_c.x * scale, origin_y + a_c.y * scale, a_c.z);
                let b = Vec3::new(origin_x + b_c.x * scale, origin_y + b_c.y * scale, b_c.z);
                let t0 = i as f32 / seg_count;
                let t1 = (i + 1) as f32 / seg_count;
                let r0 = (strand.root_radius + (strand.tip_radius - strand.root_radius) * t0) * scale;
                let r1 = (strand.root_radius + (strand.tip_radius - strand.root_radius) * t1) * scale;
                splat_hair_ribbon(
                    &mut luma,
                    &mut zbuf,
                    w_px,
                    h_px,
                    a,
                    b,
                    r0,
                    r1,
                    key_light,
                    rim_light,
                    half_key,
                );
            }
        }

        // Overlay weather particles & light-only screen transitions.
        self.apply_weather_overlay(&mut luma, &zbuf, w_px, h_px);
        self.apply_transition(&mut luma, w_px, h_px);

        encode_braille_bayer(&luma, cols, rows)
    }

    /// Renders weather particles cleanly in open background & soft foreground
    /// edges without muddying the face interior or key bust contours.
    fn apply_weather_overlay(&self, luma: &mut [f32], zbuf: &[f32], w_px: usize, h_px: usize) {
        let count = match self.weather {
            WeatherKind::Clear => 6,
            WeatherKind::Rain => 20,
            WeatherKind::Snow => 18,
            WeatherKind::Signal => 12,
        };
        for p in self.particles.iter().take(count) {
            let ix = (p.x * w_px as f32).round() as isize;
            let iy = (p.y * h_px as f32).round() as isize;
            match self.weather {
                WeatherKind::Rain => {
                    // Crisp 3-pixel diagonal rain streaks.
                    for step in 0..3_isize {
                        let px = ix + step / 2;
                        let py = iy - step;
                        if px >= 0 && (px as usize) < w_px && py >= 0 && (py as usize) < h_px {
                            let idx = py as usize * w_px + px as usize;
                            if zbuf[idx] < -1.0e5 {
                                luma[idx] = luma[idx].max(0.55 + 0.35 * p.depth);
                            }
                        }
                    }
                    // Tiny raindrop splash ripple along the very bottom row.
                    if iy >= h_px as isize - 2 && ix >= 1 && (ix as usize) < w_px - 1 {
                        let row = h_px - 1;
                        let idx = row * w_px + ix as usize;
                        if zbuf[idx] < -1.0e5 {
                            luma[idx] = luma[idx].max(0.75);
                        }
                    }
                }
                WeatherKind::Snow => {
                    // Crisp floating snowflakes: single bright speck or tiny 2-dot cluster.
                    if ix >= 0 && (ix as usize) < w_px && iy >= 0 && (iy as usize) < h_px {
                        let idx = iy as usize * w_px + ix as usize;
                        if zbuf[idx] < -1.0e5 || p.depth > 0.88 {
                            luma[idx] = luma[idx].max(0.70 + 0.28 * p.depth);
                        }
                        if p.depth > 0.65 && ix + 1 < w_px as isize && iy + 1 < h_px as isize {
                            let idx2 = (iy as usize + 1) * w_px + (ix as usize + 1);
                            if zbuf[idx2] < -1.0e5 {
                                luma[idx2] = luma[idx2].max(0.62);
                            }
                        }
                    }
                }
                WeatherKind::Clear => {
                    // Subtle floating ambient light motes in the far margins.
                    if ix >= 0 && (ix as usize) < w_px && iy >= 0 && (iy as usize) < h_px {
                        let idx = iy as usize * w_px + ix as usize;
                        if zbuf[idx] < -1.0e5 {
                            let pulse = 0.45 + 0.45 * (self.clock * 2.2 + p.phase).sin();
                            luma[idx] = luma[idx].max(0.32 * pulse);
                        }
                    }
                }
                WeatherKind::Signal => {
                    // Rising digital telemetry dashes in the side margins.
                    let in_margin = ix < 7 || ix >= w_px as isize - 7;
                    if in_margin && ix >= 0 && (ix as usize) < w_px && iy >= 0 && (iy as usize) < h_px
                    {
                        let idx = iy as usize * w_px + ix as usize;
                        if zbuf[idx] < -1.0e5 {
                            luma[idx] = luma[idx].max(0.60);
                            if ix + 1 < w_px as isize && zbuf[idx + 1] < -1.0e5 {
                                luma[idx + 1] = luma[idx + 1].max(0.45);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Light-only screen transitions: dotted scanline sweep or geometric halftone pulse.
    fn apply_transition(&self, luma: &mut [f32], w_px: usize, h_px: usize) {
        let Some((kind, elapsed, duration)) = self.transition else {
            return;
        };
        let p = (elapsed / duration.max(1e-4)).clamp(0.0, 1.0);
        let intensity = (p * std::f32::consts::PI).sin(); // smooth 0 -> 1 -> 0 envelope

        match kind {
            TransitionKind::ScanlineWipe => {
                // Clean dotted scanline sweeping top-to-bottom (zero horizontal shift).
                let scan_y = (p * (h_px as f32 + 2.0)) as isize - 1;
                if scan_y >= 0 && (scan_y as usize) < h_px {
                    let py = scan_y as usize;
                    for px in 0..w_px {
                        if (px + py) % 2 == 0 {
                            luma[py * w_px + px] = luma[py * w_px + px].max(0.88);
                        }
                    }
                }
            }
            TransitionKind::BlockDissolve => {
                // Geometric 4x4 halftone shutter pulse.
                for py in 0..h_px {
                    for px in 0..w_px {
                        let cell_hash = ((px / 4) * 13 + (py / 4) * 29) % 11;
                        let gate = cell_hash as f32 / 11.0;
                        if (gate - p).abs() < 0.14 * intensity {
                            let idx = py * w_px + px;
                            let checker = if (px + py) % 2 == 0 { 0.72 } else { 0.0 };
                            luma[idx] = luma[idx].max(checker * intensity);
                        }
                    }
                }
            }
        }
    }
}

/// Analytical 3D raycast against shoulders, neck, back hair, sculpted head/face,
/// and swept crown bangs, returning `(luminance, depth)`.
#[allow(clippy::too_many_arguments)]
fn sample_bust_3d(
    preset: AvatarPreset,
    fx: f32,
    fy: f32,
    head_center: Vec3,
    rot: Rot3,
    shoulder_x: f32,
    shoulder_y: f32,
    neck_x: f32,
    hair_shear: f32,
    key_light: Vec3,
    rim_light: Vec3,
    view_dir: Vec3,
    half_key: Vec3,
) -> (f32, f32) {
    let mut best_z = -1.0e6_f32;
    let mut best_luma = 0.0_f32;
    let is_male = preset == AvatarPreset::Male;

    // 1. 3D Shoulders (broader/squarer jacket-collar line for male; softer rounded for female).
    let shoulder_r = if is_male {
        Vec3::new(11.6, 4.7, 5.2)
    } else {
        Vec3::new(10.0, 4.3, 4.8)
    };
    if let Some((z, n)) = hit_ellipsoid_ortho(
        Vec3::new(fx - shoulder_x, fy - shoulder_y, 0.0),
        shoulder_r,
        -2.2,
    ) {
        if z > best_z {
            let diff = n.dot(key_light).max(0.0);
            let rim = (1.0 - n.dot(view_dir).max(0.0)).powf(2.2)
                * (0.45 + 0.55 * n.dot(rim_light).max(0.0));
            // Subtle open jacket/collar V-notch shadow for male bust.
            let collar_shade = if is_male
                && (fx - neck_x).abs() < 2.3
                && fy > shoulder_y - 4.4
                && fy < shoulder_y - 1.0
            {
                0.52
            } else {
                1.0
            };
            let chin_dx = (fx - (head_center.x + 1.0)) / 5.4;
            let chin_dy = (fy - (head_center.y + 6.4)) / 3.2;
            let shadow = if chin_dx * chin_dx + chin_dy * chin_dy < 1.0 {
                0.55
            } else {
                1.0
            };
            best_z = z;
            best_luma =
                ((0.20 + 0.52 * diff) * shadow * collar_shade + 0.44 * rim).clamp(0.0, 1.0);
        }
    }

    // 2. 3D Neck cylinder (stronger & broader for male, slender for female).
    let neck_r = if is_male { 2.35 } else { 1.85 };
    let nx_rel = (fx - neck_x) / neck_r;
    if nx_rel.abs() <= 1.0 && fy >= head_center.y + 3.2 && fy <= shoulder_y - 1.2 {
        let nz_rel = (1.0 - nx_rel * nx_rel).sqrt();
        let z = -1.6 + nz_rel * neck_r;
        if z > best_z {
            let n = Vec3::new(nx_rel, 0.12, nz_rel).norm();
            let diff = n.dot(key_light).max(0.0);
            let under_chin = ((fy - (head_center.y + 4.4)) / 2.2).clamp(0.0, 1.0);
            let shadow = 0.42 + 0.58 * under_chin;
            best_z = z;
            best_luma = ((0.22 + 0.50 * diff) * shadow).clamp(0.0, 1.0);
        }
    }

    // Transform view ray `(fx, fy, t)` into rotated head-local 3D space.
    let rel_xy = Vec3::new(fx - head_center.x, fy - head_center.y, 0.0);
    let ro = rot.mul_vec_inv(rel_xy);
    let rd = rot.mul_vec_inv(Vec3::new(0.0, 0.0, 1.0)); // +Z camera axis in local space

    // 3. 3D Back-hair volume (long flowing drape for female; crisp layered short nape for male).
    let (back_r, shear_offset, back_y_cut) = if is_male {
        (
            Vec3::new(6.15, 5.75, 5.2),
            Vec3::new(hair_shear * 0.45, -0.75, -1.35),
            head_center.y + 3.4,
        )
    } else {
        (
            Vec3::new(7.4, 7.6, 5.4),
            Vec3::new(hair_shear * 1.15, 0.75, -1.7),
            shoulder_y - 1.5,
        )
    };
    if let Some((t_hit, local_p, local_n)) = ray_ellipsoid_max_t(ro.sub(shear_offset), rd, back_r) {
        if fy <= back_y_cut && t_hit > best_z {
            let world_n = rot.mul_vec(local_n).norm();
            let hair_luma = shade_hair_surface(
                world_n,
                local_p,
                key_light,
                rim_light,
                view_dir,
                half_key,
                0.88,
            );
            best_z = t_hit;
            best_luma = hair_luma;
        }
    }

    // 4. Clean 3D Head & Jawline Silhouette (no interior facial clutter).
    let face_r = if is_male {
        Vec3::new(5.25, 5.65, 5.0)
    } else {
        Vec3::new(5.1, 5.5, 4.9)
    };
    if let Some((t_hit, local_p, local_n)) = ray_ellipsoid_max_t(ro, rd, face_r) {
        // Male jaw stays squarer/broader to the angle before tapering to chin;
        // female jaw tapers earlier into a delicate V-chin.
        let jaw_factor = if is_male {
            if local_p.y > 2.2 {
                1.0 - ((local_p.y - 2.2) / 9.5).clamp(0.0, 0.22)
            } else {
                1.0
            }
        } else if local_p.y > 0.4 {
            1.0 - ((local_p.y - 0.4) / 10.0).clamp(0.0, 0.28)
        } else {
            1.0
        };
        let contour_r2 =
            (local_p.x / (face_r.x * jaw_factor)).powi(2) + (local_p.y / face_r.y).powi(2);
        if contour_r2 <= 1.06 && t_hit > best_z {
            let world_n = rot.mul_vec(local_n).norm();
            let grazing = 1.0 - world_n.dot(view_dir).max(0.0);
            let rim_contour = if contour_r2 >= 0.72 || grazing > 0.56 {
                let edge = ((contour_r2 - 0.72) / 0.34)
                    .clamp(0.0, 1.0)
                    .max(grazing.powf(1.8));
                let key_side = 0.72 + 0.28 * world_n.dot(key_light).max(0.0);
                (edge * key_side).clamp(0.0, 1.0)
            } else {
                0.0
            };

            best_z = t_hit;
            best_luma = rim_contour;
        }
    }

    // 5. Front Hair Crown & Swept Bangs shell (asymmetrical layered bangs for male).
    let crown_r = if is_male {
        Vec3::new(5.85, 6.05, 5.55)
    } else {
        Vec3::new(5.65, 5.85, 5.45)
    };
    if let Some((t_hit, local_p, local_n)) =
        ray_ellipsoid_max_t(ro.sub(Vec3::new(0.0, -0.45, 0.25)), rd, crown_r)
    {
        let bang_line = bang_edge_y(preset, local_p.x, hair_shear);
        let side_lock = if is_male {
            local_p.x.abs() > 4.25 && local_p.y < 0.75
        } else {
            local_p.x.abs() > 3.85 && local_p.y < 2.2
        };
        let in_crown = local_p.y < bang_line || side_lock;
        if in_crown && t_hit > best_z {
            let world_n = rot.mul_vec(local_n).norm();
            let hair_luma =
                shade_hair_surface(world_n, local_p, key_light, rim_light, view_dir, half_key, 1.0);
            best_z = t_hit;
            best_luma = hair_luma;
        }
    }

    (best_luma, best_z)
}

/// Scalloped multi-lock forehead bang boundary in head-local Y.
fn bang_edge_y(preset: AvatarPreset, lx: f32, hair_shear: f32) -> f32 {
    let shift = lx + hair_shear * 1.25;
    match preset {
        AvatarPreset::Female => {
            -1.15
                + (shift * 0.85).sin() * 0.72
                + (shift * 1.75).cos() * 0.34
                - (lx * 0.16).abs() * 0.35
        }
        AvatarPreset::Male => {
            // Clean diagonal side-parted swept bangs (neat & structured).
            -1.35 + lx * 0.16 + (shift * 0.75).sin() * 0.45
        }
    }
}

/// Kajiya-Kay-inspired hair shader with anisotropic "angel ring" specular band
/// and strong Fresnel rim separation against dark chatbox backgrounds.
fn shade_hair_surface(
    world_n: Vec3,
    local_p: Vec3,
    key_light: Vec3,
    rim_light: Vec3,
    view_dir: Vec3,
    half_key: Vec3,
    brightness: f32,
) -> f32 {
    let diff = world_n.dot(key_light).max(0.0);
    // Approximate vertical hair strand tangent along the crown surface.
    let tangent = Vec3::new(local_p.x * 0.08, 1.0, -local_p.y * 0.08).norm();
    let th = tangent.dot(half_key).clamp(-1.0, 1.0);
    let sin_th = (1.0 - th * th).max(0.0).sqrt();
    // Angel-ring highlight concentrated around the upper crown band.
    let crown_mask = (-((local_p.y + 2.3) / 1.85).powi(2)).exp();
    let angel_ring = sin_th.powf(14.0) * (0.28 + 0.72 * crown_mask);

    let fresnel = (1.0 - world_n.dot(view_dir).max(0.0)).powf(2.0);
    let rim = fresnel * (0.45 + 0.55 * world_n.dot(rim_light).max(0.0));

    ((0.28 + 0.42 * diff + 0.56 * angel_ring + 0.48 * rim) * brightness).clamp(0.0, 1.0)
}

/// Orthographic hit test against an axis-aligned ellipsoid centered at `z_center`.
fn hit_ellipsoid_ortho(xy: Vec3, r: Vec3, z_center: f32) -> Option<(f32, Vec3)> {
    let nx = xy.x / r.x;
    let ny = xy.y / r.y;
    let d2 = nx * nx + ny * ny;
    if d2 > 1.0 {
        return None;
    }
    let nz = (1.0 - d2).sqrt();
    let z = z_center + nz * r.z;
    let normal = Vec3::new(nx / r.x, ny / r.y, nz / r.z).norm();
    Some((z, normal))
}

/// Ray-ellipsoid intersection for `P(t) = ro + rd * t`, returning the front-most
/// (maximum `t`) hit along with local hit point and outward unit normal.
fn ray_ellipsoid_max_t(ro: Vec3, rd: Vec3, r: Vec3) -> Option<(f32, Vec3, Vec3)> {
    let q = Vec3::new(ro.x / r.x, ro.y / r.y, ro.z / r.z);
    let d = Vec3::new(rd.x / r.x, rd.y / r.y, rd.z / r.z);
    let a = d.dot(d);
    let b = q.dot(d);
    let c = q.dot(q) - 1.0;
    let disc = b * b - a * c;
    if disc < 0.0 || a < 1e-6 {
        return None;
    }
    let t = (-b + disc.sqrt()) / a;
    let hit = ro.add(rd.scale(t));
    let n = Vec3::new(
        hit.x / (r.x * r.x),
        hit.y / (r.y * r.y),
        hit.z / (r.z * r.z),
    )
    .norm();
    Some((t, hit, n))
}

/// Depth-tested 3D hair ribbon splatting with Kajiya-Kay strand lighting.
#[allow(clippy::too_many_arguments)]
fn splat_hair_ribbon(
    luma: &mut [f32],
    zbuf: &mut [f32],
    w_px: usize,
    h_px: usize,
    a: Vec3,
    b: Vec3,
    r0: f32,
    r1: f32,
    key_light: Vec3,
    rim_light: Vec3,
    half_key: Vec3,
) {
    let seg = b.sub(a);
    let tangent = seg.norm();
    // Kajiya-Kay strand diffuse + anisotropic specular.
    let tl = tangent.dot(key_light).clamp(-1.0, 1.0);
    let sin_tl = (1.0 - tl * tl).max(0.0).sqrt();
    let th = tangent.dot(half_key).clamp(-1.0, 1.0);
    let sin_th = (1.0 - th * th).max(0.0).sqrt();
    let tr = tangent.dot(rim_light).clamp(-1.0, 1.0);
    let sin_tr = (1.0 - tr * tr).max(0.0).sqrt();
    let base_luma = (0.24 + 0.42 * sin_tl + 0.44 * sin_th.powf(12.0) + 0.22 * sin_tr).clamp(0.0, 1.0);

    let max_r = r0.max(r1);
    let min_x = ((a.x.min(b.x) - max_r).floor() as isize).max(0) as usize;
    let max_x = ((a.x.max(b.x) + max_r).ceil() as isize).min(w_px as isize - 1) as usize;
    let min_y = ((a.y.min(b.y) - max_r).floor() as isize).max(0) as usize;
    let max_y = ((a.y.max(b.y) + max_r).ceil() as isize).min(h_px as isize - 1) as usize;

    let ab_x = b.x - a.x;
    let ab_y = b.y - a.y;
    let ab_len2 = (ab_x * ab_x + ab_y * ab_y).max(1e-4);

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f32 + 0.5;
            let t = (((fx - a.x) * ab_x + (fy - a.y) * ab_y) / ab_len2).clamp(0.0, 1.0);
            let cx = a.x + ab_x * t;
            let cy = a.y + ab_y * t;
            let cz = a.z + (b.z - a.z) * t;
            let rad = r0 + (r1 - r0) * t;
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            if dist <= rad {
                // Cylindrical cross-section depth bump + smooth edge coverage.
                let profile = (1.0 - (dist / rad).powi(2)).max(0.0).sqrt();
                let z = cz + profile * rad * 0.85;
                let idx = py * w_px + px;
                if z >= zbuf[idx] - 0.35 {
                    let shade = (base_luma * (0.72 + 0.28 * profile)).clamp(0.0, 1.0);
                    let alpha = ((rad - dist) / 0.55).clamp(0.0, 1.0);
                    if z > zbuf[idx] {
                        zbuf[idx] = z;
                        luma[idx] = luma[idx] * (1.0 - alpha) + shade * alpha;
                    } else {
                        luma[idx] = luma[idx].max(shade * alpha);
                    }
                }
            }
        }
    }
}

/// Ordered 4x4 Bayer dithering from continuous `[0.0, 1.0]` luminance into pure
/// fixed-width Unicode Braille (`U+2800..U+28FF`).
fn encode_braille_bayer(luma: &[f32], cols: usize, rows: usize) -> String {
    const BITS: [[u8; 2]; 4] = [
        [0x01, 0x08],
        [0x02, 0x10],
        [0x04, 0x20],
        [0x40, 0x80],
    ];
    let w_px = cols * 2;
    let mut out = String::with_capacity((cols + 1) * rows);
    for row in 0..rows {
        if row > 0 {
            out.push('\n');
        }
        for col in 0..cols {
            let mut mask = 0u8;
            for (dy, bit_row) in BITS.iter().enumerate() {
                let py = row * 4 + dy;
                for (dx, &bit) in bit_row.iter().enumerate() {
                    let px = col * 2 + dx;
                    let raw = luma[py * w_px + px];
                    if raw <= 0.02 {
                        continue;
                    }
                    // Gentle contrast boost so lit skin/angel-ring pop while hair stays rich halftone.
                    let mapped = raw.powf(0.82).clamp(0.0, 1.0);
                    let threshold = BAYER_4X4[py & 3][px & 3];
                    if mapped >= threshold {
                        mask |= bit;
                    }
                }
            }
            out.push(char::from_u32(0x2800 + u32::from(mask)).unwrap_or('\u{2800}'));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_portrait_stays_within_budget_pure_braille_and_animates() {
        let mut stage = AvatarStage::new(42, PetMood::Natural, AvatarPreset::Female);
        let start = Instant::now();
        let mut frames = Vec::new();
        for step in 0..8 {
            let now = start + Duration::from_millis(step * 1200);
            let frame = stage
                .render(
                    PetSettings {
                        style: super::super::PetStyle::DigitalAvatar,
                        avatar: AvatarPreset::Female,
                        mood: PetMood::Natural,
                    },
                    144,
                    7,
                    true,
                    now,
                )
                .expect("avatar should render on full stage");
            assert!(frame.chars().count() <= 144);
            assert!(frame.chars().count() >= 135);
            assert!(frame.lines().count() >= 6);
            assert!(
                frame
                    .chars()
                    .all(|ch| ch == '\n' || ('\u{2800}'..='\u{28FF}').contains(&ch)),
                "frame must contain only pure Braille glyphs and newlines"
            );
            frames.push(frame);
        }
        for (i, frame) in frames.iter().take(4).enumerate() {
            println!("--- 3D Bayer Braille frame {i} ---\n{frame}");
        }
        // Verify rich halftone shading variety (not just binary empty/solid).
        let unique_glyphs: std::collections::HashSet<char> = frames[2]
            .chars()
            .filter(|&c| c != '\n' && c != '\u{2800}')
            .collect();
        assert!(
            unique_glyphs.len() >= 10,
            "expected rich Bayer-dithered shading variety, got {} unique glyphs",
            unique_glyphs.len()
        );
        assert!(
            frames.windows(2).any(|pair| pair[0] != pair[1]),
            "3D avatar should visibly animate across OSC pushes"
        );
    }

    #[test]
    fn fast_and_slow_osc_cadences_both_advance_smoothly() {
        let mut slow = AvatarStage::new(7, PetMood::Happy, AvatarPreset::Male);
        let mut fast = AvatarStage::new(7, PetMood::Happy, AvatarPreset::Male);
        let t0 = Instant::now();
        let settings = PetSettings {
            style: super::super::PetStyle::DigitalAvatar,
            avatar: AvatarPreset::Male,
            mood: PetMood::Happy,
        };
        let mut slow_last = String::new();
        let mut fast_last = String::new();
        for i in 0..5 {
            slow_last = slow
                .render(settings, 144, 5, true, t0 + Duration::from_millis(i * 1200))
                .unwrap();
            fast_last = fast
                .render(settings, 144, 5, true, t0 + Duration::from_millis(i * 200))
                .unwrap();
        }
        assert!(slow_last.chars().count() <= 144);
        assert!(fast_last.chars().count() <= 144);
        assert!(slow.push_interval_s > 0.9);
        assert!(fast.push_interval_s < 0.7);
    }
}
