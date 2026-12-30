//! Surface wetness and puddles that outlast the rain.

#[derive(Clone, Copy, Debug, Default)]
pub struct Wetness {
    pub surface: f32,
    pub puddle: f32,
    /// Whether the last step asked for an override.
    forcing: bool,
    /// "Dry Roads Now" holds zero overrides, or the game restores its ambient wetness floor.
    dry_hold: bool,
    saw_dry_after_hold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Override {
    pub surface: f32,
    pub puddle: f32,
}

const RAINING: f32 = 0.02;
const DRY: f32 = 0.01;
/// At or below this, the rain a dry hold was pressed in is over.
const HOLD_DRY: f32 = 0.05;
/// Above this, after a dry spell, a new rain event has begun.
const NEW_RAIN: f32 = 0.08;

/// Evaporation speed: midday sun dries faster, night and overcast slower.
pub fn dry_factor(hour: u32, overcast: bool) -> f32 {
    if overcast || !(6..20).contains(&hour) {
        0.65
    } else if (10..16).contains(&hour) {
        1.35
    } else {
        1.0
    }
}

impl Wetness {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Dries at once and keeps dry until a new rain event.
    pub fn force_dry(&mut self) {
        *self = Self {
            forcing: true,
            dry_hold: true,
            ..Self::default()
        };
    }

    pub fn holding(&self) -> bool {
        self.dry_hold
    }

    pub fn forcing(&self) -> bool {
        self.forcing
    }

    /// Ends a dry hold, if there is one.
    pub fn release_dry(&mut self) {
        if self.dry_hold {
            self.reset();
        }
    }

    /// Advances by `dt` seconds; returns what to force on the game, if anything.
    pub fn step(
        &mut self,
        dt: f32,
        rain: f32,
        hour: u32,
        overcast: bool,
        dry_minutes: f32,
        boost: f32,
    ) -> Option<Override> {
        let rain = if rain.is_finite() {
            rain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.dry_hold {
            self.saw_dry_after_hold |= rain <= HOLD_DRY;
            if self.saw_dry_after_hold && rain > NEW_RAIN {
                self.reset();
            } else {
                return Some(Override {
                    surface: 0.0,
                    puddle: 0.0,
                });
            }
        }
        let raining = rain > RAINING;
        if raining {
            // Light rain only gets roads so wet; what is already there is never taken away.
            let grow = |now: f32, add: f32, cap: f32| (now + add).min(cap.min(1.0)).max(now);
            self.surface = grow(self.surface, dt * rain / 20.0, rain * 2.0);
            self.puddle = grow(self.puddle, dt * rain / 90.0, rain * 1.2);
        } else {
            let fall = dt * dry_factor(hour, overcast) / (dry_minutes.max(1.0) * 60.0);
            self.surface = (self.surface - fall).max(0.0);
            self.puddle = (self.puddle - fall).max(0.0);
        }
        if self.surface < DRY && self.puddle < DRY {
            if !raining {
                self.reset();
            }
            self.forcing = false;
            return None;
        }
        // On the first wetting of dry roads, leave the game's own wetting alone until the tracker
        // has caught up, so an override never dries an already wet road. Once forcing, never let go
        // for heavier rain: that would snap the road dry.
        if raining && !self.forcing && self.surface < rain {
            return None;
        }
        self.forcing = true;
        Some(Override {
            surface: self.surface,
            puddle: (self.puddle * boost).min(1.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn soak(w: &mut Wetness) {
        for _ in 0..200 {
            w.step(1.0, 1.0, 12, false, 5.0, 1.0);
        }
    }

    #[test]
    fn charges_then_dries_over_the_configured_time() {
        let mut w = Wetness::default();
        assert_eq!(w.step(1.0, 1.0, 12, false, 5.0, 1.0), None);
        soak(&mut w);
        assert_eq!((w.surface, w.puddle), (1.0, 1.0));
        for _ in 0..150 {
            w.step(1.0, 0.0, 8, false, 5.0, 1.0);
        }
        assert!((w.surface - 0.5).abs() < 0.01);
        for _ in 0..160 {
            w.step(1.0, 0.0, 8, false, 5.0, 1.0);
        }
        assert_eq!(w.step(1.0, 0.0, 8, false, 5.0, 1.0), None);
        assert_eq!(w.surface, 0.0);
    }

    #[test]
    fn force_dry_holds_through_a_fade_out_until_a_new_storm() {
        let mut w = Wetness::default();
        soak(&mut w);
        w.force_dry();
        let dry = Some(Override {
            surface: 0.0,
            puddle: 0.0,
        });
        // Pressed while raining, then a Clear transition fades the rain out.
        for rain in [1.0, 0.5, 0.09, 0.04, 0.0, 0.07] {
            assert_eq!(w.step(1.0, rain, 12, false, 5.0, 1.0), dry);
        }
        assert!(w.holding());
        assert_eq!(w.step(1.0, 0.5, 12, false, 5.0, 1.0), None);
        assert!(!w.holding() && w.surface > 0.0);
    }

    #[test]
    fn heavier_re_rain_keeps_the_override() {
        let mut w = Wetness::default();
        soak(&mut w);
        for _ in 0..150 {
            w.step(1.0, 0.0, 8, false, 5.0, 1.0);
        }
        let before = w.surface;
        let o = w.step(0.1, 1.0, 8, false, 5.0, 1.0).unwrap();
        assert!(o.surface >= before && o.surface < 1.0);
    }

    #[test]
    fn sun_dries_faster_than_night_and_boost_is_bounded() {
        assert!(dry_factor(12, false) > dry_factor(8, false));
        assert_eq!(dry_factor(12, true), 0.65);
        assert_eq!(dry_factor(23, false), 0.65);
        let mut w = Wetness::default();
        soak(&mut w);
        let o = w.step(1.0, 0.0, 12, false, 5.0, 2.0).unwrap();
        assert_eq!(o.puddle, 1.0);
        assert!(o.surface < 1.0);
    }
}
