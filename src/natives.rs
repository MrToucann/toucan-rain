//! Script-thread native calls. Vectors are two cells (`x | y << 32`, `z`); handles are two cells.

use pengvin_mod::hooks::Natives;

use crate::env::{self, Hit, cabin_seal};
use crate::weather::Weather;

const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
const GET_CURR_WEATHER_STATE: u64 = 0xCBD0_EB0D_F539_864D;
const GET_RAIN_LEVEL: u64 = 0x3ECF_DDB4_6CE4_A0B3;
const SET_WIND_SPEED: u64 = 0x23FB_5660_2FF3_D27D;
/// Named `SET_WIND_DIRECTION` upstream; in 1.0.2.1 it forces surface wetness.
const SET_WETNESS_OVERRIDE: u64 = 0xA0A8_2DD5_D52B_BF6E;
const CLEAR_WETNESS_OVERRIDE: u64 = 0xA117_AF47_CF2C_2E11;
const SET_PUDDLE_OVERRIDE: u64 = 0x6A9F_030D_8D98_4D25;
const CLEAR_PUDDLE_OVERRIDE: u64 = 0x3A56_D3FE_817F_F82F;
const REMOVE_WETNESS: u64 = 0x35DE_CF1A_3B15_507B;
const FORCE_LIGHTNING_FLASH: u64 = 0xAEF0_5F7F_C962_4A4D;
const FORCE_LIGHTNING_STRIKE_AT_COORDS: u64 = 0x2E86_A683_986B_CAC8;
const DOES_VEHICLE_HAVE_DOOR: u64 = 0x668E_1BDB_C2DA_5019;
const CLEAR_OVERRIDE_WEATHER: u64 = 0x9001_C33C_7F5C_670E;
const CLEAR_WEATHER_PERSIST: u64 = 0xECE1_B516_27A2_01A3;
const SET_WEATHER_FROZEN: u64 = 0x247E_EB50_28B5_3208;
const GET_WEATHER_FROZEN: u64 = 0x538F_38AD_956F_1774;
const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
const GET_INTERIOR_FROM_ENTITY: u64 = 0xA89B_909E_4BE8_9767;
const START_SYNC_LOS_PROBE: u64 = 0x5CE1_AA79_C886_F927;
const GET_SHAPE_RESULT_MATERIAL: u64 = 0xCB8B_C037_6085_ADD5;
const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
const IS_MODEL_OPEN: [u64; 4] = [
    0xDEDA_3388_8CCE_42E0, // bike
    0xA48B_C4EA_8663_0383, // boat
    0xD7CA_5AE9_D45F_5198, // bicycle
    0xEAFC_EB0E_8164_EABF, // quadbike
];
const DOES_VEHICLE_HAVE_ROOF: u64 = 0x1D78_6AA9_6BCE_2FAF;
const IS_VEHICLE_A_CONVERTIBLE: u64 = 0x4393_C2F1_8484_220C;
const GET_CONVERTIBLE_ROOF_STATE: u64 = 0xB0FD_0B99_6326_BA85;
const IS_VEHICLE_WINDOW_INTACT: u64 = 0xC1FA_4ED3_F186_EF59;
const GET_VEHICLE_DOOR_ANGLE_RATIO: u64 = 0x098A_5D55_219F_EBD4;
const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;
const IS_PED_SWIMMING_UNDER_WATER: u64 = 0xAC66_D0CB_3FDB_7965;
const IS_VEHICLE_DOOR_DAMAGED: u64 = 0x1CCF_9BB8_A965_3CFA;

/// What stops a "solid" ray: world, vehicles, objects, glass.
const BUILT: u64 = 1 | 2 | 16 | 64;
/// All but peds (4 and 8): a ray from inside a vehicle must not hit the player's own head.
const EVERYTHING: u64 = 0xFFFF_FFFF & !(4 | 8);
const RAY_HEIGHT: f32 = 40.0;
const VEHICLES: u64 = 2;

/// In a vehicle no ray sees vehicles: only the world shelters it, not its own roof or trailer.
fn probe_flags(solid_only: bool, in_vehicle: bool) -> u64 {
    let flags = if solid_only { BUILT } else { EVERYTHING };
    if in_vehicle { flags & !VEHICLES } else { flags }
}

/// The title writes these with aligned moves.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Cell([u64; 2]);

fn bits(v: f32) -> u64 {
    u64::from(v.to_bits())
}

fn pack_xy(x: f32, y: f32) -> u64 {
    bits(x) | bits(y) << 32
}

fn vec3(r: [u64; 2]) -> Option<[f32; 3]> {
    let v = [r[0] as u32, (r[0] >> 32) as u32, r[1] as u32].map(f32::from_bits);
    v.iter().all(|c| c.is_finite()).then_some(v)
}

/// Rear windows (2, 3) of a vehicle without that door are absent, not broken.
fn window_intact(i: u64, no_door: bool, intact: impl FnOnce() -> bool) -> bool {
    (i >= 2 && no_door) || intact()
}

#[derive(Clone, Copy, Default)]
pub struct Vehicle {
    pub handle: [u64; 2],
    pub roofed: bool,
    pub seal: f32,
}

#[derive(Clone, Copy)]
pub struct Game(Natives);

impl Game {
    pub fn on_script_thread(natives: Natives) -> Option<Self> {
        natives.on_script_thread().then_some(Self(natives))
    }

    fn has(self, hash: u64) -> bool {
        self.0.exists(hash)
    }

    fn call<const N: usize>(self, hash: u64, args: &[u64]) -> Option<[u64; N]> {
        if !self.has(hash) {
            return None;
        }
        // SAFETY: on the script thread (`on_script_thread`); arg cells match each handler.
        unsafe { self.0.call::<N>(hash, args) }
    }

    fn run(self, hash: u64, args: &[u64]) {
        let _ = self.call::<1>(hash, args);
    }

    fn flag(self, hash: u64, args: &[u64]) -> bool {
        self.call::<1>(hash, args).is_some_and(|r| r[0] & 0xFF != 0)
    }

    fn float(self, hash: u64) -> Option<f32> {
        self.call::<1>(hash, &[])
            .map(|r| f32::from_bits(r[0] as u32))
            .filter(|v| v.is_finite())
    }

    /// `transition_s == 0` applies at once. `persist` keeps the weather until cleared.
    pub fn set_weather(self, weather: Weather, transition_s: f32, persist: bool) {
        let blend = transition_s > 0.0;
        self.run(
            SET_WEATHER_TYPE,
            &[
                u64::from(weather.hash()),
                u64::from(!blend),
                u64::from(persist),
                u64::from(blend),
                bits(transition_s),
                0,
                0,
            ],
        );
    }

    /// `(previous, next, blend)`.
    pub fn weather_state(self) -> Option<(u32, u32, f32)> {
        let mut out = [Cell::default(); 3];
        let ptrs = out.each_mut().map(|c| c.0.as_mut_ptr() as u64);
        self.call::<1>(GET_CURR_WEATHER_STATE, &ptrs)?;
        // SAFETY: our buffers, written by the native.
        let [a, b, c] = out
            .each_ref()
            .map(|c| unsafe { std::ptr::read_volatile(&c.0) });
        let blend = f32::from_bits(c[0] as u32);
        Some((
            a[0] as u32,
            b[0] as u32,
            if blend.is_finite() {
                blend.clamp(0.0, 1.0)
            } else {
                0.0
            },
        ))
    }

    pub fn rain_level(self) -> f32 {
        self.float(GET_RAIN_LEVEL).unwrap_or(0.0)
    }

    /// A negative speed clears the floor.
    pub fn set_wind_floor(self, speed: f32) {
        self.run(SET_WIND_SPEED, &[bits(speed)]);
    }

    pub fn set_wetness(self, wetness: f32, puddle: f32) {
        self.run(SET_WETNESS_OVERRIDE, &[bits(wetness)]);
        self.run(SET_PUDDLE_OVERRIDE, &[bits(puddle)]);
    }

    pub fn clear_wetness(self) {
        self.run(CLEAR_WETNESS_OVERRIDE, &[]);
        self.run(CLEAR_PUDDLE_OVERRIDE, &[]);
    }

    pub fn remove_wetness(self) {
        self.run(REMOVE_WETNESS, &[]);
        self.clear_wetness();
    }

    pub fn lightning(self) {
        self.run(FORCE_LIGHTNING_FLASH, &[]);
    }

    /// A bolt at `pos`; a plain flash where the title lacks that native.
    pub fn force_lightning_at(self, pos: [f32; 3]) -> bool {
        if !self.has(FORCE_LIGHTNING_STRIKE_AT_COORDS) {
            self.lightning();
            return false;
        }
        if !pos.iter().all(|c| c.is_finite()) {
            return false;
        }
        self.run(
            FORCE_LIGHTNING_STRIKE_AT_COORDS,
            &[pack_xy(pos[0], pos[1]), bits(pos[2])],
        );
        true
    }

    pub fn release_weather(self) {
        self.run(CLEAR_OVERRIDE_WEATHER, &[]);
        self.run(CLEAR_WEATHER_PERSIST, &[]);
    }

    pub fn unfreeze_weather(self) {
        self.run(SET_WEATHER_FROZEN, &[0]);
    }

    pub fn weather_frozen(self) -> bool {
        self.flag(GET_WEATHER_FROZEN, &[])
    }

    pub fn hour(self) -> u32 {
        self.call::<1>(GET_CLOCK_HOURS, &[])
            .map_or(12, |r| (r[0] as u32).min(23))
    }

    /// Gameplay camera yaw in radians.
    pub fn camera_yaw(self) -> f32 {
        self.call::<2>(GET_GAMEPLAY_CAM_ROT, &[2])
            .map(|r| f32::from_bits(r[1] as u32))
            .filter(|y| y.is_finite())
            .unwrap_or(0.0)
    }

    pub fn player(self) -> Option<[u64; 2]> {
        self.call::<2>(PLAYER_PED_ID, &[]).filter(|p| *p != [0, 0])
    }

    pub fn position(self, ped: [u64; 2]) -> Option<[f32; 3]> {
        let r = self.call::<2>(GET_ENTITY_COORDS, &[ped[0], ped[1], 1])?;
        vec3(r).filter(|v| *v != [0.0; 3])
    }

    pub fn underwater(self, ped: [u64; 2]) -> bool {
        self.flag(IS_PED_SWIMMING_UNDER_WATER, &ped)
    }

    /// Zero when on foot.
    pub fn vehicle_handle(self, ped: [u64; 2]) -> [u64; 2] {
        self.call::<2>(GET_VEHICLE_PED_IS_USING, &ped)
            .unwrap_or_default()
    }

    pub fn interior(self, ped: [u64; 2]) -> i32 {
        self.call::<1>(GET_INTERIOR_FROM_ENTITY, &ped)
            .map_or(0, |r| r[0] as u32 as i32)
    }

    /// One ray straight up: the hit and its raw material hash (0 on a miss).
    /// None: no answer this frame.
    pub fn overhead(
        self,
        at: [f32; 3],
        offset: [f32; 2],
        solid_only: bool,
        ignore: [u64; 2],
        in_vehicle: bool,
    ) -> Option<(Hit, u32)> {
        let [x, y, z] = at;
        let flat = pack_xy(x + offset[0], y + offset[1]);
        let flags = probe_flags(solid_only, in_vehicle);
        let args = [
            flat,
            bits(z + 1.1),
            flat,
            bits(z + RAY_HEIGHT),
            flags,
            ignore[0],
            ignore[1],
            0,
        ];
        let handle = self.call::<1>(START_SYNC_LOS_PROBE, &args)?[0] & 0xFFFF_FFFF;
        if handle == 0 {
            return None;
        }
        let mut out = [Cell::default(); 5];
        let [hit, end, normal, material, entity] = out.each_mut().map(|c| c.0.as_mut_ptr() as u64);
        let status = self.call::<1>(
            GET_SHAPE_RESULT_MATERIAL,
            &[handle, hit, end, normal, material, entity],
        )?[0] as u32;
        if status != 2 {
            return None;
        }
        // SAFETY: our buffers, written by the native.
        let [hit, material] = [0, 3].map(|i| unsafe { std::ptr::read_volatile(&out[i].0) });
        let hash = if hit[0] as u32 != 0 {
            material[0] as u32
        } else {
            0
        };
        Some(((hit[0] as u32 != 0).then(|| env::material(hash)), hash))
    }

    pub fn vehicle(self, veh: [u64; 2]) -> Option<Vehicle> {
        if veh == [0, 0] {
            return None;
        }
        let model = self
            .call::<1>(GET_ENTITY_MODEL, &veh)
            .map_or(0, |r| r[0] as u32);
        let open = IS_MODEL_OPEN
            .into_iter()
            .any(|h| self.flag(h, &[u64::from(model)]));
        let args = |i: u64| [veh[0], veh[1], i];
        let convertible = self.flag(IS_VEHICLE_A_CONVERTIBLE, &args(0));
        let roof_state = if convertible {
            self.call::<1>(GET_CONVERTIBLE_ROOF_STATE, &veh)
                .map_or(0, |r| r[0] as u32 as i32)
        } else {
            0
        };
        // A convertible counts only with its roof fully up.
        let roofed = !open && roof_state == 0 && self.flag(DOES_VEHICLE_HAVE_ROOF, &veh);
        // A missing native reads as intact and shut.
        let missing = |i: u64| {
            self.has(DOES_VEHICLE_HAVE_DOOR) && !self.flag(DOES_VEHICLE_HAVE_DOOR, &args(i))
        };
        let windows = [0, 1, 2, 3].map(|i| {
            window_intact(i, missing(i), || {
                self.call::<1>(IS_VEHICLE_WINDOW_INTACT, &args(i))
                    .is_none_or(|r| r[0] & 0xFF != 0)
            })
        });
        let doors = [0, 1, 2, 3].map(|i| {
            // A coupe's missing rear doors must not read as ripped off.
            if missing(i) {
                return 0.0;
            }
            let angle = self
                .call::<1>(GET_VEHICLE_DOOR_ANGLE_RATIO, &args(i))
                .map_or(0.0, |r| f32::from_bits(r[0] as u32));
            env::door_angle(angle, self.flag(IS_VEHICLE_DOOR_DAMAGED, &args(i)))
        });
        Some(Vehicle {
            handle: veh,
            roofed,
            seal: cabin_seal(roofed, convertible, roof_state, windows, doors),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coupe_has_no_broken_rear_windows() {
        let coupe = [0, 1, 2, 3].map(|i| window_intact(i, i >= 2, || i < 2));
        assert_eq!(coupe, [true; 4]);
        // A real broken window still counts, front or rear.
        assert!(!window_intact(0, true, || false));
        assert!(!window_intact(2, false, || false));
    }

    #[test]
    fn overhead_probe_in_a_vehicle_ignores_vehicles() {
        assert_eq!(probe_flags(true, true), 1 | 16 | 64);
        assert_eq!(probe_flags(false, true) & VEHICLES, 0);
        assert_eq!(probe_flags(true, false), BUILT);
        for (solid, in_vehicle) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(probe_flags(solid, in_vehicle) & (4 | 8), 0);
        }
    }
}
