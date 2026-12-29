//! Weather names and what each means for rain.

pub const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let (mut h, mut i) = (0u32, 0);
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weather {
    Clear,
    ScatteredClouds,
    Clouds,
    Overcast,
    Drizzle,
    Shower,
    Rain,
    HeavyRain,
    Thunderstorm,
    TropicalStorm,
    Hurricane,
}

impl Weather {
    const ALL: [Self; 11] = [
        Self::Clear,
        Self::ScatteredClouds,
        Self::Clouds,
        Self::Overcast,
        Self::Drizzle,
        Self::Shower,
        Self::Rain,
        Self::HeavyRain,
        Self::Thunderstorm,
        Self::TropicalStorm,
        Self::Hurricane,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Clear => "am_clear",
            Self::ScatteredClouds => "am_scattered_clouds",
            Self::Clouds => "am_clouds",
            Self::Overcast => "am_overcast",
            Self::Drizzle => "am_drizzle",
            Self::Shower => "am_shower",
            Self::Rain => "am_rain",
            Self::HeavyRain => "am_heavyrain",
            Self::Thunderstorm => "am_thunder_storm",
            Self::TropicalStorm => "am_tropical_storm",
            Self::Hurricane => "am_hurricane",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Clear => "Clear",
            Self::ScatteredClouds => "Scattered Clouds",
            Self::Clouds => "Cloudy",
            Self::Overcast => "Overcast",
            Self::Drizzle => "Drizzle",
            Self::Shower => "Shower",
            Self::Rain => "Rain",
            Self::HeavyRain => "Heavy Rain",
            Self::Thunderstorm => "Thunderstorm",
            Self::TropicalStorm => "Tropical Storm",
            Self::Hurricane => "Hurricane",
        }
    }

    pub const fn hash(self) -> u32 {
        joaat(self.name())
    }

    pub fn from_hash(hash: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.hash() == hash)
    }

    /// Expected rain intensity, 0..1.
    pub const fn rain(self) -> f32 {
        match self {
            Self::Clear | Self::ScatteredClouds | Self::Clouds | Self::Overcast => 0.0,
            Self::Drizzle => 0.2,
            Self::Shower => 0.45,
            Self::Rain => 0.6,
            Self::HeavyRain => 0.85,
            Self::Thunderstorm => 0.9,
            Self::TropicalStorm | Self::Hurricane => 1.0,
        }
    }

    pub const fn has_thunder(self) -> bool {
        matches!(
            self,
            Self::Thunderstorm | Self::TropicalStorm | Self::Hurricane
        )
    }

    /// The preset after this one in the cycle action.
    pub const fn cycled(current: Option<Self>) -> Self {
        match current {
            Some(Self::Drizzle) => Self::Rain,
            Some(Self::Rain) => Self::HeavyRain,
            Some(Self::HeavyRain) => Self::Thunderstorm,
            Some(Self::Thunderstorm) => Self::TropicalStorm,
            Some(Self::TropicalStorm) => Self::Clear,
            _ => Self::Drizzle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_reference_and_round_trips() {
        assert_eq!(joaat("adder"), 0xB779_A091);
        assert_eq!(joaat("ADDER"), joaat("adder"));
        for w in Weather::ALL {
            assert_eq!(Weather::from_hash(w.hash()), Some(w));
        }
        assert_eq!(Weather::from_hash(0), None);
    }

    #[test]
    fn cycle_walks_every_preset_back_to_clear() {
        let mut w = Weather::Clear;
        let seen: Vec<_> = (0..6)
            .map(|_| {
                w = Weather::cycled(Some(w));
                w
            })
            .collect();
        assert_eq!(seen.last(), Some(&Weather::Clear));
        assert_eq!(seen[3], Weather::Thunderstorm);
    }
}
