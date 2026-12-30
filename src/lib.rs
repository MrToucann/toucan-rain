//! Toucan Rain: Vanilla+ rain for PengVIn.

mod audio;
mod config;
mod env;
mod natives;
mod particles;
mod squall;
mod wav;
mod weather;
mod wetness;

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pengvin_mod::overlay::Overlay;
use pengvin_mod::{Host, LogLevel, NativeMod, declare_mod};

use audio::{Feeder, MAX_STRIKE_M, MIN_STRIKE_M, Msg, Params, Samples};
use config::{Ids, REQUESTS, Request, Settings};
use natives::{Game, Vehicle};
use particles::{HostMem, Tuner};
use squall::{Director, Event, Mode, Rng};
use weather::Weather;
use wetness::Wetness;

/// Build 1.0.2.1 bytes that read 1 indoors.
const INDOOR_FLAGS: [usize; 4] = [0x76D_57B2, 0x926_E83C, 0x92D_EF65, 0x99A_AE18];
const TOAST_S: f64 = 2.5;
const VEHICLE_POLL_S: f32 = 0.25;
struct Runtime {
    director: Director,
    /// The weather the user asked for; holds the director off until cleared.
    manual: Option<Weather>,
    /// Seconds left on the manual timer; 0 when none is armed.
    manual_remaining_s: f32,
    /// Unlisted overhead material hashes already logged.
    unseen: Vec<u32>,
    wetness: Wetness,
    /// Whether wetness overrides are in place.
    forced_wet: bool,
    cover: env::Cover,
    vehicle: Vehicle,
    vehicle_in: f32,
    seal: f32,
    position: Option<[f32; 3]>,
    speed: f32,
    feeder: Option<Feeder>,
    audio_failed: bool,
    rng: Rng,
    next_flash: f32,
    particles: Tuner,
    /// Thunder `(distance_m, pan)` to post after this tick's params, so it is not dropped as
    /// arriving while paused.
    strikes: Vec<(f32, f32)>,
    was_enabled: bool,
    was_dryout: bool,
}

/// The game's weather as of now.
#[derive(Clone, Copy)]
struct Sky {
    current: Option<Weather>,
    /// The stronger of the rain level and the weather's own rain.
    rain: f32,
    level: f32,
    overcast: bool,
}

impl Sky {
    fn read(game: Game) -> Self {
        let (current, weather_rain, overcast) = match game.weather_state() {
            Some((prev, next, blend)) => {
                let (a, b) = (Weather::from_hash(prev), Weather::from_hash(next));
                let rain = |w: Option<Weather>| w.map_or(0.0, Weather::rain);
                let now = if blend >= 0.5 { b } else { a };
                (
                    now,
                    rain(a) + (rain(b) - rain(a)) * blend,
                    now.is_some_and(|w| w == Weather::Overcast || w.rain() > 0.0),
                )
            }
            None => (None, 0.0, false),
        };
        let level = game.rain_level().clamp(0.0, 1.0);
        Self {
            current,
            rain: level.max(weather_rain),
            level,
            overcast,
        }
    }
}

/// Flips the A/B switch if `store` accepts it; returns what to tell the user.
fn flip(enabled: &mut bool, store: impl FnOnce(bool) -> bool) -> &'static str {
    if store(!*enabled) {
        *enabled = !*enabled;
    }
    if *enabled { "Active" } else { "Vanilla Rain" }
}

/// Requests that change the weather, and so must first thaw a frozen one.
fn takes_weather(request: Request) -> bool {
    matches!(
        request,
        Request::Drizzle
            | Request::Rain
            | Request::HeavyRain
            | Request::Thunderstorm
            | Request::TropicalStorm
            | Request::Cycle
            | Request::Squall
            | Request::Clear
    )
}

/// Rain as heard: denser 3D raindrops sound like more rain on the roof.
fn audio_rain(rain: f32, particles: bool, density: f32) -> f32 {
    if particles && rain > 0.01 {
        (rain * density.powf(0.65)).clamp(0.0, 1.45)
    } else {
        rain
    }
}

/// Whether "clear weather" has anything to move away from.
fn needs_clear_transition(manual: bool, running: bool, current: Option<Weather>) -> bool {
    manual || running || current != Some(Weather::Clear)
}

impl Runtime {
    fn new(seed: u32) -> Self {
        Self {
            director: Director::new(seed),
            manual: None,
            manual_remaining_s: 0.0,
            unseen: Vec::new(),
            wetness: Wetness::default(),
            forced_wet: false,
            cover: env::Cover::default(),
            vehicle: Vehicle::default(),
            vehicle_in: 0.0,
            seal: 0.0,
            position: None,
            speed: 0.0,
            feeder: None,
            audio_failed: false,
            rng: Rng::new(seed.rotate_left(13)),
            next_flash: 12.0,
            particles: Tuner::default(),
            strikes: Vec::new(),
            was_enabled: false,
            was_dryout: false,
        }
    }

    /// Switching the mod or dry-out off also ends a dry hold.
    fn note_switches(&mut self, enabled: bool, dryout: bool) {
        if (self.was_enabled && !enabled) || (self.was_dryout && !dryout) {
            self.wetness.release_dry();
        }
        (self.was_enabled, self.was_dryout) = (enabled, dryout);
    }

    /// Tracks and forces wetness. When not `active`, only a dry hold is kept.
    fn drive_wetness(
        &mut self,
        game: Game,
        active: bool,
        dt: f32,
        hour: u32,
        sky: Sky,
        cfg: &Settings,
    ) {
        if !active && !self.wetness.holding() {
            self.wetness.reset();
            self.unforce_wetness(game);
            return;
        }
        let drying = self.wetness.forcing() && !self.wetness.holding();
        match self.wetness.step(
            dt,
            sky.rain,
            hour,
            sky.overcast,
            cfg.dry_minutes,
            cfg.puddle_boost,
        ) {
            Some(o) => {
                game.set_wetness(o.surface, o.puddle);
                self.forced_wet = true;
            }
            None => {
                // Dried out: without this the roads snap back to the game's leftover wetness.
                if drying && !self.wetness.forcing() {
                    game.remove_wetness();
                }
                self.unforce_wetness(game);
            }
        }
    }

    /// Drops what was known about where the player is (loading, dead, teleported).
    fn forget_surroundings(&mut self) {
        self.vehicle = Vehicle::default();
        self.vehicle_in = 0.0;
        self.seal = 0.0;
        self.speed = 0.0;
        self.cover = env::Cover::default();
    }

    fn unforce_wetness(&mut self, game: Game) {
        if std::mem::take(&mut self.forced_wet) {
            game.clear_wetness();
        }
    }

    /// Stops a squall and lets go of its wind.
    fn drop_squall(&mut self, game: Game) {
        if self.director.running() {
            self.director.cancel();
            game.set_wind_floor(-1.0);
        }
    }

    fn strike(&mut self, game: Game, player: [f32; 3]) {
        let distance_m = self.rng.range(MIN_STRIKE_M, MAX_STRIKE_M);
        let azimuth = self.rng.range(0.0, std::f32::consts::TAU);
        let (pos, pan) = aim_strike(player, distance_m, azimuth, game.camera_yaw());
        game.force_lightning_at(pos);
        self.strikes.push((distance_m, pan));
    }

    /// Holds the director off with `weather`; returns what to tell the user.
    fn hold(&mut self, weather: Weather, minutes: f32) -> String {
        self.manual = Some(weather);
        if minutes > 0.0 {
            self.manual_remaining_s = minutes * 60.0;
            format!("{} ({minutes:.0} min)", weather.label())
        } else {
            self.manual_remaining_s = 0.0;
            format!("{} (locked)", weather.label())
        }
    }

    /// Runs the manual timer; true when it has just let go of the weather.
    fn manual_expired(&mut self, dt: f32, minutes: f32) -> bool {
        if self.manual.is_none() || minutes <= 0.0 {
            return false;
        }
        // The setting was turned on while the weather was locked.
        if self.manual_remaining_s <= 0.0 {
            self.manual_remaining_s = minutes * 60.0;
        }
        self.manual_remaining_s -= dt;
        let expired = self.manual_remaining_s <= 0.0;
        if expired {
            self.manual = None;
        }
        expired
    }

    /// Runs one button or action; returns what to tell the user.
    fn handle(
        &mut self,
        game: Game,
        request: Request,
        cfg: &Settings,
        current: Option<Weather>,
        at: [f32; 3],
    ) -> String {
        // The staged squall is the mod's own director.
        if request == Request::Squall && !cfg.enabled {
            return "Florida Squall needs the mod enabled".into();
        }
        let chosen = match request {
            Request::Drizzle => Some(Weather::Drizzle),
            Request::Rain => Some(Weather::Rain),
            Request::HeavyRain => Some(Weather::HeavyRain),
            Request::Thunderstorm => Some(Weather::Thunderstorm),
            Request::TropicalStorm => Some(Weather::TropicalStorm),
            Request::Cycle => Some(Weather::cycled(self.manual.or(current))),
            _ => None,
        };
        if takes_weather(request) {
            game.unfreeze_weather();
        }
        if let Some(weather) = chosen {
            self.drop_squall(game);
            // Clear is a destination, not a lock: hand the weather back.
            if weather == Weather::Clear {
                self.clear(game, cfg, current);
                return weather.label().into();
            }
            self.wetness.release_dry();
            game.set_weather(weather, cfg.transition_s, true);
            return self.hold(weather, cfg.manual_min);
        }
        match request {
            Request::Squall => {
                self.manual = None;
                self.wetness.release_dry();
                let first = self.director.start(false);
                game.set_weather(first, cfg.transition_s, true);
                "Florida Squall started".into()
            }
            Request::Lightning => {
                self.strike(game, at);
                "Lightning strike".into()
            }
            Request::Clear => {
                self.clear(game, cfg, current);
                "Weather cleared".into()
            }
            Request::Dry => {
                self.wetness.force_dry();
                game.remove_wetness();
                // Held from now on, or the game restores its ambient wetness next frame.
                game.set_wetness(0.0, 0.0);
                self.forced_wet = true;
                "Roads dried".into()
            }
            _ => String::new(),
        }
    }

    fn clear(&mut self, game: Game, cfg: &Settings, current: Option<Weather>) {
        let transition =
            needs_clear_transition(self.manual.is_some(), self.director.running(), current);
        self.manual = None;
        self.drop_squall(game);
        // Also without a squall: no new one right after the user asked for clear weather.
        self.director.cancel();
        game.set_wind_floor(-1.0);
        game.unfreeze_weather();
        game.release_weather();
        if transition {
            game.set_weather(Weather::Clear, cfg.transition_s, false);
        }
    }
}

/// Where a bolt shows and where its thunder pans. `azimuth` is counterclockwise from +x; the
/// bolt is drawn no farther than 900 m so it stays visible along that ray.
fn aim_strike(player: [f32; 3], distance_m: f32, azimuth: f32, camera_yaw: f32) -> ([f32; 3], f32) {
    let seen = distance_m.min(900.0);
    let pos = [
        player[0] + azimuth.cos() * seen,
        player[1] + azimuth.sin() * seen,
        player[2],
    ];
    // `strike_pan` takes a game bearing, which starts at north (+y).
    let pan = audio::strike_pan(azimuth - std::f32::consts::FRAC_PI_2, camera_yaw);
    (pos, pan)
}

struct ToucanRain {
    host: Host,
    ids: OnceLock<Ids>,
    runtime: Mutex<Runtime>,
    toast: Mutex<Option<(String, Instant)>>,
    samples: Samples,
}

impl ToucanRain {
    fn runtime(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn show(&self, message: &str) {
        *self.toast.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((format!("Toucan Rain: {message}"), Instant::now()));
    }

    fn indoor_flags(&self) -> [u8; 4] {
        let base = self.host.title_base();
        INDOOR_FLAGS.map(|rva| {
            if base == 0 {
                return 0;
            }
            // SAFETY: any byte is a valid `u8`; the host guards the read.
            unsafe { self.host.memory().read_val::<u8>(base + rva) }.unwrap_or(0)
        })
    }
}

impl NativeMod for ToucanRain {
    const HAS_OVERLAY: bool = true;

    fn init(host: Host) -> Result<Self, String> {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.subsec_nanos() ^ d.as_secs() as u32);
        host.log(LogLevel::Info, "toucan-rain initialized");
        let dir = std::path::Path::new(host.mod_dir()).join("sounds");
        // An unknown mod folder must not load from the working directory.
        let (samples, loaded) = if host.mod_dir().is_empty() {
            Default::default()
        } else {
            Samples::load(&dir)
        };
        host.log(
            LogLevel::Info,
            &format!(
                "loaded {loaded}/5 rain audio samples from {}",
                dir.display()
            ),
        );
        Ok(Self {
            samples,
            host,
            ids: OnceLock::new(),
            runtime: Mutex::new(Runtime::new(seed)),
            toast: Mutex::default(),
        })
    }

    fn register(&self, host: Host) -> Result<(), String> {
        let ids = config::register(host)?;
        self.ids
            .set(ids)
            .map_err(|_| "settings registered twice".to_owned())
    }

    fn tick(&self, _frame: u32, dt: f64, player_ready: bool) {
        let Some(ids) = self.ids.get() else { return };
        // Without the script thread no native may run; pending requests wait.
        let Some(game) = Game::on_script_thread(self.host.natives()) else {
            return;
        };
        let mut cfg = ids.read(self.host);
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.25) as f32
        } else {
            0.0
        };
        let mut rt = self.runtime();
        let ped = player_ready.then(|| game.player()).flatten();
        let Some((ped, at)) = ped
            .and_then(|p| Some((p, game.position(p)?)))
            .filter(|_| dt > 0.0)
        else {
            // Paused or loading: silence. Wetness overrides stay, or roads flash dry on resume.
            if !player_ready {
                rt.forget_surroundings();
            }
            rt.strikes.clear();
            rt.position = None;
            rt.particles
                .release(&HostMem(self.host), self.host.title_base());
            if let Some(f) = &rt.feeder {
                f.send(Msg::Params(Params::default()));
            }
            return;
        };

        let mut sky = Sky::read(game);
        let hour = game.hour();
        let mut frozen = game.weather_frozen();

        let requests: Vec<Request> = REQUESTS.take().collect();
        // The A/B switch goes first, so everything else this tick sees the new side.
        if requests.contains(&Request::Toggle) {
            let store = |on| self.host.config().set_bool(ids.enabled, on);
            self.show(flip(&mut cfg.enabled, store));
        }
        rt.note_switches(cfg.enabled, cfg.dryout);
        let mut weather_changed = false;
        for request in requests {
            weather_changed |= takes_weather(request);
            frozen &= !takes_weather(request);
            let message = rt.handle(game, request, &cfg, sky.current, at);
            if !message.is_empty() {
                self.show(&message);
            }
        }
        if weather_changed {
            sky = Sky::read(game);
        }
        let Sky {
            current,
            rain,
            level,
            ..
        } = sky;
        if rt.manual_expired(dt, cfg.manual_min) {
            game.release_weather();
            self.show("Weather resumed");
        }

        if !cfg.enabled {
            // A squall's weather persists, so hand it back along with the wind.
            if rt.director.running() {
                rt.drop_squall(game);
                if !frozen {
                    game.release_weather();
                }
            }
            rt.particles
                .restore(&HostMem(self.host), self.host.title_base());
            rt.drive_wetness(game, false, dt, hour, sky, &cfg);
            rt.forget_surroundings();
            rt.position = None;
            rt.strikes.clear();
            if let Some(f) = &rt.feeder {
                f.send(Msg::Params(Params::default()));
            }
            return;
        }

        // The director yields to a frozen (scripted) weather and to being switched off.
        if rt.director.auto() && (frozen || cfg.director == Mode::Off) {
            let release = !frozen;
            rt.drop_squall(game);
            if release {
                game.release_weather();
            }
        } else if rt.director.running() && frozen {
            rt.drop_squall(game);
        }
        if rt.manual.is_none() && !frozen {
            let may_start = rain < 0.05;
            match rt.director.step(dt, cfg.director, hour, may_start) {
                Some(Event::Enter(w)) => game.set_weather(w, cfg.transition_s.max(8.0), true),
                Some(Event::End) => {
                    game.set_wind_floor(-1.0);
                    game.release_weather();
                }
                None => {}
            }
        }
        if let Some(wind) = rt.director.wind() {
            game.set_wind_floor(wind);
        }

        if let Some(found) = rt.particles.update(
            &HostMem(self.host),
            self.host.title_base(),
            cfg.particles,
            level,
        ) {
            self.host.log(LogLevel::Info, &found);
        }

        rt.drive_wetness(game, cfg.dryout, dt, hour, sky, &cfg);

        let moved = rt.position.map_or(0.0, |p| {
            (0..3).map(|i| (at[i] - p[i]).powi(2)).sum::<f32>().sqrt() / dt
        });
        rt.position = Some(at);
        // A teleport is not speed.
        let teleported = moved > 120.0;
        if teleported {
            rt.forget_surroundings();
        }
        // The handle every frame; windows and doors at 4 Hz or on a change of vehicle.
        let handle = game.vehicle_handle(ped);
        let changed = handle != rt.vehicle.handle;
        rt.vehicle_in -= dt;
        if changed || rt.vehicle_in <= 0.0 {
            rt.vehicle_in = VEHICLE_POLL_S;
            rt.vehicle = game.vehicle(handle).unwrap_or_default();
        }
        rt.seal = if changed {
            rt.vehicle.seal
        } else {
            env::ease(rt.seal, rt.vehicle.seal, dt, 0.12)
        };
        let in_vehicle = rt.vehicle.handle != [0, 0];
        if !teleported {
            rt.speed = env::ease(rt.speed, moved, dt, 0.3);
        }

        let (offset, solid) = rt.cover.wanted();
        let ignore = if in_vehicle { rt.vehicle.handle } else { ped };
        let indoor = env::indoors(game.interior(ped), self.indoor_flags());
        if let Some((hit, hash)) = game.overhead(at, offset, solid, ignore, in_vehicle) {
            rt.cover.record(hit);
            if solid && !in_vehicle && !indoor && env::note_unseen(&mut rt.unseen, hash) {
                self.host.log(
                    LogLevel::Info,
                    &format!("unseen overhead material hash=0x{hash:08x}"),
                );
            }
        }
        let above = rt.cover.smooth(dt);

        if !cfg.audio {
            rt.feeder = None;
            rt.audio_failed = false;
        } else if rt.feeder.is_none() && !rt.audio_failed {
            match Feeder::spawn(self.host.audio(), rt.rng.next_u32(), self.samples.clone()) {
                Some(Ok(f)) => rt.feeder = Some(f),
                _ => {
                    rt.audio_failed = true;
                    self.host
                        .log(LogLevel::Warn, "audio unavailable; rain is silent");
                }
            }
        }

        let thundering = current.is_some_and(Weather::has_thunder);
        if thundering && cfg.realistic_thunder && !frozen {
            rt.next_flash -= dt;
            if rt.next_flash <= 0.0 {
                rt.next_flash = rt.rng.range(12.0, 35.0);
                rt.strike(game, at);
            }
        }

        let params = Params {
            active: true,
            rain: audio_rain(rain, cfg.particles.enabled, cfg.particles.density),
            roof: above.roof,
            foliage: above.foliage,
            material: above.material,
            in_vehicle: in_vehicle && rt.vehicle.roofed,
            seal: rt.seal,
            speed: rt.speed,
            indoor,
            master: cfg.volume,
            cabin_gain: cfg.cabin,
            shelter_gain: cfg.shelter,
            thunder_gain: cfg.thunder,
            underwater: game.underwater(ped),
        };
        let strikes = std::mem::take(&mut rt.strikes);
        if let Some(f) = &rt.feeder {
            f.send(Msg::Params(params));
            for (distance_m, pan) in strikes {
                f.send(Msg::Thunder { distance_m, pan });
            }
        }
    }

    fn overlay(&self, surface: &Overlay) {
        let toast = self.toast.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((text, since)) = toast.as_ref() else {
            return;
        };
        let (w, h) = (surface.width, surface.height);
        if since.elapsed().as_secs_f64() >= TOAST_S || !(w.is_finite() && h.is_finite() && h > 0.0)
        {
            return;
        }
        let scale = surface.text_scale(0.018);
        let (tw, th) = surface.measure(text, scale);
        let pad = h * 0.008;
        let (x, y) = (h * 0.025, h * 0.025);
        surface.rect(
            x,
            y,
            tw + 2.0 * pad,
            th + 2.0 * pad,
            [0.02, 0.05, 0.08, 0.7],
            pad,
        );
        surface.text(x + pad, y + pad, text, scale, [0.85, 0.93, 1.0, 1.0], 0);
    }

    fn shutdown(&self) {
        let mut rt = self.runtime();
        if let Some(f) = &rt.feeder {
            f.send(Msg::Reset);
        }
        rt.feeder = None;
        rt.particles
            .restore(&HostMem(self.host), self.host.title_base());
        match Game::on_script_thread(self.host.natives()) {
            Some(game) => {
                rt.unforce_wetness(game);
                let owned = rt.manual.take().is_some() || rt.director.running();
                rt.drop_squall(game);
                if owned {
                    game.release_weather();
                }
            }
            None if rt.forced_wet || rt.manual.is_some() || rt.director.running() => self.host.log(
                LogLevel::Warn,
                "shutdown off the script thread; weather overrides left in place",
            ),
            None => {}
        }
        self.host.log(LogLevel::Info, "toucan-rain shutting down");
    }
}

declare_mod!(ToucanRain);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raindrop_density_scales_the_heard_rain() {
        assert!(audio_rain(0.6, true, 2.0) > audio_rain(0.6, true, 1.0));
        assert!(audio_rain(0.6, true, 0.5) < 0.6);
        assert_eq!(audio_rain(1.0, true, 2.5), 1.45);
        assert_eq!(audio_rain(0.6, false, 2.0), 0.6);
        assert_eq!(audio_rain(0.0, true, 2.0), 0.0);
    }

    #[test]
    fn toggle_flips_the_ab_switch() {
        let mut on = true;
        assert_eq!(flip(&mut on, |v| !v), "Vanilla Rain");
        assert!(!on);
        assert_eq!(flip(&mut on, |v| v), "Active");
        assert!(on);
        // A rejected write changes nothing.
        assert_eq!(flip(&mut on, |_| false), "Active");
        assert!(on && !takes_weather(Request::Toggle));
    }

    #[test]
    fn switching_off_ends_a_dry_hold_but_dry_still_works_after() {
        let mut rt = Runtime::new(1);
        rt.note_switches(true, true);
        rt.wetness.force_dry();
        rt.note_switches(false, true);
        assert!(!rt.wetness.holding());
        rt.wetness.force_dry();
        rt.note_switches(false, true);
        assert!(rt.wetness.holding());
        rt.note_switches(false, false);
        assert!(!rt.wetness.holding());
    }

    #[test]
    fn started_weather_thaws_a_frozen_sky() {
        for r in [Request::Squall, Request::Rain, Request::Cycle] {
            assert!(takes_weather(r));
        }
        assert!(!takes_weather(Request::Lightning) && !takes_weather(Request::Dry));
    }

    #[test]
    fn clearing_leaves_no_cloud_cover() {
        for w in [Weather::Overcast, Weather::Clouds, Weather::ScatteredClouds] {
            assert!(needs_clear_transition(false, false, Some(w)));
        }
        assert!(needs_clear_transition(false, true, Some(Weather::Clear)));
        assert!(!needs_clear_transition(false, false, Some(Weather::Clear)));
    }

    #[test]
    fn manual_weather_lets_go_only_when_timed() {
        let mut rt = Runtime::new(1);
        assert_eq!(rt.hold(Weather::HeavyRain, 0.0), "Heavy Rain (locked)");
        assert!(!rt.manual_expired(1e6, 0.0) && rt.manual.is_some());

        assert_eq!(rt.hold(Weather::HeavyRain, 10.0), "Heavy Rain (10 min)");
        assert_eq!(rt.manual_remaining_s, 600.0);
        assert!(!rt.manual_expired(599.0, 10.0) && rt.manual.is_some());
        assert!(rt.manual_expired(1.0, 10.0) && rt.manual.is_none());
        assert!(!rt.manual_expired(1.0, 10.0));

        // Turning the timer on while locked starts a full one.
        rt.hold(Weather::Rain, 0.0);
        assert!(!rt.manual_expired(1.0, 5.0));
        assert_eq!(rt.manual_remaining_s, 299.0);
    }

    #[test]
    fn a_bolt_and_its_thunder_share_a_direction() {
        use std::f32::consts::{FRAC_PI_2, PI};
        let player = [10.0, 20.0, 30.0];
        // Facing north (yaw 0), +x is to the right.
        let (pos, pan) = aim_strike(player, 500.0, 0.0, 0.0);
        assert_eq!(pos, [510.0, 20.0, 30.0]);
        assert!(pan > 0.99);
        assert!(aim_strike(player, 500.0, PI, 0.0).1 < -0.99);
        assert!(aim_strike(player, 500.0, FRAC_PI_2, 0.0).1.abs() < 1e-3);
        // Facing west, north is to the right.
        assert!(aim_strike(player, 500.0, FRAC_PI_2, FRAC_PI_2).1 > 0.99);
        // Far strikes are drawn at 900 m.
        let far = aim_strike(player, 3_000.0, FRAC_PI_2, 0.0).0;
        assert!((far[0] - 10.0).abs() < 1e-3 && (far[1] - 920.0).abs() < 1e-3);
    }

    #[test]
    fn surroundings_are_forgotten() {
        let mut rt = Runtime::new(1);
        rt.vehicle.handle = [1, 2];
        (rt.seal, rt.speed, rt.vehicle_in) = (1.0, 30.0, 0.2);
        rt.forget_surroundings();
        assert_eq!(rt.vehicle.handle, [0, 0]);
        assert_eq!((rt.seal, rt.speed, rt.vehicle_in), (0.0, 0.0, 0.0));
    }
}
