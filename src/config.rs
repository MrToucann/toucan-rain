//! Settings, settings buttons and bindable actions. Callbacks only set bits; the tick runs them.

use std::sync::atomic::{AtomicU32, Ordering};

use pengvin_mod::Host;
use pengvin_mod::actions::ActionId;
use pengvin_mod::config::ConfigId;

use crate::particles::Tuning;
use crate::squall::Mode;

pub static REQUESTS: Requests = Requests(AtomicU32::new(0));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Drizzle,
    Rain,
    HeavyRain,
    Thunderstorm,
    TropicalStorm,
    Squall,
    Lightning,
    Clear,
    Dry,
    Cycle,
    Toggle,
}

impl Request {
    pub const ALL: [Self; 11] = [
        Self::Drizzle,
        Self::Rain,
        Self::HeavyRain,
        Self::Thunderstorm,
        Self::TropicalStorm,
        Self::Squall,
        Self::Lightning,
        Self::Clear,
        Self::Dry,
        Self::Cycle,
        Self::Toggle,
    ];

    /// `(id, label, description)`.
    fn info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Drizzle => ("drizzle", "Start Drizzle", "Light drizzle."),
            Self::Rain => ("rain", "Start Rain", "Steady rain."),
            Self::HeavyRain => ("heavy_rain", "Start Heavy Rain", "A downpour."),
            Self::Thunderstorm => ("thunderstorm", "Start Thunderstorm", "Rain with lightning."),
            Self::TropicalStorm => ("tropical_storm", "Start Tropical Storm", "Wind and rain."),
            Self::Squall => ("squall", "Start Florida Squall", "A staged passing squall."),
            Self::Lightning => (
                "lightning",
                "Force Lightning Strike",
                "Flash now, thunder later.",
            ),
            Self::Clear => (
                "clear",
                "Clear Weather & Resume",
                "Drop overrides and clear up.",
            ),
            Self::Dry => ("dry", "Dry Roads Now", "Remove wetness and puddles."),
            Self::Cycle => (
                "cycle",
                "Cycle Rain Preset",
                "Clear to tropical storm in steps.",
            ),
            Self::Toggle => (
                "toggle",
                "Toggle Mod / Vanilla Rain",
                "Instant A/B switch between Toucan Rain and vanilla rain.",
            ),
        }
    }
}

pub struct Requests(AtomicU32);

impl Requests {
    pub fn push(&self, request: Request) {
        let bit = 1 << request as u32;
        // Two presses of the A/B switch before a tick cancel out.
        if request == Request::Toggle {
            self.0.fetch_xor(bit, Ordering::AcqRel);
            return;
        }
        // Presses can wait out a pause menu, so of those that set the weather the last one wins.
        let kept = [Request::Lightning, Request::Dry, Request::Toggle];
        let replaced = if kept.contains(&request) {
            0
        } else {
            !kept.iter().fold(0, |m, r| m | 1 << *r as u32)
        };
        let mut bits = self.0.load(Ordering::Acquire);
        while let Err(now) = self.0.compare_exchange_weak(
            bits,
            bits & !replaced | bit,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            bits = now;
        }
    }

    /// Takes everything pending, in declaration order.
    pub fn take(&self) -> impl Iterator<Item = Request> + use<> {
        let bits = self.0.swap(0, Ordering::AcqRel);
        Request::ALL
            .into_iter()
            .filter(move |r| bits & (1 << *r as u32) != 0)
    }
}

fn request(user: usize) {
    if let Some(r) = Request::ALL.get(user) {
        REQUESTS.push(*r);
    }
}

unsafe extern "C" fn on_button(user: usize, _id: ConfigId) {
    request(user);
}

unsafe extern "C" fn on_action(user: usize, _id: ActionId) {
    request(user);
}

#[derive(Clone, Copy, Debug)]
pub struct Ids {
    pub enabled: ConfigId,
    transition: ConfigId,
    manual_min: ConfigId,
    director: ConfigId,
    dryout: ConfigId,
    puddle_boost: ConfigId,
    dry_minutes: ConfigId,
    audio: ConfigId,
    volume: ConfigId,
    cabin: ConfigId,
    shelter: ConfigId,
    thunder: ConfigId,
    realistic_thunder: ConfigId,
    particles: ConfigId,
    density: ConfigId,
    slant: ConfigId,
    splash: ConfigId,
    spread: ConfigId,
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// Off is 100% vanilla rain.
    pub enabled: bool,
    pub transition_s: f32,
    /// Minutes until a manual preset lets go; 0 keeps it.
    pub manual_min: f32,
    pub director: Mode,
    pub dryout: bool,
    pub puddle_boost: f32,
    pub dry_minutes: f32,
    pub audio: bool,
    pub volume: f32,
    pub cabin: f32,
    pub shelter: f32,
    pub thunder: f32,
    pub realistic_thunder: bool,
    pub particles: Tuning,
}

/// A finite value inside the range, else the default.
pub fn sane(v: f64, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        (v as f32).clamp(min, max)
    } else {
        default
    }
}

pub fn register(host: Host) -> Result<Ids, String> {
    let cfg = host.config();
    let fail = |key: &str| format!("could not register {key}");
    // First, so it sits at the top of the settings page.
    let enabled = cfg
        .register_bool(
            "enabled",
            "Mod enabled",
            "Master A/B switch: turn off for 100% vanilla GTA VI rain.",
            true,
            None,
            0,
        )
        .ok_or_else(|| fail("enabled"))?;
    for (i, r) in Request::ALL.into_iter().enumerate() {
        let (key, label, description) = r.info();
        if r != Request::Cycle {
            cfg.register_button(key, label, description, on_button, i)
                .ok_or_else(|| fail(key))?;
        }
        let id = format!("toucan_rain_{key}");
        host.actions()
            .action(&id, label)
            .description(description)
            .on_trigger(on_action, i)
            .ok_or_else(|| fail(&id))?;
    }
    let toggle = |key: &str, label: &str, help: &str| {
        cfg.register_bool(key, label, help, true, None, 0)
            .ok_or_else(|| fail(key))
    };
    let float = |key: &str, label: &str, help: &str, d: f64, min: f64, max: f64, step: f64| {
        cfg.register_float(key, label, help, d, min, max, step, None, 0)
            .ok_or_else(|| fail(key))
    };
    Ok(Ids {
        enabled,
        transition: float(
            "transition",
            "Weather transition (s)",
            "0 applies at once.",
            6.0,
            0.0,
            30.0,
            1.0,
        )?,
        manual_min: float(
            "manual_weather_min",
            "Manual weather timer (min)",
            "Auto-release manual weather cheats after this many real minutes (0 = stay locked until Clear Weather & Resume).",
            0.0,
            0.0,
            60.0,
            5.0,
        )?,
        director: cfg
            .register_choice(
                "director",
                "Squall director",
                "Passing South Florida squalls, mostly in the afternoon.",
                &["Off", "Realistic Florida", "Frequent"],
                1,
                None,
                0,
            )
            .ok_or_else(|| fail("director"))?,
        dryout: toggle(
            "dryout",
            "Puddle & wetness dry-out",
            "Roads dry gradually after rain.",
        )?,
        puddle_boost: float(
            "puddle_boost",
            "Puddle depth boost",
            "Puddle multiplier.",
            1.15,
            0.5,
            2.0,
            0.05,
        )?,
        dry_minutes: float(
            "dry_minutes",
            "Dry-out time (min)",
            "Real minutes to dry.",
            5.0,
            1.0,
            15.0,
            0.5,
        )?,
        audio: toggle("audio", "Rain audio enabled", "Layered rain and thunder.")?,
        volume: float(
            "volume",
            "Master audio volume",
            "All mod audio.",
            0.65,
            0.0,
            2.0,
            0.05,
        )?,
        cabin: float(
            "cabin_patter",
            "Cabin & roof patter",
            "Rain on the car body, roof and glass.",
            0.85,
            0.0,
            2.0,
            0.05,
        )?,
        shelter: float(
            "shelter_patter",
            "Shelter & foliage patter",
            "Awnings and canopies.",
            0.85,
            0.0,
            2.0,
            0.05,
        )?,
        thunder: float(
            "thunder_volume",
            "Thunder volume",
            "Thunder loudness.",
            1.0,
            0.0,
            2.0,
            0.05,
        )?,
        realistic_thunder: toggle(
            "realistic_thunder",
            "Realistic delayed thunder",
            "Periodic lightning in storms, thunder delayed by distance.",
        )?,
        particles: toggle(
            "particles",
            "3D rain particle tuning",
            "Tune the game's falling rain; off restores it.",
        )?,
        density: float(
            "rain_density",
            "Raindrop density",
            "Falling rain while it rains.",
            1.2,
            0.25,
            2.5,
            0.05,
        )?,
        slant: float(
            "rain_slant",
            "Wind rain slant",
            "How far wind tilts the rain.",
            1.25,
            0.25,
            2.5,
            0.05,
        )?,
        splash: float(
            "rain_splash",
            "Rain sheet / mist & splashes",
            "Ground splashes and mist.",
            1.15,
            0.25,
            2.5,
            0.05,
        )?,
        spread: float(
            "rain_spread",
            "Rain volume spread",
            "Size of the rain volume ahead.",
            1.0,
            0.5,
            1.5,
            0.05,
        )?,
    })
}

impl Ids {
    pub fn read(&self, host: Host) -> Settings {
        let c = host.config();
        let f = |id, d, min, max| sane(c.get_float(id), d, min, max);
        Settings {
            enabled: c.get_bool(self.enabled),
            transition_s: f(self.transition, 6.0, 0.0, 30.0),
            manual_min: f(self.manual_min, 0.0, 0.0, 60.0),
            director: Mode::from_index(c.get_choice(self.director)),
            dryout: c.get_bool(self.dryout),
            puddle_boost: f(self.puddle_boost, 1.15, 0.5, 2.0),
            dry_minutes: f(self.dry_minutes, 5.0, 1.0, 15.0),
            audio: c.get_bool(self.audio),
            volume: f(self.volume, 0.65, 0.0, 2.0),
            cabin: f(self.cabin, 0.85, 0.0, 2.0),
            shelter: f(self.shelter, 0.85, 0.0, 2.0),
            thunder: f(self.thunder, 1.0, 0.0, 2.0),
            realistic_thunder: c.get_bool(self.realistic_thunder),
            particles: Tuning {
                enabled: c.get_bool(self.particles),
                density: f(self.density, 1.2, 0.25, 2.5),
                slant: f(self.slant, 1.25, 0.25, 2.5),
                splash: f(self.splash, 1.15, 0.25, 2.5),
                spread: f(self.spread, 1.0, 0.5, 1.5),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_taken_once_in_order() {
        let r = Requests(AtomicU32::new(0));
        r.push(Request::Clear);
        r.push(Request::Dry);
        r.push(Request::Rain);
        r.push(Request::Rain);
        assert_eq!(r.take().collect::<Vec<_>>(), [Request::Rain, Request::Dry]);
        assert_eq!(r.take().count(), 0);
        assert_eq!(sane(f64::NAN, 6.0, 0.0, 30.0), 6.0);
        assert_eq!(sane(99.0, 6.0, 0.0, 30.0), 30.0);
    }

    #[test]
    fn toggle_presses_pair_up_and_survive_weather_requests() {
        let r = Requests(AtomicU32::new(0));
        r.push(Request::Toggle);
        r.push(Request::Rain);
        assert_eq!(
            r.take().collect::<Vec<_>>(),
            [Request::Rain, Request::Toggle]
        );
        r.push(Request::Toggle);
        r.push(Request::Toggle);
        assert_eq!(r.take().count(), 0);
    }

    #[test]
    fn button_user_values_map_to_requests() {
        for (i, r) in Request::ALL.into_iter().enumerate() {
            assert_eq!(i, r as usize);
        }
    }
}
