//! Real-time 3D cartoon-creature physics & `2x2` sub-pixel line-brush rasterizer
//! (`Sketch` / `简笔画`) targeting VRChat's built-in `Noto Sans CJK` (`1.000 em`
//! cells, `1.448 em` row pitch).
//!
//! Creatures (`AvatarPreset`):
//! - **`Octopus` (`小章鱼`)**: Plump mochi dome smoothly blended (`smin`) into 4 short,
//!   outward-curling stubby tentacles driven by 3D Verlet inertia, aquatic paddling
//!   waves, and volume-preserving squash-and-stretch.
//! - **`Cat` (`猫`)**: Clean, minimalist head-only cartoon design (zero limbs,
//!   zero tail, zero hands, zero whiskers) focused on a plump mochi face and **two
//!   large, independently animated 3D cat ears** driven by dedicated 2nd-order ear
//!   springs, spontaneous single/double ear flicks, rotational inertia, rhythmic beat
//!   bounces, and shy/sleepy airplane-ear (`飞机耳`) folds.
//! - **`Bunny` (`小兔子`)**: Adorable peeking mochi bunny framed low to showcase **two
//!   long, hollow, 2-DOF articulated bunny ears** driven by coupled proximal-droop &
//!   distal-fold springs—supporting tall alert ears, classic 1-ear mid-joint folds
//!   (`折耳`), bouncy happy V-ears, and arched hanging lop-ears (`垂耳`) alongside the cheeks.

use super::{AvatarPreset, PetMood, PetSettings, REFRESH_INTERVAL};
use std::time::{Duration, Instant};

const STEP: f32 = 0.04; // 25 Hz fixed-step 3D physics
/// Canonical simulation seconds to advance per OSC push when rate-limited,
/// preventing temporal strobing at ~1.2s–1.5s chatbox intervals.
const TARGET_SIM_STRIDE_PER_PUSH: f32 = 0.35;
const MAX_COLS: usize = 15;
const MAX_ROWS: usize = 9;
/// Exact `Noto Sans CJK` (`upem = 1000`, `hhea = 1160 - (-288) = 1448`) vertical
/// line pitch in `em` units, while each block glyph fills a `1.000 x 1.000 em` box.
pub(crate) const ROW_PITCH_EM: f32 = 1.448;
const TENTACLE_NODES: usize = 5;
const TENTACLE_COUNT: usize = 4;

/// Picks `(cols, rows)` that maximizes usable creature resolution within the
/// available `(budget, lines)` while reserving up to 2 zero-width `U+2069`
/// line-edge guards per row so `chars <= budget` holds unconditionally.
fn choose_canvas_grid(budget: usize, lines: usize) -> Option<(usize, usize)> {
    let max_rows = lines.min(MAX_ROWS);
    if max_rows < 4 {
        return None;
    }
    let mut best: Option<(usize, usize, f32)> = None;
    for rows in 4..=max_rows {
        let max_row_chars = budget.saturating_sub(rows - 1) / rows;
        let cols = max_row_chars.saturating_sub(2).min(MAX_COLS);
        if cols < 8 {
            continue;
        }
        let w_em = cols as f32;
        let h_em = (rows - 1) as f32 * ROW_PITCH_EM + 1.0;
        let aspect = w_em / h_em;
        let aspect_weight = if aspect < 1.05 {
            (aspect / 1.05) * 0.90
        } else if aspect <= 1.65 {
            1.0
        } else {
            (1.65 / aspect).powf(0.55)
        };
        let scale = (h_em / 19.6).min(w_em / 22.8);
        let subpixels = (cols * rows * 4) as f32;
        let score = scale * 100.0 + subpixels * 0.08 * aspect_weight;
        if best.is_none_or(|(_, _, s)| score > s) {
            best = Some((cols, rows, score));
        }
    }
    best.map(|(cols, rows, _)| (cols, rows))
}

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

    fn len(self) -> f32 {
        self.dot(self).sqrt()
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

#[derive(Clone, Copy)]
struct Rot3 {
    m: [[f32; 3]; 3],
}

impl Rot3 {
    fn from_euler(yaw: f32, pitch: f32, roll: f32) -> Self {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let (sr, cr) = roll.sin_cos();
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
}

// --- 2nd-Order Spring & 3D Verlet Tentacles ---------------------------------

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
struct Tentacle3D {
    anchor: Vec3,
    rest_dir: Vec3,
    seg_len: f32,
    phase: f32,
    nodes: [Vec3; TENTACLE_NODES],
    prev: [Vec3; TENTACLE_NODES],
}

impl Tentacle3D {
    fn new(anchor: Vec3, rest_dir: Vec3, seg_len: f32, phase: f32) -> Self {
        let dir = rest_dir.norm();
        let mut nodes = [Vec3::default(); TENTACLE_NODES];
        for (i, node) in nodes.iter_mut().enumerate() {
            *node = anchor.add(dir.scale(seg_len * i as f32));
        }
        Self {
            anchor,
            rest_dir: dir,
            seg_len,
            phase,
            nodes,
            prev: nodes,
        }
    }

    fn step(&mut self, head_center: Vec3, rot: Rot3, flow: Vec3, clock: f32, dt: f32) {
        let world_anchor = head_center.add(rot.mul_vec(self.anchor));
        let world_rest = rot.mul_vec(self.rest_dir);
        self.nodes[0] = world_anchor;
        self.prev[0] = world_anchor;

        let dt2 = dt * dt;
        for i in 1..TENTACLE_NODES {
            let cur = self.nodes[i];
            let prev = self.prev[i];
            let vel = cur.sub(prev).scale(0.84);
            let target = self.nodes[i - 1].add(world_rest.scale(self.seg_len));
            let stiffness = (24.0 - i as f32 * 2.5).max(10.0);
            let paddle = (clock * 2.8 + self.phase + i as f32 * 0.7).sin() * 4.2;
            let flow_scale = i as f32 * 0.40;
            let force = Vec3::new(
                (target.x - cur.x) * stiffness + flow.x * flow_scale + paddle,
                (target.y - cur.y) * stiffness + 18.0 + flow.y * flow_scale,
                (target.z - cur.z) * stiffness + flow.z * flow_scale,
            );
            self.prev[i] = cur;
            self.nodes[i] = cur.add(vel).add(force.scale(dt2));
        }

        for _ in 0..3 {
            self.nodes[0] = world_anchor;
            for i in 1..TENTACLE_NODES {
                let p0 = self.nodes[i - 1];
                let p1 = self.nodes[i];
                let delta = p1.sub(p0);
                let dist = delta.len().max(0.001);
                let diff = (dist - self.seg_len) / dist;
                if i == 1 {
                    self.nodes[i] = p1.sub(delta.scale(diff));
                } else {
                    self.nodes[i - 1] = p0.add(delta.scale(diff * 0.25));
                    self.nodes[i] = p1.sub(delta.scale(diff * 0.75));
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
    PlayfulShake,
    ContentSigh,
    ShyGlance,
    SleepyDoze,
    MusicGroove,
}

#[derive(Clone, Copy)]
struct KeyPose {
    t: f32,
    lean_x: f32,
    lean_y: f32,
    yaw: f32,
    pitch: f32,
    roll: f32,
    squash: f32,
    flow_x: f32,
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
                    squash: lerp(a.squash, b.squash),
                    flow_x: lerp(a.flow_x, b.flow_x),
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
        squash: p.squash,
        flow_x: p.flow_x * side,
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
    body_squash: Spring,
    /// Independent underdamped 2nd-order springs for left & right ears (root droop/airplane angle + distal bunny knee-fold).
    ear_left: Spring,
    ear_right: Spring,
    ear_bend_left: Spring,
    ear_bend_right: Spring,
    ear_twitch_until: f32,
    ear_twitch_next: f32,
    ear_twitch_impulse: (f32, f32),
    ear_bend_impulse: (f32, f32),
    tentacles: [Tentacle3D; TENTACLE_COUNT],
    random: u64,
    accumulated: f32,
    push_interval_s: f32,
    last_visible: Option<Instant>,
}

fn build_tentacles() -> [Tentacle3D; TENTACLE_COUNT] {
    [
        Tentacle3D::new(Vec3::new(-3.05, 1.65, 0.2), Vec3::new(-0.35, 0.92, 0.1), 0.72, 0.0),
        Tentacle3D::new(Vec3::new(-1.05, 1.75, 0.6), Vec3::new(-0.10, 0.98, 0.15), 0.74, 1.3),
        Tentacle3D::new(Vec3::new(1.05, 1.75, 0.6), Vec3::new(0.10, 0.98, 0.15), 0.74, 2.6),
        Tentacle3D::new(Vec3::new(3.05, 1.65, 0.2), Vec3::new(0.35, 0.92, 0.1), 0.72, 3.9),
    ]
}

impl AvatarStage {
    pub(crate) fn new(seed: u64, mood: PetMood, preset: AvatarPreset) -> Self {
        let (base_ear, base_bend) = match (preset, mood) {
            (AvatarPreset::Bunny, PetMood::Shy) => (0.86, 0.0),
            (AvatarPreset::Bunny, PetMood::Sleepy) => (1.00, 0.0),
            (AvatarPreset::Bunny, PetMood::Happy) => (0.07, 0.14),
            (AvatarPreset::Bunny, PetMood::Natural) => (0.00, 0.0),
            (_, PetMood::Shy) => (0.70, 0.0),
            (_, PetMood::Sleepy) => (0.66, 0.0),
            (_, PetMood::Happy) => (-0.14, 0.0),
            (_, PetMood::Natural) => (-0.10, 0.0),
        };
        let mut ear_left = Spring::new(48.0, 6.2);
        let mut ear_right = Spring::new(48.0, 6.2);
        ear_left.pos = base_ear;
        ear_right.pos = base_ear;
        let mut ear_bend_left = Spring::new(34.0, 4.8);
        let mut ear_bend_right = Spring::new(34.0, 4.8);
        ear_bend_left.pos = base_bend;
        ear_bend_right.pos = base_bend;

        let mut stage = Self {
            mood,
            preset,
            mode: MotionMode::CalmIdle,
            mode_side: 1.0,
            mode_time: 0.0,
            mode_duration: 4.5,
            clock: 0.0,
            head_x: Spring::new(18.0, 5.6),
            head_y: Spring::new(18.0, 5.6),
            head_yaw: Spring::new(20.0, 5.8),
            head_pitch: Spring::new(22.0, 6.0),
            head_roll: Spring::new(22.0, 6.0),
            body_squash: Spring::new(24.0, 5.8),
            ear_left,
            ear_right,
            ear_bend_left,
            ear_bend_right,
            ear_twitch_until: 0.0,
            ear_twitch_next: 1.2,
            ear_twitch_impulse: (0.0, 0.0),
            ear_bend_impulse: (0.0, 0.0),
            tentacles: build_tentacles(),
            random: seed.max(1),
            accumulated: 0.0,
            push_interval_s: REFRESH_INTERVAL.as_secs_f32(),
            last_visible: None,
        };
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

    fn pick_mode(&mut self, music: bool) {
        const HAPPY_IDLE_POOL: &[MotionMode] = &[
            MotionMode::CalmIdle,
            MotionMode::WarmNod,
            MotionMode::CuriousTilt,
            MotionMode::GlanceAndHold,
            MotionMode::PlayfulShake,
            MotionMode::ContentSigh,
        ];
        const HAPPY_MUSIC_POOL: &[MotionMode] = &[
            MotionMode::MusicGroove,
            MotionMode::WarmNod,
            MotionMode::PlayfulShake,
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
            MotionMode::PlayfulShake,
            MotionMode::GlanceAndHold,
        ];
        const NATURAL_POOL: &[MotionMode] = &[
            MotionMode::CalmIdle,
            MotionMode::GlanceAndHold,
            MotionMode::CuriousTilt,
            MotionMode::WarmNod,
            MotionMode::PlayfulShake,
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
            MotionMode::PlayfulShake => 4.6,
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
            MotionMode::MusicGroove | MotionMode::WarmNod | MotionMode::PlayfulShake
        );
        if self.mode_time >= self.mode_duration
            || (music && self.mood == PetMood::Natural && !music_mode)
        {
            self.pick_mode(music);
        }

        const GLANCE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 0.85, lean_x: 0.5, lean_y: -0.1, yaw: 0.36, pitch: -0.04, roll: 0.07, squash: -0.03, flow_x: -6.0 },
            KeyPose { t: 3.1, lean_x: 0.5, lean_y: -0.1, yaw: 0.34, pitch: -0.03, roll: 0.06, squash: 0.0, flow_x: 4.0 },
            KeyPose { t: 4.1, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.02, flow_x: 5.0 },
            KeyPose { t: 5.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
        ];
        const CURIOUS_TILT_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 0.9, lean_x: 0.8, lean_y: 0.1, yaw: 0.14, pitch: -0.07, roll: 0.22, squash: -0.04, flow_x: -8.0 },
            KeyPose { t: 3.2, lean_x: 0.8, lean_y: 0.1, yaw: 0.14, pitch: -0.06, roll: 0.21, squash: -0.02, flow_x: 5.0 },
            KeyPose { t: 4.2, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.02, flow_x: 4.0 },
            KeyPose { t: 4.8, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
        ];
        const WARM_NOD_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.08, pitch: -0.03, roll: 0.05, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 0.42, lean_x: 0.0, lean_y: 0.45, yaw: 0.08, pitch: 0.22, roll: 0.05, squash: 0.08, flow_x: 0.0 },
            KeyPose { t: 0.92, lean_x: 0.0, lean_y: -0.15, yaw: 0.08, pitch: -0.05, roll: 0.06, squash: -0.05, flow_x: 3.0 },
            KeyPose { t: 1.32, lean_x: 0.0, lean_y: 0.32, yaw: 0.08, pitch: 0.16, roll: 0.05, squash: 0.06, flow_x: 0.0 },
            KeyPose { t: 1.85, lean_x: 0.0, lean_y: -0.1, yaw: 0.10, pitch: -0.03, roll: 0.08, squash: -0.02, flow_x: 4.0 },
            KeyPose { t: 4.4, lean_x: 0.0, lean_y: -0.05, yaw: 0.08, pitch: -0.02, roll: 0.06, squash: 0.0, flow_x: 2.0 },
        ];
        const PLAYFUL_SHAKE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 0.65, lean_x: -0.5, lean_y: 0.2, yaw: -0.18, pitch: 0.08, roll: -0.10, squash: 0.06, flow_x: -5.0 },
            KeyPose { t: 1.25, lean_x: 0.9, lean_y: -0.35, yaw: 0.28, pitch: -0.10, roll: 0.18, squash: -0.08, flow_x: 26.0 },
            KeyPose { t: 2.2, lean_x: 0.35, lean_y: -0.1, yaw: 0.16, pitch: -0.04, roll: 0.09, squash: 0.03, flow_x: 6.0 },
            KeyPose { t: 4.6, lean_x: 0.15, lean_y: 0.0, yaw: 0.08, pitch: 0.0, roll: 0.04, squash: 0.0, flow_x: 2.0 },
        ];
        const CONTENT_SIGH_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 1.5, lean_x: 0.0, lean_y: -0.55, yaw: 0.05, pitch: -0.14, roll: 0.05, squash: -0.09, flow_x: 5.0 },
            KeyPose { t: 2.0, lean_x: 0.0, lean_y: -0.50, yaw: 0.05, pitch: -0.13, roll: 0.06, squash: -0.08, flow_x: 4.0 },
            KeyPose { t: 3.3, lean_x: 0.2, lean_y: 0.35, yaw: 0.08, pitch: 0.06, roll: 0.09, squash: 0.08, flow_x: 2.0 },
            KeyPose { t: 5.0, lean_x: 0.0, lean_y: 0.05, yaw: 0.04, pitch: 0.02, roll: 0.04, squash: 0.01, flow_x: 0.0 },
        ];
        const SHY_GLANCE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.0, yaw: 0.0, pitch: 0.0, roll: 0.0, squash: 0.0, flow_x: 0.0 },
            KeyPose { t: 1.0, lean_x: -0.6, lean_y: 0.55, yaw: -0.32, pitch: 0.18, roll: -0.14, squash: 0.07, flow_x: 3.0 },
            KeyPose { t: 3.1, lean_x: -0.6, lean_y: 0.58, yaw: -0.30, pitch: 0.19, roll: -0.14, squash: 0.06, flow_x: 2.0 },
            KeyPose { t: 4.1, lean_x: -0.2, lean_y: 0.30, yaw: -0.06, pitch: 0.10, roll: -0.08, squash: 0.03, flow_x: 0.0 },
            KeyPose { t: 5.4, lean_x: -0.1, lean_y: 0.15, yaw: -0.04, pitch: 0.05, roll: -0.04, squash: 0.01, flow_x: 0.0 },
        ];
        const SLEEPY_DOZE_KEYS: &[KeyPose] = &[
            KeyPose { t: 0.0, lean_x: 0.0, lean_y: 0.2, yaw: 0.04, pitch: 0.08, roll: 0.05, squash: 0.02, flow_x: 0.0 },
            KeyPose { t: 3.4, lean_x: 0.35, lean_y: 1.30, yaw: 0.12, pitch: 0.30, roll: 0.18, squash: 0.09, flow_x: 0.0 },
            KeyPose { t: 3.78, lean_x: -0.1, lean_y: -0.35, yaw: -0.02, pitch: -0.08, roll: -0.02, squash: -0.08, flow_x: -6.0 },
            KeyPose { t: 4.7, lean_x: 0.0, lean_y: 0.15, yaw: 0.02, pitch: 0.06, roll: 0.04, squash: 0.01, flow_x: 0.0 },
            KeyPose { t: 6.4, lean_x: 0.2, lean_y: 0.75, yaw: 0.08, pitch: 0.18, roll: 0.11, squash: 0.06, flow_x: 0.0 },
        ];

        let pose = match self.mode {
            MotionMode::CalmIdle => KeyPose {
                t: self.mode_time,
                lean_x: 0.0,
                lean_y: 0.0,
                yaw: (self.clock * 0.28).sin() * 0.08,
                pitch: (self.clock * 0.22).cos() * 0.03,
                roll: (self.clock * 0.24).sin() * 0.04,
                squash: 0.0,
                flow_x: 0.0,
            },
            MotionMode::GlanceAndHold => eval_track(self.mode_time, GLANCE_KEYS, self.mode_side),
            MotionMode::CuriousTilt => eval_track(self.mode_time, CURIOUS_TILT_KEYS, self.mode_side),
            MotionMode::WarmNod => eval_track(self.mode_time, WARM_NOD_KEYS, self.mode_side),
            MotionMode::PlayfulShake => {
                eval_track(self.mode_time, PLAYFUL_SHAKE_KEYS, self.mode_side)
            }
            MotionMode::ContentSigh => eval_track(self.mode_time, CONTENT_SIGH_KEYS, self.mode_side),
            MotionMode::ShyGlance => eval_track(self.mode_time, SHY_GLANCE_KEYS, self.mode_side),
            MotionMode::SleepyDoze => eval_track(self.mode_time, SLEEPY_DOZE_KEYS, self.mode_side),
            MotionMode::MusicGroove => {
                let phase = (self.mode_time % 0.92) / 0.92;
                let downbeat = if phase < 0.28 {
                    smoothstep5(phase / 0.28)
                } else {
                    1.0 - smoothstep5((phase - 0.28) / 0.72)
                };
                let bar = (self.mode_time * std::f32::consts::TAU / 3.68).sin();
                KeyPose {
                    t: self.mode_time,
                    lean_x: bar * 1.10,
                    lean_y: downbeat * 0.70 - 0.15,
                    yaw: bar * 0.18,
                    pitch: -0.04 + downbeat * 0.18,
                    roll: bar * 0.13,
                    squash: downbeat * 0.10 - 0.04,
                    flow_x: -bar * 10.0,
                }
            }
        };

        let breath = (self.clock * std::f32::consts::TAU / 3.8).sin();
        let pivot_x = pose.roll.sin() * 1.6 + pose.yaw.sin() * 0.45;
        let pivot_y = (1.0 - pose.roll.cos()) * 0.8 + pose.pitch.sin() * 0.65;

        self.head_x.step(pose.lean_x + pivot_x, STEP);
        self.head_y.step(pose.lean_y + pivot_y - breath * 0.22, STEP);
        self.head_yaw.step(pose.yaw, STEP);
        self.head_pitch.step(pose.pitch - breath * 0.02, STEP);
        self.head_roll.step(pose.roll, STEP);
        self.body_squash.step(pose.squash + breath * 0.035, STEP);

        // --- Independent Lively 3D Cat / Bunny Ear Kinematics & Twitches -----
        if self.preset == AvatarPreset::Bunny {
            if self.clock >= self.ear_twitch_next {
                let pattern = self.roll() % 5;
                let fold_amp = 0.82 + self.roll_f32() * 0.16;
                // Spontaneous single-ear mid-joint fold (`折耳`) or quick asymmetric ear flick
                self.ear_bend_impulse = match pattern {
                    0 | 1 => (fold_amp, 0.0),
                    2 | 3 => (0.0, fold_amp),
                    _ => (fold_amp * 0.65, fold_amp * 0.25),
                };
                self.ear_twitch_impulse = match pattern {
                    0 | 1 => (0.03, 0.0),
                    2 | 3 => (0.0, 0.03),
                    _ => (-0.04, 0.04),
                };
                self.ear_twitch_until = self.clock + 0.55 + self.roll_f32() * 0.65;
                self.ear_twitch_next = self.clock + 1.9 + self.roll_f32() * 2.4;
            }
            let ((tw_l, tw_r), (bw_l, bw_r)) = if self.clock < self.ear_twitch_until {
                (self.ear_twitch_impulse, self.ear_bend_impulse)
            } else {
                ((0.0, 0.0), (0.0, 0.0))
            };

            let (mut droop_l, mut droop_r, mut bend_l, mut bend_r): (f32, f32, f32, f32) =
                match self.mood {
                PetMood::Shy => (0.86, 0.86, 0.0, 0.0),
                PetMood::Sleepy => (1.00, 1.00, 0.0, 0.0),
                PetMood::Happy => (0.07, 0.07, 0.14, 0.14),
                PetMood::Natural => (0.00, 0.00, 0.0, 0.0),
            };

            match self.mode {
                MotionMode::CuriousTilt => {
                    // Classic 1-Ear Fold: tilted side folds halfway over while other ear stands tall!
                    if self.mode_side > 0.0 {
                        droop_l = 0.0;
                        bend_l = 0.0;
                        droop_r = droop_r.max(0.02);
                        bend_r = 0.95;
                    } else {
                        droop_r = 0.0;
                        bend_r = 0.0;
                        droop_l = droop_l.max(0.02);
                        bend_l = 0.95;
                    }
                }
                MotionMode::GlanceAndHold if (0.7..=3.5).contains(&self.mode_time) => {
                    if self.mode_side > 0.0 {
                        bend_r = bend_r.max(0.88);
                    } else {
                        bend_l = bend_l.max(0.88);
                    }
                }
                MotionMode::MusicGroove | MotionMode::WarmNod => {
                    let wave = (self.clock * 6.2).sin();
                    droop_l = (droop_l + wave.max(0.0) * 0.16).min(0.45);
                    droop_r = (droop_r + (-wave).max(0.0) * 0.16).min(0.45);
                    bend_l = (bend_l + wave.max(0.0) * 0.62).clamp(0.0, 0.85);
                    bend_r = (bend_r + (-wave).max(0.0) * 0.62).clamp(0.0, 0.85);
                }
                MotionMode::PlayfulShake => {
                    let whip = (self.mode_time * 8.6).sin() * (-self.mode_time * 0.65).exp();
                    bend_l = (bend_l + whip.max(0.0) * 0.82).clamp(0.0, 0.95);
                    bend_r = (bend_r + (-whip).max(0.0) * 0.82).clamp(0.0, 0.95);
                    droop_l += whip.max(0.0) * 0.18;
                    droop_r += (-whip).max(0.0) * 0.18;
                }
                MotionMode::ShyGlance => {
                    droop_l = droop_l.max(0.86);
                    droop_r = droop_r.max(0.86);
                    if (3.4..=4.7).contains(&self.mode_time) {
                        // Shy 1-ear peek: lift one ear halfway up with a cute bent tip!
                        if self.mode_side >= 0.0 {
                            droop_r = 0.08;
                            bend_r = 0.82;
                        } else {
                            droop_l = 0.08;
                            bend_l = 0.82;
                        }
                    }
                }
                MotionMode::SleepyDoze => {
                    if (3.68..=4.18).contains(&self.mode_time) {
                        // Startled wake-catch: one ear snaps upright, one half-folded!
                        droop_l = 0.02;
                        droop_r = 0.06;
                        bend_l = 0.0;
                        bend_r = 0.85;
                    } else {
                        droop_l = droop_l.max(0.98);
                        droop_r = droop_r.max(0.98);
                    }
                }
                MotionMode::ContentSigh => {
                    if (1.2..=2.7).contains(&self.mode_time) {
                        droop_l = droop_l.max(0.82);
                        droop_r = droop_r.max(0.82);
                    }
                }
                MotionMode::CalmIdle | MotionMode::GlanceAndHold => {
                    droop_l += (self.clock * 1.1).sin() * 0.025;
                    droop_r += (self.clock * 1.3 + 1.4).sin() * 0.025;
                }
            }

            let roll_inertia = (-self.head_roll.vel * 0.15 - self.head_x.vel * 0.03).clamp(-0.22, 0.22);
            let vert_whip = (-self.head_y.vel * 0.08).clamp(-0.20, 0.30);
            self.ear_left
                .step((droop_l + tw_l + roll_inertia * 0.5).clamp(-0.06, 1.02), STEP);
            self.ear_right
                .step((droop_r + tw_r - roll_inertia * 0.5).clamp(-0.06, 1.02), STEP);
            self.ear_bend_left
                .step((bend_l + bw_l + vert_whip + roll_inertia).clamp(-0.15, 1.0), STEP);
            self.ear_bend_right
                .step((bend_r + bw_r + vert_whip - roll_inertia).clamp(-0.15, 1.0), STEP);
        } else {
            if self.clock >= self.ear_twitch_next {
                // Spontaneous feline ear flick: left ear, right ear, or quick asymmetric pair!
                let pattern = self.roll() % 5;
                let amp = 0.52 + self.roll_f32() * 0.24;
                self.ear_twitch_impulse = match pattern {
                    0 | 1 => (amp, -0.06),
                    2 | 3 => (-0.06, amp),
                    _ => (amp * 0.85, -amp * 0.30),
                };
                self.ear_twitch_until = self.clock + 0.22 + self.roll_f32() * 0.14;
                self.ear_twitch_next = self.clock + 1.6 + self.roll_f32() * 2.4;
            }
            let (tw_l, tw_r) = if self.clock < self.ear_twitch_until {
                self.ear_twitch_impulse
            } else {
                (0.0, 0.0)
            };

            let (mut base_l, mut base_r) = match self.mood {
                PetMood::Shy => (0.70, 0.70), // Airplane ears (`飞机耳`)
                PetMood::Sleepy => (0.66, 0.66),
                PetMood::Happy => (-0.14, -0.14),
                PetMood::Natural => (-0.10, -0.10),
            };

            match self.mode {
                MotionMode::CuriousTilt => {
                    if self.mode_side > 0.0 {
                        base_l -= 0.12;
                        base_r += 0.22;
                    } else {
                        base_r -= 0.12;
                        base_l += 0.22;
                    }
                }
                MotionMode::MusicGroove | MotionMode::WarmNod => {
                    let bop = (self.clock * 6.8).sin() * 0.24;
                    base_l += bop;
                    base_r -= bop;
                }
                MotionMode::PlayfulShake => {
                    let shake = (self.mode_time * 9.5).sin() * (-self.mode_time * 0.7).exp() * 0.45;
                    base_l += shake;
                    base_r -= shake;
                }
                MotionMode::ShyGlance => {
                    base_l = base_l.max(0.64);
                    base_r = base_r.max(0.64);
                    if (3.8..=4.6).contains(&self.mode_time) {
                        base_r -= 0.35;
                    }
                }
                MotionMode::SleepyDoze => {
                    if (3.68..=4.15).contains(&self.mode_time) {
                        base_l = -0.18;
                        base_r = -0.18;
                    } else {
                        base_l = base_l.max(0.62);
                        base_r = base_r.max(0.62);
                    }
                }
                MotionMode::ContentSigh => {
                    if (1.3..=2.6).contains(&self.mode_time) {
                        base_l += 0.32;
                        base_r += 0.32;
                    }
                }
                MotionMode::CalmIdle | MotionMode::GlanceAndHold => {
                    base_l += (self.clock * 1.15).sin() * 0.05;
                    base_r += (self.clock * 1.35 + 1.4).sin() * 0.05;
                }
            }

            let inertia = (-self.head_roll.vel * 0.16 - self.head_x.vel * 0.035).clamp(-0.35, 0.35);
            let target_l = (base_l + tw_l + inertia).clamp(-0.26, 0.84);
            let target_r = (base_r + tw_r - inertia).clamp(-0.26, 0.84);
            self.ear_left.step(target_l, STEP);
            self.ear_right.step(target_r, STEP);
        }

        // Step 3D Verlet octopus tentacles.
        let center = Vec3::new(self.head_x.pos, self.head_y.pos, 0.0);
        let rot = Rot3::from_euler(self.head_yaw.pos, self.head_pitch.pos, self.head_roll.pos);
        let flow = Vec3::new(
            (self.clock * 0.7).sin() * 5.5 + pose.flow_x,
            (self.clock * 0.9).cos() * 1.5,
            (self.clock * 0.5).cos() * 2.0,
        );
        for tent in &mut self.tentacles {
            tent.step(center, rot, flow, self.clock, STEP);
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

        Some(self.rasterize_sketch(cols, rows, music))
    }

    /// Evaluates the current 3D cartoon creature (`Octopus` or `Catgirl`) as a
    /// continuous 2D signed distance field (`d <= 0.0` inside) in subpixel coordinates.
    fn evaluate_creature_sdf(
        &self,
        cols: usize,
        rows: usize,
        music: bool,
    ) -> (Vec<f32>, CreatureFrame) {
        let w_px = cols * 2;
        let h_px = rows * 2;
        let dx_s = 0.50_f32;
        let dy_s = ROW_PITCH_EM * 0.5;
        let s = ((rows as f32 / 7.4).min(cols as f32 / 15.0)).clamp(0.52, 1.15);

        let yaw = self.head_yaw.pos;
        let pitch = self.head_pitch.pos;
        let roll = self.head_roll.pos;
        let (sr, cr) = roll.sin_cos();

        let squash =
            (self.body_squash.pos - self.head_y.vel * 0.02).clamp(-0.13, 0.13);
        let sx_scale = (1.0 + squash * 0.48) * s;
        let sy_scale = (1.0 - squash * 0.38) * s;

        let canvas_cx = w_px as f32 * 0.5 * dx_s;
        let cx0 = canvas_cx + (self.head_x.pos * 0.28 + yaw * 0.42) * s;
        let bunny_avg_droop = 0.5 * (self.ear_left.pos.max(0.0) + self.ear_right.pos.max(0.0));
        let cy_ratio = match self.preset {
            AvatarPreset::Octopus => 0.42,
            // Lower head center gives the large dynamic cat ears full headroom on top!
            AvatarPreset::Cat => 0.61,
            // Peeking mochi bunny: low head leaves a huge upper stage for long tall/folded ears,
            // gliding slightly higher as lop-ears droop down the sides!
            AvatarPreset::Bunny => {
                let peek_boost = if music || self.mood == PetMood::Happy {
                    -0.04
                } else {
                    0.0
                };
                0.94 - 0.14 * bunny_avg_droop + peek_boost
            }
        };
        let cy0 = h_px as f32 * cy_ratio * dy_s + (self.head_y.pos * 0.22 + pitch * 0.22) * s;

        let mut sdf = vec![10.0_f32; w_px * h_px];

        match self.preset {
            AvatarPreset::Octopus => {
                const TENT_ANCHORS: [f32; 4] = [-3.05, -1.05, 1.05, 3.05];
                let swim_speed = if music || self.mood == PetMood::Happy {
                    3.2
                } else if self.mood == PetMood::Sleepy {
                    1.1
                } else {
                    1.9
                };
                let phase = self.clock * swim_speed;
                let mut tent_curves = [([0.0_f32; 3], [0.0_f32; 3]); 4];
                for (ti, &ax) in TENT_ANCHORS.iter().enumerate() {
                    let sgn = if ax < 0.0 { -1.0 } else { 1.0 };
                    let outer = ax.abs() > 2.0;
                    let tent = &self.tentacles[ti];
                    let verlet_lag = ((tent.nodes[TENTACLE_NODES - 1].x - tent.nodes[0].x) * 0.32)
                        .clamp(-0.75, 0.75);
                    let sway = (phase + ti as f32 * 1.35).sin() * 0.48 + verlet_lag;
                    let bob = (phase * 1.1 + ti as f32 * 1.15).cos() * 0.20;

                    let p0x = ax * 0.92;
                    let p0y = 1.65;
                    let p1x = ax * if outer { 1.08 } else { 1.02 } + sway * 0.45;
                    let p1y = 2.95;
                    let curl = sgn * if outer { 1.05 } else { 0.25 } + sway * 0.80;
                    let p2x = ax + curl;
                    let p2y = if outer { 3.85 } else { 4.05 } + bob;
                    tent_curves[ti] = ([p0x, p1x, p2x], [p0y, p1y, p2y]);
                }

                for py in 0..h_px {
                    let y = (py as f32 + 0.5) * dy_s;
                    for px in 0..w_px {
                        let x = (px as f32 + 0.5) * dx_s;
                        let dx = x - cx0;
                        let dy = y - cy0;
                        let lx = (dx * cr + dy * sr) / sx_scale;
                        let ly = (-dx * sr + dy * cr) / sy_scale;

                        let bell_w = 4.35 + 0.35 * (ly / 2.5).clamp(-0.4, 0.9);
                        let bell_h = 3.45;
                        let d_dome = (((lx / bell_w).powi(2) + ((ly + 0.25) / bell_h).powi(2))
                            .sqrt()
                            - 1.0)
                            * 3.6;
                        let mut d_body = smax(d_dome, ly - 2.25, 0.65);

                        for &(xs, ys) in &tent_curves {
                            let mut best_dt = 10.0_f32;
                            for step_u in 0..=5 {
                                let u = step_u as f32 * 0.2;
                                let iu = 1.0 - u;
                                let bx = iu * iu * xs[0] + 2.0 * iu * u * xs[1] + u * u * xs[2];
                                let by = iu * iu * ys[0] + 2.0 * iu * u * ys[1] + u * u * ys[2];
                                let rad = 0.82 * (1.0 - 0.38 * u);
                                let dist = ((lx - bx).powi(2) + (ly - by).powi(2)).sqrt() - rad;
                                if dist < best_dt {
                                    best_dt = dist;
                                }
                            }
                            d_body = smin(d_body, best_dt, 0.42);
                        }
                        sdf[py * w_px + px] = d_body;
                    }
                }
            }
            AvatarPreset::Cat => {
                // Pure head-only cartoon cat: plump mochi face + two large, lively 3D cat ears
                // (zero body, zero tail, zero hands, zero whiskers, zero forehead clutter).
                let head_rx = 4.65_f32;
                let head_ry = 3.08_f32;
                let mut ears = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 2];
                for (idx, (side, fold)) in
                    [(-1.0_f32, self.ear_left.pos), (1.0_f32, self.ear_right.pos)]
                        .into_iter()
                        .enumerate()
                {
                    let foreshort = 1.0 - side * yaw * 0.14;
                    let in_x = side * 1.35 * foreshort + yaw * 0.34;
                    let in_y = -(head_ry - 0.42);
                    let out_x = side * (head_rx - 0.22) * foreshort + yaw * 0.24;
                    let out_y = -0.78;
                    let mid_x = 0.5 * (in_x + out_x);
                    let mid_y = 0.5 * (in_y + out_y);
                    let ang = side * (0.28 + fold * 0.88);
                    let ear_len = 4.00 * (1.0 - 0.08 * fold.abs());
                    let tip_x = mid_x + ang.sin() * ear_len;
                    let tip_y = mid_y - ang.cos() * ear_len;
                    ears[idx] = (in_x, in_y, out_x, out_y, tip_x, tip_y);
                }

                for py in 0..h_px {
                    let y = (py as f32 + 0.5) * dy_s;
                    for px in 0..w_px {
                        let x = (px as f32 + 0.5) * dx_s;
                        let dx = x - cx0;
                        let dy = y - cy0;
                        let lx = (dx * cr + dy * sr) / sx_scale;
                        let ly = (-dx * sr + dy * cr) / sy_scale;

                        let cheek_w = head_rx + 0.24 * (-((ly - 0.62) / 1.35).powi(2)).exp();
                        let ny = ly / head_ry;
                        let exp_y = if ny > 0.0 { 2.55 } else { 2.0 };
                        let r_norm =
                            ((lx / cheek_w).powi(2) + ny.abs().powf(exp_y)).sqrt();
                        let mut d = (r_norm - 1.0) * 3.2;

                        for &(in_x, in_y, out_x, out_y, tip_x, tip_y) in &ears {
                            let d_ear =
                                sd_triangle(lx, ly, in_x, in_y, out_x, out_y, tip_x, tip_y) - 0.16;
                            d = smin(d, d_ear, 0.24);
                        }
                        sdf[py * w_px + px] = d;
                    }
                }
            }
            AvatarPreset::Bunny => {
                // Peeking round mochi bunny with two long, hollow, 2-DOF articulated ears
                // capable of standing tall, folding halfway over (`折耳`), or fountain-arching
                // into long hanging lop ears (`垂耳`) cleanly separated from the cheeks.
                const EAR_STEPS: usize = 20;
                let head_rx = 4.30 - 0.15 * bunny_avg_droop;
                let head_ry = 3.35_f32;

                let mut ear_polylines = [[(0.0_f32, 0.0_f32, 0.0_f32); EAR_STEPS + 1]; 2];
                for (idx, (side, droop, bend)) in [
                    (-1.0_f32, self.ear_left.pos, self.ear_bend_left.pos),
                    (1.0_f32, self.ear_right.pos, self.ear_bend_right.pos),
                ]
                .into_iter()
                .enumerate()
                {
                    let d_clamped = droop.clamp(-0.08, 1.05);
                    let d_pos = d_clamped.max(0.0);
                    let b_pos = bend.clamp(-0.25, 1.05);
                    let foreshort = 1.0 - side * yaw * 0.10;

                    let root_x = side * (1.68 + 0.84 * d_pos) * foreshort + yaw * 0.22;
                    let nx = (root_x.abs() / head_rx).min(0.90);
                    let surface_y = -head_ry * (1.0 - nx * nx).max(0.05).sqrt();
                    let mut bx = root_x;
                    let mut by = surface_y + 0.30;

                    let total_len = 7.55 + 1.15 * d_pos;
                    let ds = total_len / EAR_STEPS as f32;
                    let d_curve = d_pos.powf(0.82);

                    for step_i in 0..=EAR_STEPS {
                        let u = step_i as f32 / EAR_STEPS as f32;
                        let hinge_t = ((u - 0.35) / 0.30).clamp(0.0, 1.0);
                        let hinge_s = hinge_t * hinge_t * (3.0 - 2.0 * hinge_t);

                        let upright_theta =
                            0.06 * (1.0 - 0.5 * u * u) + d_clamped.min(0.0) * 0.35;
                        let lop_t = (u / 0.46).min(1.0);
                        let lop_s = lop_t * lop_t * (3.0 - 2.0 * lop_t);
                        let lop_theta = 0.84 + 2.20 * lop_s;

                        let base_theta = upright_theta * (1.0 - d_curve) + lop_theta * d_curve;
                        let fold_add = b_pos * (1.0 - d_curve) * 2.22 * hinge_s;
                        let theta = side * (base_theta + fold_add).clamp(-0.25, 3.06);

                        let rad = 0.88
                            + 0.07 * (u * std::f32::consts::PI * 0.80).sin()
                            - 0.30 * u.powi(4);
                        ear_polylines[idx][step_i] = (bx, by, rad);
                        if step_i < EAR_STEPS {
                            bx += theta.sin() * ds;
                            by -= theta.cos() * ds;
                        }
                    }
                }

                for py in 0..h_px {
                    let y = (py as f32 + 0.5) * dy_s;
                    for px in 0..w_px {
                        let x = (px as f32 + 0.5) * dx_s;
                        let dx = x - cx0;
                        let dy = y - cy0;
                        let lx = (dx * cr + dy * sr) / sx_scale;
                        let ly = (-dx * sr + dy * cr) / sy_scale;

                        let cheek_w = head_rx + 0.22 * (-((ly - 0.85) / 1.55).powi(2)).exp();
                        let ny = ly / head_ry;
                        let exp_y = if ny > 0.0 { 2.3 } else { 2.0 };
                        let r_norm =
                            ((lx / cheek_w).powi(2) + ny.abs().powf(exp_y)).sqrt();
                        let mut d = (r_norm - 1.0) * 3.3;

                        for pts in &ear_polylines {
                            for &(bx, by, rad) in pts {
                                let d_pt = ((lx - bx).powi(2) + (ly - by).powi(2)).sqrt() - rad;
                                if d_pt < d {
                                    d = d_pt;
                                }
                            }
                        }
                        sdf[py * w_px + px] = d;
                    }
                }
            }
        }

        (
            sdf,
            CreatureFrame {
                dx_s,
                dy_s,
                cx0,
                cy0,
                sx_scale,
                sy_scale,
                cr,
                sr,
                yaw,
                pitch,
            },
        )
    }

    /// Clean 1-bit cartoon line-art (`简笔画`) using `2x2` quadrant blocks strictly
    /// as geometric pixel brushes.
    fn rasterize_sketch(&self, cols: usize, rows: usize, music: bool) -> String {
        let w_px = cols * 2;
        let h_px = rows * 2;
        let (sdf, tf) = self.evaluate_creature_sdf(cols, rows, music);
        let mut inside: Vec<bool> = sdf.iter().map(|&d| d <= 0.0).collect();

        // Keep bottom mochi chin completely free of isolated 1-subpixel spikes on head tilts.
        if self.preset == AvatarPreset::Cat {
            for py in ((h_px / 2)..h_px).rev() {
                for px in 1..(w_px.saturating_sub(1)) {
                    let idx = py * w_px + px;
                    if inside[idx] && !inside[idx - 1] && !inside[idx + 1] {
                        inside[idx] = false;
                    }
                }
            }
        }

        // Extract crisp 1-subpixel continuous inner silhouette outline.
        // For peeking Bunny, keep the bottom edge open (`open_bottom`) when the lower face extends below the frame.
        let open_bottom = self.preset == AvatarPreset::Bunny;
        let mut ink = vec![false; w_px * h_px];
        for py in 0..h_px {
            for px in 0..w_px {
                if !inside[py * w_px + px] {
                    continue;
                }
                let neighbors: [(isize, isize); 4] = [
                    (py as isize - 1, px as isize),
                    (py as isize + 1, px as isize),
                    (py as isize, px as isize - 1),
                    (py as isize, px as isize + 1),
                ];
                for (npy, npx) in neighbors {
                    let out_nb = if npy >= 0
                        && (npy as usize) < h_px
                        && npx >= 0
                        && (npx as usize) < w_px
                    {
                        !inside[npy as usize * w_px + npx as usize]
                    } else if open_bottom && npy >= h_px as isize {
                        false
                    } else {
                        true
                    };
                    if out_nb {
                        ink[py * w_px + px] = true;
                        break;
                    }
                }
            }
        }

        // 3D-projected geometric cartoon eyes on the face sphere (zero symbolic ASCII glyphs).
        let blink_phase = (self.clock * 0.23 + ((self.random & 0xff) as f32) * 0.007).fract();
        let blinking = blink_phase < 0.045;
        #[derive(Clone, Copy)]
        enum SketchEye {
            OpenPill,
            SmileArch,
            RestingLid,
            ShyPill,
        }
        let eye_kind = match self.mood {
            PetMood::Happy => SketchEye::SmileArch,
            PetMood::Sleepy => SketchEye::RestingLid,
            PetMood::Shy if blinking => SketchEye::RestingLid,
            PetMood::Shy => SketchEye::ShyPill,
            PetMood::Natural if blinking => SketchEye::RestingLid,
            PetMood::Natural
                if music
                    || matches!(self.mode, MotionMode::MusicGroove | MotionMode::WarmNod) =>
            {
                SketchEye::SmileArch
            }
            PetMood::Natural if self.mode == MotionMode::SleepyDoze => SketchEye::RestingLid,
            PetMood::Natural
                if self.mode == MotionMode::ContentSigh
                    && (1.2..=2.4).contains(&self.mode_time) =>
            {
                SketchEye::RestingLid
            }
            PetMood::Natural if self.mode == MotionMode::ShyGlance => SketchEye::ShyPill,
            PetMood::Natural => SketchEye::OpenPill,
        };

        let (ey_base, sphere_r, min_bottom_pad) = match self.preset {
            AvatarPreset::Octopus => (0.36, 3.65, 3_usize),
            AvatarPreset::Cat => (0.45, 3.80, 2_usize),
            AvatarPreset::Bunny => (-0.92, 3.35, 1_usize),
        };
        let ey_local = ey_base + tf.pitch * 0.88;
        let eye_world = |side: f32| -> (f32, f32) {
            let theta = side * 0.44 + tf.yaw * 0.85;
            let ex = sphere_r * theta.sin();
            (
                tf.cx0 + ex * tf.sx_scale * tf.cr - ey_local * tf.sy_scale * tf.sr,
                tf.cy0 + ex * tf.sx_scale * tf.sr + ey_local * tf.sy_scale * tf.cr,
            )
        };
        let (wx_l, wy_l) = eye_world(-1.0);
        let (wx_r, wy_r) = eye_world(1.0);
        let wy_mid = 0.5 * (wy_l + wy_r);
        let r_eye = ((wy_mid / tf.dy_s - 1.0) * 0.5)
            .round()
            .clamp(1.0, rows.saturating_sub(min_bottom_pad).max(1) as f32)
            as usize;
        let py_top = r_eye * 2;
        let py_bot = py_top + 1;

        let mut set_face_ink = |yy: usize, xx: isize| {
            if yy < h_px && xx >= 0 && (xx as usize) < w_px {
                let idx = yy * w_px + xx as usize;
                if inside[idx] && !ink[idx] {
                    ink[idx] = true;
                }
            }
        };

        for (side, wx) in [(-1.0_f32, wx_l), (1.0_f32, wx_r)] {
            let px_e = (wx / tf.dx_s - 0.5).round() as isize;
            match eye_kind {
                SketchEye::OpenPill => {
                    set_face_ink(py_top, px_e);
                    set_face_ink(py_bot, px_e);
                }
                SketchEye::SmileArch => {
                    set_face_ink(py_bot, px_e - 1);
                    set_face_ink(py_top, px_e);
                    set_face_ink(py_bot, px_e + 1);
                }
                SketchEye::RestingLid => {
                    let dx_in = if side < 0.0 { 1 } else { -1 };
                    set_face_ink(py_bot, px_e);
                    set_face_ink(py_bot, px_e + dx_in);
                }
                SketchEye::ShyPill => {
                    set_face_ink(py_top, px_e);
                    set_face_ink(py_bot, px_e);
                    let blush_x = px_e + if side > 0.0 { 2 } else { -2 };
                    set_face_ink(py_bot, blush_x);
                }
            }
        }

        encode_vrc_quadrant_bits(&ink, cols, rows)
    }
}

#[derive(Clone, Copy)]
struct CreatureFrame {
    dx_s: f32,
    dy_s: f32,
    cx0: f32,
    cy0: f32,
    sx_scale: f32,
    sy_scale: f32,
    cr: f32,
    sr: f32,
    yaw: f32,
    pitch: f32,
}

fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b * (1.0 - h) + a * h - k * h * (1.0 - h)
}

fn smax(a: f32, b: f32, k: f32) -> f32 {
    let h = (0.5 - 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b * (1.0 - h) + a * h + k * h * (1.0 - h)
}

/// Exact 2D signed distance to triangle `(ax, ay)-(bx, by)-(cx, cy)`.
fn sd_triangle(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    let (e0x, e0y) = (bx - ax, by - ay);
    let (e1x, e1y) = (cx - bx, cy - by);
    let (e2x, e2y) = (ax - cx, ay - cy);
    let (v0x, v0y) = (px - ax, py - ay);
    let (v1x, v1y) = (px - bx, py - by);
    let (v2x, v2y) = (px - cx, py - cy);

    let t0 = ((v0x * e0x + v0y * e0y) / (e0x * e0x + e0y * e0y + 1e-6)).clamp(0.0, 1.0);
    let t1 = ((v1x * e1x + v1y * e1y) / (e1x * e1x + e1y * e1y + 1e-6)).clamp(0.0, 1.0);
    let t2 = ((v2x * e2x + v2y * e2y) / (e2x * e2x + e2y * e2y + 1e-6)).clamp(0.0, 1.0);

    let (pq0x, pq0y) = (v0x - e0x * t0, v0y - e0y * t0);
    let (pq1x, pq1y) = (v1x - e1x * t1, v1y - e1y * t1);
    let (pq2x, pq2y) = (v2x - e2x * t2, v2y - e2y * t2);

    let s = (e0x * e2y - e0y * e2x).signum();
    let d_min = (pq0x * pq0x + pq0y * pq0y)
        .min(pq1x * pq1x + pq1y * pq1y)
        .min(pq2x * pq2x + pq2y * pq2y);

    let c0 = s * (v0x * e0y - v0y * e0x);
    let c1 = s * (v1x * e1y - v1y * e1x);
    let c2 = s * (v2x * e2y - v2y * e2x);
    let sgn = if c0.min(c1).min(c2) >= 0.0 { -1.0 } else { 1.0 };
    d_min.sqrt() * sgn
}

/// All 16 `2x2` Quadrant Block Elements (`1.000 em` square cells in VRChat's `Noto Sans CJK`).
/// Bit layout: `0x01` = UL, `0x02` = UR, `0x04` = LL, `0x08` = LR.
const QUADRANT_GLYPHS: [char; 16] = [
    '\u{3000}', // 0b0000: Ideographic Space (Noto Sans CJK width = 1000)
    '▘',        // 0b0001: UL
    '▝',        // 0b0010: UR
    '▀',        // 0b0011: UL + UR
    '▖',        // 0b0100: LL
    '▌',        // 0b0101: UL + LL
    '▞',        // 0b0110: UR + LL
    '▛',        // 0b0111: UL + UR + LL
    '▗',        // 0b1000: LR
    '▚',        // 0b1001: UL + LR
    '▐',        // 0b1010: UR + LR
    '▜',        // 0b1011: UL + UR + LR
    '▄',        // 0b1100: LL + LR
    '▙',        // 0b1101: UL + LL + LR
    '▟',        // 0b1110: UR + LL + LR
    '█',        // 0b1111: Full Block
];

/// Empty-contour zero-width anchor (`Noto Sans Regular` `gid = 2750`, `advance = 0`,
/// `glyf = 0 bytes`, non-whitespace) that prevents TextMeshPro center-alignment from
/// trimming outer `U+3000` cells without drawing any visible stroke.
const LINE_EDGE_GUARD: char = '\u{2069}';

fn push_guarded_row(out: &mut String, row_cells: &[char]) {
    if row_cells.first() == Some(&'\u{3000}') {
        out.push(LINE_EDGE_GUARD);
    }
    out.extend(row_cells.iter().copied());
    if row_cells.last() == Some(&'\u{3000}') {
        out.push(LINE_EDGE_GUARD);
    }
}

fn encode_vrc_quadrant_bits(ink: &[bool], cols: usize, rows: usize) -> String {
    let w_px = cols * 2;
    let mut out = String::with_capacity((cols + 3) * rows);
    let mut row_cells = Vec::with_capacity(cols);
    for row in 0..rows {
        if row > 0 {
            out.push('\n');
        }
        row_cells.clear();
        let py0 = row * 2;
        let py1 = py0 + 1;
        for col in 0..cols {
            let px0 = col * 2;
            let px1 = px0 + 1;
            let mask = u8::from(ink[py0 * w_px + px0])
                | (u8::from(ink[py0 * w_px + px1]) << 1)
                | (u8::from(ink[py1 * w_px + px0]) << 2)
                | (u8::from(ink[py1 * w_px + px1]) << 3);
            row_cells.push(QUADRANT_GLYPHS[usize::from(mask)]);
        }
        push_guarded_row(&mut out, &row_cells);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc::pet::PetStyle;

    #[test]
    fn legacy_presets_and_styles_deserialize_cleanly_to_sketch_creatures() {
        let octo: AvatarPreset = serde_json::from_str("\"Female\"").unwrap();
        let cat_from_male: AvatarPreset = serde_json::from_str("\"Male\"").unwrap();
        let cat_from_catgirl: AvatarPreset = serde_json::from_str("\"Catgirl\"").unwrap();
        let style: PetStyle = serde_json::from_str("\"DigitalAvatar\"").unwrap();
        assert_eq!(octo, AvatarPreset::Octopus);
        assert_eq!(cat_from_male, AvatarPreset::Cat);
        assert_eq!(cat_from_catgirl, AvatarPreset::Cat);
        assert_eq!(style, PetStyle::Sketch);
    }

    #[test]
    fn sketch_creatures_use_pure_quadrant_brushes_and_lively_ears() {
        for preset in [
            AvatarPreset::Octopus,
            AvatarPreset::Cat,
            AvatarPreset::Bunny,
        ] {
            for mood in [
                PetMood::Natural,
                PetMood::Happy,
                PetMood::Shy,
                PetMood::Sleepy,
            ] {
                let mut stage = AvatarStage::new(99, mood, preset);
                let start = Instant::now();
                let mut frames = Vec::new();
                let mut saw_asymmetric_ears = false;
                for step in 0..10 {
                    let frame = stage
                        .render(
                            PetSettings {
                                style: PetStyle::Sketch,
                                avatar: preset,
                                mood,
                            },
                            144,
                            7,
                            mood == PetMood::Happy,
                            start + Duration::from_millis(step * 1100),
                        )
                        .expect("sketch creature should render");
                    assert!(frame.chars().count() <= 144);
                    assert!(frame.chars().all(|ch| {
                        ch == '\n' || ch == LINE_EDGE_GUARD || QUADRANT_GLYPHS.contains(&ch)
                    }));
                    let ear_diff = (stage.ear_left.pos - stage.ear_right.pos).abs()
                        + (stage.ear_bend_left.pos - stage.ear_bend_right.pos).abs();
                    if ear_diff > 0.08 {
                        saw_asymmetric_ears = true;
                    }
                    frames.push(frame);
                }
                match preset {
                    AvatarPreset::Cat | AvatarPreset::Bunny => {
                        println!("--- {preset:?} Sketch ({mood:?}) ---\n{}", frames[2]);
                        assert!(
                            saw_asymmetric_ears,
                            "{preset:?} ears should exhibit independent asymmetric folds/twitches/bounces"
                        );
                    }
                    AvatarPreset::Octopus if mood == PetMood::Natural => {
                        println!("--- Octopus Sketch ({mood:?}) ---\n{}", frames[2]);
                    }
                    AvatarPreset::Octopus => {}
                }
                assert!(frames.windows(2).any(|pair| pair[0] != pair[1]));
            }
        }
    }

    #[test]
    fn fast_and_slow_osc_cadences_both_advance_smoothly() {
        let mut slow = AvatarStage::new(7, PetMood::Happy, AvatarPreset::Cat);
        let mut fast = AvatarStage::new(7, PetMood::Happy, AvatarPreset::Cat);
        let t0 = Instant::now();
        let settings = PetSettings {
            style: PetStyle::Sketch,
            avatar: AvatarPreset::Cat,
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
