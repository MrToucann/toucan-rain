//! Recorded rain loops and delayed thunder, mixed on a feeder thread. The script thread only
//! posts messages with `try_send`. Open-air rain is left entirely to the game.

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, SQRT_2, TAU};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pengvin_mod::audio::Audio;

use crate::env::Material;
use crate::squall::Rng;
use crate::wav::{self, Clip};

pub const RATE: f32 = 48_000.0;
pub const CHUNK_FRAMES: usize = 256;
pub const TARGET_FRAMES: usize = 1_152;
const SPEED_OF_SOUND: f32 = 343.0;
pub const MIN_STRIKE_M: f32 = 220.0;
pub const MAX_STRIKE_M: f32 = 3_200.0;
const CAR_GAIN: f32 = 0.42;
const METAL_GAIN: f32 = 0.32;
const LEAF_GAIN: f32 = 0.05;
const THUNDER_GAIN: f32 = 0.9;

/// The recordings in `sounds/`; a missing one silences only its own layer.
#[derive(Clone, Default)]
pub struct Samples {
    pub car_light: Option<Clip>,
    pub car_heavy: Option<Clip>,
    pub metal: Option<Clip>,
    pub thunder: [Option<Clip>; 2],
}

impl Samples {
    /// The samples and how many of the five loaded.
    pub fn load(dir: &Path) -> (Self, usize) {
        let get = |name: &str| wav::load(&dir.join(name));
        let s = Self {
            car_light: get("car_rain_light.wav"),
            car_heavy: get("car_rain_heavy.wav"),
            metal: get("metal_shelter.wav"),
            thunder: [get("thunder_1.wav"), get("thunder_2.wav")],
        };
        let count = [&s.car_light, &s.car_heavy, &s.metal]
            .into_iter()
            .chain(&s.thunder)
            .filter(|c| c.is_some())
            .count();
        (s, count)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Params {
    pub active: bool,
    pub rain: f32,
    pub roof: f32,
    pub foliage: f32,
    pub material: Material,
    pub in_vehicle: bool,
    pub seal: f32,
    pub speed: f32,
    pub indoor: bool,
    pub master: f32,
    pub cabin_gain: f32,
    pub shelter_gain: f32,
    pub thunder_gain: f32,
    pub underwater: bool,
}

impl Params {
    fn audible(&self) -> bool {
        self.active && self.master > 0.0
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Msg {
    Params(Params),
    /// `pan`: -1 left to 1 right.
    Thunder {
        distance_m: f32,
        pan: f32,
    },
    Reset,
}

pub fn thunder_delay_s(distance_m: f32) -> f32 {
    distance_m.clamp(MIN_STRIKE_M, MAX_STRIKE_M) / SPEED_OF_SOUND
}

/// Stereo pan of a strike. Bearings and yaw follow the game: radians, counterclockwise from north.
pub fn strike_pan(bearing: f32, camera_yaw: f32) -> f32 {
    -(bearing - camera_yaw).sin()
}

/// The cabin low-pass, per pole: 2200 Hz with windows and doors open, 300 Hz sealed.
pub fn cabin_hz(seal: f32) -> f32 {
    2_200.0 * (300.0f32 / 2_200.0).powf(seal.clamp(0.0, 1.0))
}

/// Stereo width of the car roof loop: 15% sealed, 70% open.
fn cabin_width(seal: f32) -> f32 {
    0.15 + 0.55 * (1.0 - seal.clamp(0.0, 1.0))
}

/// Air absorption: 1800 Hz close by, 260 Hz far away, 220 Hz indoors. A roofed cabin (`car` 0..1)
/// caps it between 550 Hz sealed and 1800 Hz open.
pub fn thunder_cutoff_hz(indoor: bool, car: f32, seal: f32, distance_m: f32) -> f32 {
    if indoor {
        return 220.0;
    }
    let out_hz = 260.0 + 1_540.0 * closeness(distance_m);
    let car_hz = 550.0 + (1.0 - seal.clamp(0.0, 1.0)) * 1_250.0;
    out_hz.min(out_hz + (car_hz - out_hz) * car.clamp(0.0, 1.0))
}

/// Thunder level inside a sealed car.
fn cabin_thunder_gain(car: f32, seal: f32) -> f32 {
    1.0 - 0.22 * car.clamp(0.0, 1.0) * seal.clamp(0.0, 1.0)
}

/// 0 for the farthest strike, 1 for the nearest.
fn closeness(distance_m: f32) -> f32 {
    let d = distance_m.clamp(MIN_STRIKE_M, MAX_STRIKE_M);
    1.0 - (d - MIN_STRIKE_M) / (MAX_STRIKE_M - MIN_STRIKE_M)
}

fn coef(hz: f32) -> f32 {
    1.0 - (-TAU * hz / RATE).exp()
}

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Transparent below 0.8, then eases into full scale.
fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        0.0
    } else if x.abs() <= 0.8 {
        x
    } else {
        x.signum() * (0.8 + 0.2 * ((x.abs() - 0.8) / 0.2).tanh())
    }
}

#[derive(Clone, Copy, Default)]
struct Pole(f32);

impl Pole {
    fn low(&mut self, x: f32, k: f32) -> f32 {
        self.0 += k * (x - self.0);
        self.0
    }

    fn high(&mut self, x: f32, k: f32) -> f32 {
        x - self.low(x, k)
    }
}

/// Paul Kellet's economy pink filter.
#[derive(Clone, Copy, Default)]
struct Pink([f32; 3]);

impl Pink {
    fn next(&mut self, white: f32) -> f32 {
        let [a, b, c] = &mut self.0;
        *a = 0.997_65 * *a + white * 0.099_046;
        *b = 0.963 * *b + white * 0.296_516_4;
        *c = 0.57 * *c + white * 1.052_691_3;
        (*a + *b + *c + white * 0.1848) * 0.2
    }
}

/// The next frame of a seamless loop.
fn looped(clip: &Option<Clip>, at: &mut usize) -> [f32; 2] {
    let Some(clip) = clip else { return [0.0; 2] };
    if clip.is_empty() {
        return [0.0; 2];
    }
    *at %= clip.len();
    let frame = clip[*at];
    *at += 1;
    frame
}

struct Thunder {
    wait: usize,
    clip: Clip,
    /// Position in source frames.
    at: f64,
    rate: f64,
    distance_m: f32,
    gain: [f32; 2],
    lpf: [[Pole; 2]; 2],
}

impl Thunder {
    /// The next stereo frame, or None once the recording has run out.
    fn next(&mut self, k: f32) -> Option<[f32; 2]> {
        let i = self.at as usize;
        let (a, b) = (*self.clip.get(i)?, *self.clip.get(i + 1)?);
        let t = (self.at - i as f64) as f32;
        // 30 ms in and 500 ms out, so neither end of the recording can click.
        let played = (self.at / self.rate) as f32 / RATE;
        let left = ((self.clip.len() as f64 - self.at) / self.rate) as f32 / RATE;
        let envelope = smoothstep(played / 0.03) * smoothstep(left / 0.5);
        self.at += self.rate;
        Some([0, 1].map(|c| {
            let mut x = a[c] + (b[c] - a[c]) * t;
            for pole in &mut self.lpf[c] {
                x = pole.low(x, k);
            }
            x * envelope * self.gain[c]
        }))
    }
}

pub struct Engine {
    target: Params,
    now: Params,
    /// Eased 0..1: inside a roofed vehicle.
    car: f32,
    /// Eased 0..1: on foot under metal.
    metal: f32,
    /// Eased 0..1: on foot outdoors.
    outside: f32,
    cabin_cutoff: f32,
    samples: Samples,
    rng: Rng,
    light_at: usize,
    heavy_at: usize,
    metal_at: usize,
    cabin_lpf: [[Pole; 4]; 2],
    leaf_pink: [Pink; 2],
    leaf_high: [Pole; 2],
    leaf_low: [Pole; 2],
    storms: Vec<Thunder>,
    next_clip: usize,
}

impl Engine {
    pub fn new(seed: u32, samples: Samples) -> Self {
        let mut rng = Rng::new(seed);
        let next_clip = (rng.next_u32() & 1) as usize;
        Self {
            target: Params::default(),
            now: Params::default(),
            car: 0.0,
            metal: 0.0,
            outside: 0.0,
            cabin_cutoff: cabin_hz(0.0),
            samples,
            rng,
            light_at: 0,
            heavy_at: 0,
            metal_at: 0,
            cabin_lpf: Default::default(),
            leaf_pink: Default::default(),
            leaf_high: Default::default(),
            leaf_low: Default::default(),
            storms: Vec::with_capacity(4),
            next_clip,
        }
    }

    pub fn set(&mut self, params: Params) {
        self.target = params;
    }

    /// Strikes nobody could hear are dropped, never saved for later.
    pub fn thunder(&mut self, distance_m: f32, pan: f32) {
        if !self.target.audible() || self.target.underwater || self.storms.len() >= 4 {
            return;
        }
        let first = self.next_clip & 1;
        self.next_clip = first + 1;
        let Some(clip) = self.samples.thunder[first]
            .clone()
            .or_else(|| self.samples.thunder[1 - first].clone())
        else {
            return;
        };
        let angle = (pan.clamp(-1.0, 1.0) * 0.8 + 1.0) * FRAC_PI_4;
        let level = (0.45 + 0.55 * closeness(distance_m)) * THUNDER_GAIN * SQRT_2;
        self.storms.push(Thunder {
            wait: (thunder_delay_s(distance_m) * RATE) as usize,
            clip,
            at: 0.0,
            rate: f64::from(self.rng.range(0.86, 1.14)),
            distance_m,
            gain: [angle.cos() * level, angle.sin() * level],
            lpf: Default::default(),
        });
    }

    pub fn reset(&mut self) {
        self.storms.clear();
        self.cabin_lpf = Default::default();
        self.leaf_high = Default::default();
        self.leaf_low = Default::default();
        // Fade back in from silence instead of replaying the old level.
        self.now.rain = 0.0;
        self.now.master = 0.0;
        self.now.roof = 0.0;
        self.car = 0.0;
        self.metal = 0.0;
        self.outside = 0.0;
    }

    /// Whether there is anything to hear.
    pub fn is_active(&self) -> bool {
        self.target.active
            && self.target.master > 0.0
            && (self.target.rain > 0.01 || self.now.rain > 0.01 || !self.storms.is_empty())
    }

    fn glide_params(&mut self) {
        let k = 1.0 - (-(CHUNK_FRAMES as f32) / RATE / 0.25).exp();
        // Rain level drifts on a slower atmospheric time constant than the snappy 0.25 s
        // glide used for everything else, so a shift from drizzle to rain takes seconds.
        let k_rain = 1.0 - (-(CHUNK_FRAMES as f32) / RATE / 3.0).exp();
        let t = self.target;
        let n = &mut self.now;
        n.rain += (t.rain - n.rain) * k_rain;
        let car = t.in_vehicle && !t.indoor;
        let outside = !t.in_vehicle && !t.indoor;
        let metal = outside && t.material == Material::Metal;
        for (v, to) in [
            (&mut n.roof, t.roof),
            (&mut n.foliage, t.foliage),
            (&mut n.seal, t.seal),
            (&mut n.speed, t.speed),
            (&mut n.cabin_gain, t.cabin_gain),
            (&mut n.shelter_gain, t.shelter_gain),
            (&mut n.thunder_gain, t.thunder_gain),
            (&mut n.master, if t.underwater { 0.0 } else { t.master }),
            (&mut self.car, f32::from(u8::from(car))),
            (&mut self.metal, f32::from(u8::from(metal))),
            (&mut self.outside, f32::from(u8::from(outside))),
            (&mut self.cabin_cutoff, cabin_hz(t.seal)),
        ] {
            *v += (to - *v) * k;
        }
        n.indoor = t.indoor;
    }

    /// Fills interleaved stereo.
    pub fn render(&mut self, out: &mut [f32]) {
        self.glide_params();
        let p = self.now;
        let rain = p.rain.clamp(0.0, 1.45);
        let norm = rain.clamp(0.0, 1.0);
        let roof = p.roof.clamp(0.0, 1.0);
        // Equal-power crossfade from the light loop to the heavy one.
        let blend = smoothstep((norm - 0.15) / 0.80) * FRAC_PI_2;
        let speed = 1.0 + 0.25 * (p.speed / 30.0).clamp(0.0, 1.0);
        let open = 1.1 - 0.1 * p.seal.clamp(0.0, 1.0);
        let car = self.car
            * (1.0 - roof)
            * rain.powf(1.45).min(1.4)
            * speed
            * open
            * p.cabin_gain
            * CAR_GAIN;
        let (light, heavy) = (car * blend.cos(), car * blend.sin());
        let metal = self.metal * roof * rain.powf(1.35) * p.shelter_gain * METAL_GAIN;
        let foliage = if p.foliage > 0.05 {
            p.foliage.min(1.0)
        } else {
            0.0
        };
        let leaves = self.outside * foliage * rain.powf(1.35) * p.shelter_gain * LEAF_GAIN;
        // Drizzle sounds delicate, a downpour drums with more body.
        let cabin_k = coef((self.cabin_cutoff * (0.80 + 0.30 * norm)).clamp(220.0, 2_800.0));
        let (leaf_high, leaf_low) = (coef(900.0), coef(3_500.0));
        let width = cabin_width(p.seal);

        for frame in out.as_chunks_mut::<2>().0 {
            let a = looped(&self.samples.car_light, &mut self.light_at);
            let b = looped(&self.samples.car_heavy, &mut self.heavy_at);
            let m = looped(&self.samples.metal, &mut self.metal_at);
            let storm = self.thunder_frame(p.thunder_gain);
            let raw: [f32; 2] = [0, 1].map(|i| a[i] * light + b[i] * heavy);
            let mid = 0.5 * (raw[0] + raw[1]);
            let side = 0.5 * (raw[0] - raw[1]);
            let cabin_in = [mid + side * width, mid - side * width];
            for i in 0..2 {
                let mut cabin = cabin_in[i];
                for pole in &mut self.cabin_lpf[i] {
                    cabin = pole.low(cabin, cabin_k);
                }
                let pink = self.leaf_pink[i].next(self.rng.unit() * 2.0 - 1.0);
                let low = self.leaf_low[i].low(pink, leaf_low);
                let rustle = self.leaf_high[i].high(low, leaf_high) * leaves;
                let mix = cabin + m[i] * metal + rustle + storm[i].tanh();
                frame[i] = soft_clip(mix * p.master);
            }
        }
    }

    fn thunder_frame(&mut self, gain: f32) -> [f32; 2] {
        let indoor = self.now.indoor;
        let (car, seal) = (self.car, self.now.seal.clamp(0.0, 1.0));
        let gain = gain * cabin_thunder_gain(car, seal);
        let mut sum = [0.0f32; 2];
        self.storms.retain_mut(|t| {
            if t.wait > 0 {
                t.wait -= 1;
                return true;
            }
            let k = coef(thunder_cutoff_hz(indoor, car, seal, t.distance_m));
            let Some(frame) = t.next(k) else {
                return false;
            };
            sum[0] += frame[0] * gain;
            sum[1] += frame[1] * gain;
            true
        });
        sum
    }
}

/// The rendered chunk and how much of it the stream has taken.
pub struct Residual {
    block: [f32; CHUNK_FRAMES * 2],
    at: usize,
}

impl Default for Residual {
    fn default() -> Self {
        Self {
            block: [0.0; CHUNK_FRAMES * 2],
            at: CHUNK_FRAMES * 2,
        }
    }
}

/// Writes chunks until the target is queued. A partial write is finished before rendering more.
pub fn fill(
    engine: &mut Engine,
    residual: &mut Residual,
    queued: impl Fn() -> usize,
    mut write: impl FnMut(&[f32]) -> usize,
) {
    for _ in 0..TARGET_FRAMES.div_ceil(CHUNK_FRAMES) {
        if residual.at == residual.block.len() {
            if queued() >= TARGET_FRAMES || !engine.is_active() {
                break;
            }
            engine.render(&mut residual.block);
            residual.at = 0;
        }
        let pending = &residual.block[residual.at..];
        // Whole stereo frames only.
        residual.at += write(pending).min(pending.len()) & !1;
        if residual.at < residual.block.len() {
            break;
        }
    }
}

/// Applies pending messages; true when queued audio must be dropped.
fn drain(engine: &mut Engine, inbox: &Receiver<Msg>, heard: &mut Instant) -> bool {
    let mut flush = false;
    for msg in inbox.try_iter().take(64) {
        match msg {
            Msg::Params(p) => {
                if (engine.target.active && !p.active) || (engine.target.audible() && !p.audible())
                {
                    engine.reset();
                    flush = true;
                }
                engine.set(p);
                *heard = Instant::now();
            }
            Msg::Thunder { distance_m, pan } => engine.thunder(distance_m, pan),
            Msg::Reset => {
                engine.reset();
                flush = true;
            }
        }
    }
    // A tick that stopped coming (pause menu, loading) must not leave rain playing.
    if engine.target.active && heard.elapsed() > Duration::from_millis(600) {
        engine.target.active = false;
        engine.reset();
        flush = true;
    }
    flush
}

pub struct Feeder {
    stop: Arc<AtomicBool>,
    sender: SyncSender<Msg>,
    thread: Option<JoinHandle<()>>,
    audio: Audio,
    stream: u32,
}

impl Feeder {
    pub fn spawn(audio: Audio, seed: u32, samples: Samples) -> Option<io::Result<Self>> {
        let stream = audio.stream_open(RATE as u32, 2, 1.0)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, inbox) = sync_channel(64);
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("toucan-rain".into())
            .spawn(move || {
                let mut engine = Engine::new(seed, samples);
                let mut residual = Residual::default();
                let mut heard = Instant::now();
                while !flag.load(Ordering::Acquire) {
                    if drain(&mut engine, &inbox, &mut heard) {
                        residual = Residual::default();
                        audio.stream_flush(stream);
                    }
                    fill(
                        &mut engine,
                        &mut residual,
                        || audio.stream_queued(stream),
                        |b| audio.stream_write(stream, b),
                    );
                    thread::sleep(Duration::from_millis(3));
                }
            });
        Some(match thread {
            Ok(thread) => Ok(Self {
                stop,
                sender,
                thread: Some(thread),
                audio,
                stream,
            }),
            Err(e) => {
                audio.stream_close(stream);
                Err(e)
            }
        })
    }

    /// Never blocks; false when the queue is full.
    pub fn send(&self, msg: Msg) -> bool {
        self.sender.try_send(msg).is_ok()
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.audio.stream_close(self.stream);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, frames: usize) -> Option<Clip> {
        Some(Arc::new(
            (0..frames)
                .map(|i| [(TAU * hz * i as f32 / RATE).sin() * 0.5; 2])
                .collect(),
        ))
    }

    fn samples() -> Samples {
        Samples {
            car_light: tone(200.0, 4_800),
            car_heavy: tone(3_000.0, 4_800),
            metal: tone(1_000.0, 4_800),
            thunder: [tone(100.0, 48_000), tone(150.0, 48_000)],
        }
    }

    fn params(in_vehicle: bool, rain: f32) -> Params {
        Params {
            active: true,
            rain,
            material: Material::Open,
            in_vehicle,
            master: 1.0,
            cabin_gain: 1.0,
            shelter_gain: 1.0,
            thunder_gain: 1.0,
            ..Params::default()
        }
    }

    /// Long enough for the 3 s rain glide to settle (about 2% of a step left at 12 s).
    const SETTLE_S: f32 = 12.0;

    fn render_seconds(e: &mut Engine, seconds: f32) -> Vec<f32> {
        let mut all = Vec::new();
        let mut block = [0.0f32; CHUNK_FRAMES * 2];
        while (all.len() as f32) < seconds * RATE * 2.0 {
            e.render(&mut block);
            all.extend_from_slice(&block);
        }
        all
    }

    fn peak(s: &[f32]) -> f32 {
        s.iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    /// Mean step between left samples per unit of level: higher is brighter.
    fn brightness(rain: f32, seal: f32) -> f32 {
        let mut e = Engine::new(1, samples());
        e.set(Params {
            seal,
            ..params(true, rain)
        });
        let out = render_seconds(&mut e, SETTLE_S);
        let left: Vec<f32> = out
            .iter()
            .step_by(2)
            .copied()
            .skip(10 * RATE as usize)
            .collect();
        assert!(peak(&left) > 0.005 && peak(&left) <= 1.0);
        left.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>()
            / left.iter().map(|x| x.abs()).sum::<f32>()
    }

    #[test]
    fn car_loops_crossfade_with_rain_and_close_with_the_cabin() {
        assert!(brightness(1.0, 0.0) > 3.0 * brightness(0.15, 0.0));
        assert!(brightness(0.6, 0.0) > brightness(0.6, 1.0));
        assert!((cabin_hz(0.0) - 2_200.0).abs() < 1e-3 && (cabin_hz(1.0) - 300.0).abs() < 1e-3);
    }

    #[test]
    fn a_sealed_cabin_narrows_the_roof_loop() {
        assert!((cabin_width(1.0) - 0.15).abs() < 1e-6 && (cabin_width(0.0) - 0.70).abs() < 1e-6);
        // A left-only recording: the right channel only gets what the narrowing folds over.
        let left_only: Option<Clip> =
            tone(200.0, 4_800).map(|clip| Arc::new(clip.iter().map(|f| [f[0], 0.0]).collect()));
        let right_to_left = |seal| {
            let mut e = Engine::new(
                9,
                Samples {
                    car_light: left_only.clone(),
                    ..Samples::default()
                },
            );
            e.set(Params {
                seal,
                ..params(true, 0.2)
            });
            let out = render_seconds(&mut e, 3.0);
            let tail = &out[out.len() - 9_600..];
            let level = |c: usize| tail.iter().skip(c).step_by(2).map(|x| x.abs()).sum::<f32>();
            level(1) / level(0)
        };
        assert!((right_to_left(1.0) - 0.85 / 1.15).abs() < 0.01);
        assert!((right_to_left(0.0) - 0.30 / 1.70).abs() < 0.01);
    }

    /// RMS once the levels have settled.
    fn settled_rms(set: Samples, params: Params) -> f32 {
        let mut e = Engine::new(7, set);
        e.set(params);
        let out = render_seconds(&mut e, SETTLE_S);
        let tail = &out[out.len() - 9_600..];
        (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt()
    }

    #[test]
    fn loudness_steps_up_with_rain_in_the_car_and_under_cover() {
        let car = |r| params(true, r);
        let metal = |r| Params {
            roof: 1.0,
            material: Material::Metal,
            ..params(false, r)
        };
        let leaves = |r| Params {
            foliage: 1.0,
            ..params(false, r)
        };
        // Both car tones sit under the cabin low-pass, so this measures the level curve and not
        // the filter; the shipped recordings are checked below.
        let set = Samples {
            car_heavy: tone(200.0, 4_800),
            ..samples()
        };
        for at in [&car as &dyn Fn(f32) -> Params, &metal, &leaves] {
            let [drizzle, rain, heavy, storm] =
                [0.2, 0.6, 0.9, 1.0].map(|r| settled_rms(set.clone(), at(r)));
            assert!(drizzle > 0.0 && rain > 2.0 * drizzle);
            assert!(heavy > 1.3 * rain && storm > heavy);
        }
    }

    #[test]
    fn the_shipped_car_loops_step_up_with_rain_sealed_and_open() {
        let (set, count) = Samples::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("sounds"));
        assert_eq!(count, 5);
        for seal in [0.0, 1.0] {
            let [drizzle, rain, heavy, storm] = [0.2, 0.6, 0.9, 1.0].map(|r| {
                settled_rms(
                    set.clone(),
                    Params {
                        seal,
                        ..params(true, r)
                    },
                )
            });
            assert!(drizzle > 0.0 && rain > drizzle && heavy > rain && storm > heavy);
        }
    }

    #[test]
    fn light_loop_leads_in_drizzle_and_heavy_loop_in_storms() {
        let light = Samples {
            car_heavy: None,
            ..samples()
        };
        let heavy = Samples {
            car_light: None,
            ..samples()
        };
        let at = |set: &Samples, r| settled_rms(set.clone(), params(true, r));
        assert!(at(&light, 0.2) > 10.0 * at(&heavy, 0.2));
        assert!(at(&heavy, 0.95) > 10.0 * at(&light, 0.95));
    }

    #[test]
    fn rain_level_glides_over_seconds_not_a_quarter_second() {
        let mut e = Engine::new(3, samples());
        e.set(params(true, 0.2));
        render_seconds(&mut e, SETTLE_S);
        assert!((e.now.rain - 0.2).abs() < 0.01, "{}", e.now.rain);
        e.set(params(true, 0.6));
        render_seconds(&mut e, 1.0);
        assert!(e.now.rain < 0.4, "still gliding after 1 s: {}", e.now.rain);
        render_seconds(&mut e, SETTLE_S);
        assert!((e.now.rain - 0.6).abs() < 0.02, "{}", e.now.rain);
    }

    #[test]
    fn open_air_rain_and_missing_files_are_silent() {
        for (set, in_vehicle) in [(samples(), false), (Samples::default(), true)] {
            let mut e = Engine::new(2, set);
            e.set(params(in_vehicle, 1.0));
            assert_eq!(peak(&render_seconds(&mut e, 1.0)), 0.0);
        }
        let mut e = Engine::new(2, Samples::default());
        e.set(params(false, 1.0));
        e.thunder(MIN_STRIKE_M, 0.0);
        assert!(e.storms.is_empty());
    }

    #[test]
    fn thunder_waits_pans_varies_and_starts_softly() {
        let mut e = Engine::new(3, samples());
        e.set(params(false, 0.0));
        e.thunder(686.0, 1.0);
        e.thunder(686.0, 1.0);
        let (a, b) = (&e.storms[0], &e.storms[1]);
        assert!(a.rate != b.rate && !Arc::ptr_eq(&a.clip, &b.clip));
        assert!(e.storms.iter().all(|t| (0.86..=1.14).contains(&t.rate)));
        let out = render_seconds(&mut e, 4.0);
        let first = out.iter().position(|s| s.abs() > 1e-6).unwrap() / 2;
        assert!((first as f32 / RATE - 2.0).abs() < 0.02, "{first}");
        assert!(peak(&out[first * 2..first * 2 + 96]) < 0.01);
        let energy = |c: usize| out.iter().skip(c).step_by(2).map(|s| s * s).sum::<f32>();
        assert!(energy(1) > energy(0));
        assert!(e.storms.is_empty());
    }

    #[test]
    fn thunder_dulls_with_distance_and_indoors() {
        let outdoor = |d| thunder_cutoff_hz(false, 0.0, 1.0, d);
        assert_eq!(outdoor(MIN_STRIKE_M), 1_800.0);
        assert!((outdoor(MAX_STRIKE_M) - 260.0).abs() < 1e-3);
        assert_eq!(thunder_cutoff_hz(true, 1.0, 0.0, MIN_STRIKE_M), 220.0);
        assert_eq!(thunder_delay_s(1.0), MIN_STRIKE_M / 343.0);
        assert!(strike_pan(-FRAC_PI_2, 0.0) > 0.99);
    }

    #[test]
    fn a_sealed_cabin_muffles_thunder_and_opening_it_lets_it_in() {
        let cab = |car, seal| thunder_cutoff_hz(false, car, seal, MIN_STRIKE_M);
        assert_eq!(cab(1.0, 1.0), 550.0);
        assert_eq!(cab(1.0, 0.0), 1_800.0);
        assert_eq!(cab(0.5, 1.0), 1_175.0);
        // The cabin never brightens a distant rumble.
        assert!((thunder_cutoff_hz(false, 1.0, 0.0, MAX_STRIKE_M) - 260.0).abs() < 1e-3);
        assert!(thunder_cutoff_hz(true, 1.0, 1.0, MIN_STRIKE_M) < cab(1.0, 1.0));
        assert!((cabin_thunder_gain(1.0, 1.0) - 0.78).abs() < 1e-6);
        assert_eq!(cabin_thunder_gain(1.0, 0.0), 1.0);
        assert_eq!(cabin_thunder_gain(0.0, 1.0), 1.0);

        let loudness = |in_vehicle, seal| {
            let mut e = Engine::new(8, samples());
            e.set(Params {
                seal,
                ..params(in_vehicle, 0.0)
            });
            render_seconds(&mut e, 2.0);
            e.thunder(MIN_STRIKE_M, 0.0);
            peak(&render_seconds(&mut e, 2.0))
        };
        assert!(loudness(true, 1.0) < loudness(true, 0.0));
        assert!(loudness(true, 1.0) < loudness(false, 1.0));
    }

    #[test]
    fn pause_mute_and_reset_drop_thunder_and_levels() {
        let quiet = [
            Msg::Params(Params::default()),
            Msg::Params(Params {
                master: 0.0,
                ..params(true, 1.0)
            }),
            Msg::Reset,
        ];
        for msg in quiet {
            let mut e = Engine::new(4, samples());
            e.set(params(true, 1.0));
            e.thunder(MIN_STRIKE_M, 0.0);
            render_seconds(&mut e, 1.0);
            let (sender, inbox) = sync_channel(4);
            sender.send(msg).unwrap();
            assert!(drain(&mut e, &inbox, &mut Instant::now()));
            assert!(e.storms.is_empty());
            assert_eq!((e.now.rain, e.now.master, e.car), (0.0, 0.0, 0.0));
        }
    }

    #[test]
    fn underwater_fades_to_silence() {
        let mut e = Engine::new(5, samples());
        e.set(params(true, 1.0));
        render_seconds(&mut e, 1.0);
        e.set(Params {
            underwater: true,
            ..params(true, 1.0)
        });
        let out = render_seconds(&mut e, 4.0);
        assert!(peak(&out[out.len() - 1_000..]) < 1e-4);
        e.thunder(MIN_STRIKE_M, 0.0);
        assert!(e.storms.is_empty());
    }

    #[test]
    fn partial_writes_keep_stereo_frames_and_pause_stops_rendering() {
        let mut e = Engine::new(6, samples());
        e.set(params(true, 1.0));
        let mut r = Residual::default();
        fill(&mut e, &mut r, || 0, |_| 3);
        assert_eq!(r.at, 2);
        e.set(Params::default());
        assert!(!e.is_active());
    }
}
