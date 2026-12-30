//! What is around the player: cover overhead, its material, and the vehicle cabin.

use crate::weather::joaat;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Material {
    #[default]
    Open,
    Metal,
    Glass,
    Foliage,
    Wood,
    Concrete,
}

macro_rules! hashes {
    ($($name:literal)*) => { &[$(const { joaat($name) }),*] };
}

/// GTA `materials.dat` naming; unknown solid hits read as concrete.
const NAMES: [(Material, &[u32]); 4] = [
    (
        Material::Metal,
        hashes!("metal_solid_small" "metal_solid_medium" "metal_solid_large" "metal_hollow_small"
            "metal_hollow_medium" "metal_hollow_large" "metal_corrugated_iron" "metal_grille"
            "metal_railing" "metal_duct" "car_metal" "metal_sheet" "metal_corrugated"
            "metal_roof" "metal_awning" "metal_tin" "metal_aluminum" "metal_aluminium"
            "metal_steel" "metal_painted" "metal_galvanized" "metal_thin" "metal_hollow_thin"
            "car_metal_thin" "corrugated_iron" "tin_roof"),
    ),
    (
        Material::Glass,
        hashes!("glass_shoot_through" "glass_bulletproof" "glass_opaque" "perspex"
            "car_glass_weak" "car_glass_medium" "car_glass_strong"),
    ),
    (
        Material::Foliage,
        hashes!("bushes" "leaves" "twigs" "tree_bark"),
    ),
    (
        Material::Wood,
        hashes!("wood_solid_small" "wood_solid_medium" "wood_solid_large" "wood_solid_polished"
            "wood_hollow_small" "wood_hollow_medium" "wood_hollow_large"),
    ),
];

fn listed(hash: u32) -> Option<Material> {
    NAMES
        .iter()
        .find(|(_, names)| names.contains(&hash))
        .map(|(m, _)| *m)
}

pub fn material(hash: u32) -> Material {
    listed(hash).unwrap_or(Material::Concrete)
}

pub const MAX_UNSEEN: usize = 16;

/// Remembers a material hash that no list names; true the first time, for up to `MAX_UNSEEN`.
pub fn note_unseen(seen: &mut Vec<u32>, hash: u32) -> bool {
    let new =
        hash != 0 && listed(hash).is_none() && seen.len() < MAX_UNSEEN && !seen.contains(&hash);
    if new {
        seen.push(hash);
    }
    new
}

pub const OFFSETS: [[f32; 2]; 5] = [[0.0, 0.0], [1.2, 0.0], [-1.2, 0.0], [0.0, 1.2], [0.0, -1.2]];

/// One overhead ray's answer: the material hit, if any.
pub type Hit = Option<Material>;

/// Ten frames make a sweep: at each offset a solid-only ray, then an everything ray.
#[derive(Default)]
pub struct Cover {
    step: usize,
    built: [Hit; 5],
    all: [Hit; 5],
    roof: f32,
    foliage: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Overhead {
    pub roof: f32,
    pub foliage: f32,
    pub material: Material,
}

impl Cover {
    /// The ray wanted now: `(offset, solid only)`.
    pub fn wanted(&self) -> ([f32; 2], bool) {
        (OFFSETS[self.step / 2], self.step.is_multiple_of(2))
    }

    pub fn record(&mut self, hit: Hit) {
        let i = self.step / 2;
        if self.step.is_multiple_of(2) {
            self.built[i] = hit;
        } else {
            self.all[i] = hit;
        }
        self.step = (self.step + 1) % 10;
    }

    fn leafy(&self, i: usize) -> bool {
        self.built[i] == Some(Material::Foliage)
            || (self.built[i].is_none() && self.all[i].is_some())
    }

    fn solid(&self, i: usize) -> Option<Material> {
        self.built[i].filter(|m| *m != Material::Foliage)
    }

    pub fn smooth(&mut self, dt: f32) -> Overhead {
        let roof = (0..5).filter(|&i| self.solid(i).is_some()).count() as f32 / 5.0;
        let foliage = (0..5).filter(|&i| self.leafy(i)).count() as f32 / 5.0;
        self.roof = ease(self.roof, roof, dt, 0.25);
        self.foliage = ease(self.foliage, foliage, dt, 0.25);
        let material = (0..5)
            .find_map(|i| self.solid(i))
            .unwrap_or(if foliage > 0.0 {
                Material::Foliage
            } else {
                Material::Open
            });
        Overhead {
            roof: self.roof,
            foliage: self.foliage,
            material,
        }
    }
}

pub fn ease(from: f32, to: f32, dt: f32, tau: f32) -> f32 {
    from + (to - from) * (1.0 - (-dt.max(0.0) / tau).exp())
}

/// How closed a cabin is: 0 open air, 1 with roof, glass and doors all shut.
pub fn cabin_seal(
    roofed: bool,
    convertible: bool,
    roof_state: i32,
    windows_intact: [bool; 4],
    door_angles: [f32; 4],
) -> f32 {
    if !roofed || (convertible && roof_state == 2) {
        return 0.0;
    }
    let roof = if convertible && matches!(roof_state, 1 | 3) {
        0.4
    } else {
        1.0
    };
    let broken = windows_intact.iter().filter(|&&w| !w).count() as f32;
    let open: f32 = door_angles
        .iter()
        .filter(|a| a.is_finite())
        .map(|a| (a * 2.0).clamp(0.0, 1.0))
        .sum();
    (roof * (1.0 - 0.18 * broken - 0.3 * open)).clamp(0.0, 1.0)
}

/// A damaged or ripped-off door counts as fully open.
pub fn door_angle(angle: f32, damaged: bool) -> f32 {
    if damaged { 1.0 } else { angle }
}

/// Indoors by the interior id, or by two of the four build flags.
pub fn indoors(interior: i32, flags: [u8; 4]) -> bool {
    interior != 0 || flags.iter().filter(|&&f| f == 1).count() >= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_separates_roof_from_foliage() {
        let mut c = Cover::default();
        for i in 0..5 {
            assert!(c.wanted().1);
            c.record((i < 2).then_some(Material::Metal));
            c.record(Some(Material::Concrete));
        }
        let mut o = Overhead::default();
        for _ in 0..200 {
            o = c.smooth(0.05);
        }
        assert!((o.roof - 0.4).abs() < 0.01 && (o.foliage - 0.6).abs() < 0.01);
        assert_eq!(o.material, Material::Metal);
        assert_eq!(material(joaat("leaves")), Material::Foliage);
        assert_eq!(material(1), Material::Concrete);
    }

    #[test]
    fn awning_names_are_metal_and_unknown_hashes_log_once() {
        for name in [
            "metal_sheet",
            "metal_corrugated",
            "metal_corrugated_iron",
            "metal_roof",
            "metal_awning",
            "metal_tin",
            "metal_aluminum",
            "metal_aluminium",
            "metal_steel",
            "metal_painted",
            "metal_galvanized",
            "metal_thin",
            "metal_hollow_thin",
            "car_metal_thin",
            "corrugated_iron",
            "tin_roof",
        ] {
            assert_eq!(material(joaat(name)), Material::Metal, "{name}");
        }
        let mut seen = Vec::new();
        assert!(!note_unseen(&mut seen, 0) && !note_unseen(&mut seen, joaat("tin_roof")));
        assert!(note_unseen(&mut seen, 1) && !note_unseen(&mut seen, 1));
        for hash in 2..=16 {
            assert!(note_unseen(&mut seen, hash));
        }
        assert!(!note_unseen(&mut seen, 17));
    }

    #[test]
    fn seal_indoor_and_smoothing() {
        let shut = cabin_seal(true, false, 0, [true; 4], [0.0; 4]);
        assert_eq!(shut, 1.0);
        assert!(cabin_seal(true, false, 0, [false, true, true, true], [0.0; 4]) < shut);
        assert_eq!(cabin_seal(true, true, 2, [true; 4], [0.0; 4]), 0.0);
        let lost = [door_angle(0.0, true), door_angle(0.0, false), 0.0, 0.0];
        assert_eq!(
            cabin_seal(true, false, 0, [true; 4], lost),
            cabin_seal(true, false, 0, [true; 4], [1.0, 0.0, 0.0, 0.0])
        );
        assert!(cabin_seal(true, false, 0, [true; 4], lost) < shut);
        assert!(indoors(5, [0; 4]) && indoors(0, [1, 1, 0, 0]) && !indoors(0, [1, 0, 0, 0]));
        let e = ease(0.0, 1.0, 0.1, 0.1);
        assert!(e > 0.6 && e < 0.7);
    }
}
