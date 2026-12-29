//! Florida squall director: a staged passing squall, started on demand or by chance.

use crate::weather::Weather;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Off,
    #[default]
    Realistic,
    Frequent,
}

impl Mode {
    pub const fn from_index(i: u32) -> Self {
        match i {
            0 => Self::Off,
            2 => Self::Frequent,
            _ => Self::Realistic,
        }
    }
}

/// Small deterministic generator; audio and director need no more.
#[derive(Clone, Debug)]
pub struct Rng(u32);

impl Rng {
    pub const fn new(seed: u32) -> Self {
        Self(if seed == 0 { 0x9E37_79B9 } else { seed })
    }

    pub fn next_u32(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    /// 0..1.
    pub fn unit(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }

    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Stage {
    pub weather: Weather,
    pub seconds: f32,
    /// Wind floor in m/s.
    pub wind: f32,
}

const fn stage(weather: Weather, seconds: f32, wind: f32) -> Stage {
    Stage {
        weather,
        seconds,
        wind,
    }
}

pub fn plan(thunder: bool) -> [Stage; 6] {
    let peak = if thunder {
        Weather::Thunderstorm
    } else {
        Weather::HeavyRain
    };
    [
        stage(Weather::Clouds, 40.0, 3.0),
        stage(Weather::Overcast, 30.0, 6.0),
        stage(Weather::Shower, 45.0, 9.0),
        stage(peak, 90.0, 15.0),
        stage(Weather::Drizzle, 55.0, 5.0),
        stage(Weather::ScatteredClouds, 30.0, 2.0),
    ]
}

/// Chance per second of a squall starting by itself.
pub fn start_rate(mode: Mode, hour: u32) -> f32 {
    let afternoon = (13..19).contains(&hour);
    let mean_minutes = match (mode, afternoon) {
        (Mode::Off, _) => return 0.0,
        (Mode::Realistic, true) => 18.0,
        (Mode::Realistic, false) => 70.0,
        (Mode::Frequent, true) => 5.0,
        (Mode::Frequent, false) => 15.0,
    };
    1.0 / (mean_minutes * 60.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// Apply this stage's weather.
    Enter(Weather),
    /// Release weather and wind.
    End,
}

#[derive(Debug)]
struct Active {
    stages: [Stage; 6],
    at: usize,
    left: f32,
    /// Started by the director rather than the user.
    auto: bool,
    age: f32,
}

#[derive(Debug)]
pub struct Director {
    active: Option<Active>,
    cooldown: f32,
    rng: Rng,
}

impl Director {
    pub const fn new(seed: u32) -> Self {
        Self {
            active: None,
            cooldown: 180.0,
            rng: Rng::new(seed),
        }
    }

    pub const fn running(&self) -> bool {
        self.active.is_some()
    }

    pub fn auto(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.auto)
    }

    /// Starts at once. A user squall skips the slow cloud buildup.
    pub fn start(&mut self, auto: bool) -> Weather {
        let stages = plan(self.rng.unit() < 0.65);
        let at = usize::from(!auto);
        self.active = Some(Active {
            stages,
            at,
            left: stages[at].seconds,
            auto,
            age: 0.0,
        });
        stages[at].weather
    }

    pub fn cancel(&mut self) {
        self.active = None;
        self.cooldown = 480.0;
    }

    /// Wind floor with slow gusts.
    pub fn wind(&self) -> Option<f32> {
        self.active.as_ref().map(|a| {
            let gust = 1.0 + 0.18 * (a.age * 0.9).sin() + 0.1 * (a.age * 2.3).sin();
            a.stages[a.at].wind * gust
        })
    }

    /// `may_start`: nothing else owns the weather and it is dry.
    pub fn step(&mut self, dt: f32, mode: Mode, hour: u32, may_start: bool) -> Option<Event> {
        let Some(a) = &mut self.active else {
            self.cooldown = (self.cooldown - dt).max(0.0);
            let go =
                may_start && self.cooldown == 0.0 && self.rng.unit() < start_rate(mode, hour) * dt;
            return go.then(|| Event::Enter(self.start(true)));
        };
        a.age += dt;
        a.left -= dt;
        if a.left > 0.0 {
            return None;
        }
        a.at += 1;
        match a.stages.get(a.at) {
            Some(s) => {
                a.left = s.seconds;
                Some(Event::Enter(s.weather))
            }
            None => {
                self.cancel();
                Some(Event::End)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_squall_progresses_and_ends() {
        let mut d = Director::new(7);
        assert_eq!(d.start(false), Weather::Overcast);
        let mut seen = Vec::new();
        for _ in 0..1000 {
            if let Some(e) = d.step(1.0, Mode::Off, 12, false) {
                seen.push(e);
            }
        }
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[0], Event::Enter(Weather::Shower));
        assert!(matches!(seen[1], Event::Enter(w) if w.rain() > 0.8));
        assert_eq!(seen[2], Event::Enter(Weather::Drizzle));
        assert_eq!(seen[4], Event::End);
        assert!(!d.running() && d.wind().is_none());
    }

    #[test]
    fn auto_start_respects_mode_hour_and_gate() {
        assert_eq!(start_rate(Mode::Off, 15), 0.0);
        assert!(start_rate(Mode::Realistic, 15) > start_rate(Mode::Realistic, 3));
        assert!(start_rate(Mode::Frequent, 15) > start_rate(Mode::Realistic, 15));
        let mut d = Director::new(3);
        assert!((0..5000).all(|_| d.step(1.0, Mode::Frequent, 15, false).is_none()));
        assert!((0..50_000).any(|_| d.step(1.0, Mode::Frequent, 15, true).is_some()));
        assert!(d.auto());
    }
}
