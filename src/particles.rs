//! Live tuning of the title's 3D GPU rain (Build 1.0.2.1).
//! Every value is written relative to what the title holds, and put back when not wanted.

use std::sync::atomic::{AtomicU32, Ordering};

use pengvin_mod::Host;

const COUNT: usize = 0x09e6_fc5c;
const PTR: usize = 0x09e6_fc60;
const EMITTER: usize = 0x09e6_fe70;
const PARTICLE_OVERRIDE: usize = 0x09e6_ffd0;
const MIST_OVERRIDE: usize = 0x09e6_ffd4;
const WEATHER_PARTICLE: usize = 0x0ab4_a03c;
const WEATHER_MIST: usize = 0x0ab4_a040;
const STRIDE: usize = 0x240;

/// Wind influence, wind min, wind max, wind slant, box spread, child scale.
const FIELDS: [usize; 6] = [0xe4, 0xf0, 0xf4, 0xf8, 0x128, 0x224];
const SLANT: usize = 3;
const SPREAD: usize = 4;
const CHILD: usize = 5;

/// Guarded title-memory access, abstracted so the tuner can be tested offline.
pub trait Mem {
    fn read(&self, addr: usize, out: &mut [u8]) -> bool;
    /// Stores an aligned word; `false` if it faulted.
    fn store(&self, addr: usize, value: u32) -> bool;
}

pub struct HostMem(pub Host);

impl Mem for HostMem {
    fn read(&self, addr: usize, out: &mut [u8]) -> bool {
        self.0.memory().read(addr, out)
    }

    fn store(&self, addr: usize, value: u32) -> bool {
        if !addr.is_multiple_of(4) || !self.0.memory().is_readable(addr, 4) {
            return false;
        }
        self.0
            .memory_ext()
            // SAFETY: aligned title word, validated by the caller; the guard catches faults.
            .run_guarded(|| unsafe {
                AtomicU32::from_ptr(addr as *mut u32).store(value, Ordering::Relaxed);
            })
            .is_ok()
    }
}

fn read_u32(mem: &impl Mem, addr: usize) -> Option<u32> {
    let mut b = [0; 4];
    mem.read(addr, &mut b).then(|| u32::from_le_bytes(b))
}

fn read_usize(mem: &impl Mem, addr: usize) -> Option<usize> {
    let mut b = [0; 8];
    mem.read(addr, &mut b)
        .then(|| u64::from_le_bytes(b) as usize)
}

fn read_f32(mem: &impl Mem, addr: usize) -> Option<f32> {
    read_u32(mem, addr)
        .map(f32::from_bits)
        .filter(|v| v.is_finite())
}

#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub enabled: bool,
    pub density: f32,
    pub slant: f32,
    pub splash: f32,
    pub spread: f32,
}

/// `baseline * mult`, held to `0..=max` without moving a baseline that is already outside it.
pub fn scaled(base: f32, mult: f32, max: f32) -> f32 {
    if (mult - 1.0).abs() < 1e-4 {
        base
    } else {
        (base * mult).clamp(base.min(0.0), base.max(max))
    }
}

/// `(particle, mist)` overrides, or `None` to leave the weather in charge. The particle half
/// follows density alone; mist follows density and splash.
pub fn overrides(t: Tuning, ready: bool, rain: f32, mist: f32) -> Option<(Option<f32>, f32)> {
    let changed = |m: f32| (m - 1.0).abs() > 1e-4;
    let (density, splash) = (changed(t.density), changed(t.splash));
    let wanted = t.enabled && ready && (density || splash) && rain > 0.01;
    wanted.then(|| {
        (
            density.then(|| (rain * t.density).clamp(0.0, 2.5)),
            (mist * t.density * t.splash).clamp(0.0, 2.5),
        )
    })
}

#[derive(Clone, Copy)]
struct Field {
    base: f32,
    /// What the title held after our latest look or write.
    last: f32,
}

struct Snapshot {
    ptr: usize,
    count: u32,
    entries: Vec<[Option<Field>; 6]>,
}

#[derive(Default)]
pub struct Tuner {
    snapshot: Option<Snapshot>,
    /// Which of the `[particle, mist]` overrides hold our values.
    forcing: [bool; 2],
    /// Whether the active rain entry has been logged.
    logged_active: bool,
}

/// The settings array, if the title's count and pointer look like one.
fn array(mem: &impl Mem, base: usize) -> Option<(usize, u32)> {
    let count = read_u32(mem, base + COUNT)?;
    let ptr = read_usize(mem, base + PTR)?;
    ((1..=64).contains(&count) && ptr >= 0x10000 && ptr.is_multiple_of(8)).then_some((ptr, count))
}

impl Tuner {
    /// One frame. `level` stands in for the weather's intensity if that is unreadable.
    /// Returns a description of a new snapshot, for the log.
    pub fn update(&mut self, mem: &impl Mem, base: usize, t: Tuning, level: f32) -> Option<String> {
        if base == 0 {
            return None;
        }
        let rain = read_f32(mem, base + WEATHER_PARTICLE).unwrap_or(level);
        let mist = read_f32(mem, base + WEATHER_MIST).unwrap_or(rain);
        self.apply_overrides(mem, base, overrides(t, true, rain, mist));

        // A stale snapshot is dropped, never written back.
        let Some((ptr, count)) = array(mem, base) else {
            self.snapshot = None;
            self.logged_active = false;
            return None;
        };
        let mut log = None;
        if self
            .snapshot
            .as_ref()
            .is_none_or(|s| s.ptr != ptr || s.count != count)
        {
            let snapshot = Snapshot::take(mem, ptr, count)?;
            log = Some(snapshot.describe(mem, base));
            self.snapshot = Some(snapshot);
            self.logged_active = false;
        }
        let pick = |m: f32| if t.enabled { m } else { 1.0 };
        let wanted = [
            (SLANT, pick(t.slant), 100.0),
            (SPREAD, pick(t.spread), 200.0),
            (CHILD, pick(t.splash), 10.0),
        ];
        let snapshot = self.snapshot.as_mut()?;
        for (i, entry) in snapshot.entries.iter_mut().enumerate() {
            for (field, mult, max) in wanted {
                let addr = ptr + i * STRIDE + FIELDS[field];
                let Some(now) = read_f32(mem, addr) else {
                    continue;
                };
                // A field skipped by the snapshot is adopted once it reads as a number.
                let f = entry[field].get_or_insert(Field {
                    base: now,
                    last: now,
                });
                // The title rewrote it: that is the new baseline.
                if now.to_bits() != f.last.to_bits() {
                    f.base = now;
                    f.last = now;
                }
                let target = scaled(f.base, mult, max);
                let exact = target.to_bits() == f.base.to_bits();
                if target.is_finite()
                    && ((target - now).abs() > 1e-4 || (exact && now.to_bits() != target.to_bits()))
                    && mem.store(addr, target.to_bits())
                {
                    f.last = target;
                }
            }
        }
        if !self.logged_active && rain > 0.01 && snapshot.active(mem, base).is_some() {
            self.logged_active = true;
            log = Some(snapshot.describe(mem, base));
        }
        log
    }

    fn apply_overrides(&mut self, mem: &impl Mem, base: usize, wanted: Option<(Option<f32>, f32)>) {
        let values = wanted.map_or([None, None], |(particle, mist)| [particle, Some(mist)]);
        let addrs = [PARTICLE_OVERRIDE, MIST_OVERRIDE];
        for ((value, off), ours) in values.into_iter().zip(addrs).zip(&mut self.forcing) {
            match value {
                Some(v) => *ours |= mem.store(base + off, v.to_bits()),
                // Only ours are released, so a cutscene's override survives.
                None if *ours => *ours = !mem.store(base + off, (-1.0f32).to_bits()),
                None => {}
            }
        }
    }

    /// Hands rain intensity back to the weather (paused, loading).
    pub fn release(&mut self, mem: &impl Mem, base: usize) {
        if base != 0 {
            self.apply_overrides(mem, base, None);
        }
    }

    /// Releases the overrides and puts every field we changed back.
    pub fn restore(&mut self, mem: &impl Mem, base: usize) {
        self.release(mem, base);
        self.logged_active = false;
        let Some(snapshot) = self.snapshot.take() else {
            return;
        };
        if base == 0 || array(mem, base) != Some((snapshot.ptr, snapshot.count)) {
            return;
        }
        for (i, entry) in snapshot.entries.iter().enumerate() {
            for (field, f) in entry.iter().enumerate() {
                let Some(f) = f else { continue };
                let addr = snapshot.ptr + i * STRIDE + FIELDS[field];
                let ours = read_f32(mem, addr).is_some_and(|v| v.to_bits() == f.last.to_bits());
                if ours && f.last.to_bits() != f.base.to_bits() {
                    mem.store(addr, f.base.to_bits());
                }
            }
        }
    }
}

impl Snapshot {
    fn take(mem: &impl Mem, ptr: usize, count: u32) -> Option<Self> {
        let entries: Vec<_> = (0..count as usize)
            .map(|i| {
                FIELDS.map(|off| {
                    read_f32(mem, ptr + i * STRIDE + off).map(|v| Field { base: v, last: v })
                })
            })
            .collect();
        // A wholly unreadable array is not ready yet; a single bad field is only skipped.
        entries
            .iter()
            .any(|e| e.iter().any(Option::is_some))
            .then_some(Self {
                ptr,
                count,
                entries,
            })
    }

    /// The settings index the emitter is using, if it resolves.
    fn active(&self, mem: &impl Mem, base: usize) -> Option<u32> {
        read_usize(mem, base + EMITTER)
            .filter(|&p| p >= 0x10000)
            .and_then(|p| read_u32(mem, p))
            .filter(|&i| i < self.count)
    }

    fn describe(&self, mem: &impl Mem, base: usize) -> String {
        let active = self.active(mem, base);
        let shown = active.unwrap_or(0) as usize;
        let [infl, min, max, slant, spread, child] =
            self.entries[shown].map(|f| f.map_or(f32::NAN, |f| f.base));
        format!(
            "rain particles: count={} active={} entry[{shown}] wind_influence={infl} \
             wind_min={min} wind_max={max} wind_slant={slant} box_spread={spread} \
             child_scale={child}",
            self.count,
            active.map_or_else(|| "none".to_owned(), |i| i.to_string()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake(RefCell<HashMap<usize, u8>>);

    impl Fake {
        fn put(&self, addr: usize, bytes: &[u8]) {
            let mut m = self.0.borrow_mut();
            for (i, b) in bytes.iter().enumerate() {
                m.insert(addr + i, *b);
            }
        }
        fn f(&self, addr: usize) -> f32 {
            read_f32(self, addr).unwrap()
        }
        fn set(&self, addr: usize, v: f32) {
            self.put(addr, &v.to_le_bytes());
        }
    }

    impl Mem for Fake {
        fn read(&self, addr: usize, out: &mut [u8]) -> bool {
            let m = self.0.borrow();
            out.iter_mut()
                .enumerate()
                .all(|(i, o)| m.get(&(addr + i)).map(|b| *o = *b).is_some())
        }
        fn store(&self, addr: usize, value: u32) -> bool {
            self.put(addr, &value.to_le_bytes());
            true
        }
    }

    const BASE: usize = 0x1000_0000;
    const ARR: usize = 0x5000_0000;
    const BASELINE: [f32; 6] = [1.0, 2.0, 20.0, 8.0, 12.0, 0.5];

    fn title(rain: f32) -> Fake {
        let m = Fake::default();
        m.put(BASE + COUNT, &2u32.to_le_bytes());
        m.put(BASE + PTR, &(ARR as u64).to_le_bytes());
        m.set(BASE + WEATHER_PARTICLE, rain);
        m.set(BASE + WEATHER_MIST, 0.4);
        m.set(BASE + PARTICLE_OVERRIDE, -1.0);
        m.set(BASE + MIST_OVERRIDE, -1.0);
        for i in 0..2 {
            for (off, v) in FIELDS.iter().zip(BASELINE) {
                m.set(ARR + i * STRIDE + off, v);
            }
        }
        m
    }

    const TUNE: Tuning = Tuning {
        enabled: true,
        density: 1.2,
        slant: 1.25,
        splash: 1.15,
        spread: 1.0,
    };

    #[test]
    fn tunes_from_snapshot_and_restores() {
        let m = title(0.5);
        let mut t = Tuner::default();
        assert!(t.update(&m, BASE, TUNE, 0.0).unwrap().contains("count=2"));
        for _ in 0..5 {
            assert!(t.update(&m, BASE, TUNE, 0.0).is_none());
        }
        assert_eq!(m.f(ARR + STRIDE + 0xf8), 10.0);
        assert_eq!(m.f(ARR + 0x224), 0.5 * 1.15);
        assert_eq!(m.f(ARR + 0x128), 12.0);
        assert!((m.f(BASE + PARTICLE_OVERRIDE) - 0.6).abs() < 1e-6);
        assert!((m.f(BASE + MIST_OVERRIDE) - 0.4 * 1.2 * 1.15).abs() < 1e-6);
        t.restore(&m, BASE);
        for (off, v) in FIELDS.iter().zip(BASELINE) {
            assert_eq!(m.f(ARR + STRIDE + off), v);
        }
        assert_eq!(m.f(BASE + PARTICLE_OVERRIDE), -1.0);
        assert_eq!(m.f(BASE + MIST_OVERRIDE), -1.0);
    }

    #[test]
    fn dry_weather_is_never_forced() {
        let m = title(0.5);
        let mut t = Tuner::default();
        t.update(&m, BASE, TUNE, 0.0);
        m.set(BASE + WEATHER_PARTICLE, 0.0);
        t.update(&m, BASE, TUNE, 1.0);
        assert_eq!(m.f(BASE + PARTICLE_OVERRIDE), -1.0);
        // Someone else's override is left alone while we hold nothing.
        m.set(BASE + PARTICLE_OVERRIDE, 0.7);
        t.update(&m, BASE, TUNE, 0.0);
        assert_eq!(m.f(BASE + PARTICLE_OVERRIDE), 0.7);
        assert_eq!(overrides(TUNE, false, 1.0, 1.0), None);
        assert_eq!(overrides(TUNE, true, 2.4, 2.4), Some((Some(2.5), 2.5)));
        let plain = Tuning {
            density: 1.0,
            splash: 1.0,
            ..TUNE
        };
        assert_eq!(overrides(plain, true, 1.0, 1.0), None);
        assert_eq!(scaled(80.0, 2.0, 100.0), 100.0);
        assert_eq!(scaled(150.0, 1.0, 100.0), 150.0);
        assert_eq!(scaled(150.0, 2.0, 100.0), 150.0);
    }

    #[test]
    fn splash_alone_scales_only_the_mist() {
        let splashy = Tuning {
            density: 1.0,
            splash: 2.0,
            ..TUNE
        };
        assert_eq!(overrides(splashy, true, 0.5, 0.4), Some((None, 0.8)));
        let m = title(0.5);
        // Someone else's particle override survives.
        m.set(BASE + PARTICLE_OVERRIDE, 0.7);
        let mut t = Tuner::default();
        t.update(&m, BASE, splashy, 0.0);
        assert_eq!(m.f(BASE + MIST_OVERRIDE), 0.8);
        t.restore(&m, BASE);
        assert_eq!(m.f(BASE + PARTICLE_OVERRIDE), 0.7);
        assert_eq!(m.f(BASE + MIST_OVERRIDE), -1.0);
    }

    #[test]
    fn disabling_restores_and_title_rewrites_become_baseline() {
        let m = title(0.5);
        let mut t = Tuner::default();
        t.update(&m, BASE, TUNE, 0.0);
        m.set(ARR + 0xf8, 4.0);
        t.update(&m, BASE, TUNE, 0.0);
        assert_eq!(m.f(ARR + 0xf8), 5.0);
        t.update(
            &m,
            BASE,
            Tuning {
                enabled: false,
                ..TUNE
            },
            0.0,
        );
        assert_eq!(m.f(ARR + 0xf8), 4.0);
        assert_eq!(m.f(ARR + 0x224), 0.5);
        assert_eq!(m.f(BASE + PARTICLE_OVERRIDE), -1.0);
    }

    #[test]
    fn one_bad_field_is_skipped_and_the_active_entry_logs_once() {
        let m = title(0.5);
        m.set(ARR + 0xe4, f32::NAN);
        let mut t = Tuner::default();
        assert!(
            t.update(&m, BASE, TUNE, 0.0)
                .unwrap()
                .contains("active=none")
        );
        assert_eq!(m.f(ARR + 0xf8), 10.0);
        m.put(BASE + EMITTER, &0x6000_0000u64.to_le_bytes());
        m.put(0x6000_0000, &1u32.to_le_bytes());
        assert!(t.update(&m, BASE, TUNE, 0.0).unwrap().contains("active=1"));
        assert!(t.update(&m, BASE, TUNE, 0.0).is_none());
    }

    #[test]
    fn bad_or_moved_arrays_are_not_written() {
        let m = title(0.5);
        let mut t = Tuner::default();
        t.update(&m, BASE, TUNE, 0.0);
        m.put(BASE + COUNT, &65u32.to_le_bytes());
        t.restore(&m, BASE);
        assert_eq!(m.f(ARR + 0xf8), 10.0);
        assert!(t.update(&m, BASE, TUNE, 0.0).is_none());
        assert!(t.update(&m, 0, TUNE, 0.0).is_none());
    }
}
