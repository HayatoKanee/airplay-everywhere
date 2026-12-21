//! Speaker level shared between control connections and the audio callback.
//! Only the monitor writes the last requested level to disk.
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(airplay_timed)]
use std::{cell::Cell, fs, io, path::PathBuf};

const MUTE_DB: f32 = -144.0;
#[cfg(airplay_timed)]
const FIRST_USE_DB: f32 = -18.0;

#[derive(Default)]
pub struct Volume(AtomicU32);

impl Volume {
    pub fn set(&self, db: f32) {
        let db = if db.is_finite() {
            db.clamp(MUTE_DB, 0.)
        } else {
            MUTE_DB
        };
        self.0.store(db.to_bits(), Ordering::Relaxed);
    }

    pub fn db(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn gain(&self) -> f32 {
        let db = self.db();
        if db <= MUTE_DB {
            0.
        } else if db == 0. {
            1.
        } else {
            10.0f32.powf(db / 20.)
        }
    }
}

#[cfg(airplay_timed)]
pub struct SavedVolume {
    path: PathBuf,
    saved: Cell<f32>,
}

#[cfg(airplay_timed)]
impl SavedVolume {
    pub fn load(path: PathBuf, volume: &Volume) -> Self {
        let db = fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| (MUTE_DB..=0.).contains(v))
            .unwrap_or(FIRST_USE_DB);
        volume.set(db);
        Self {
            path,
            saved: Cell::new(db),
        }
    }

    pub fn save(&self, volume: &Volume) -> io::Result<()> {
        let db = volume.db();
        if self.saved.get() == db {
            return Ok(());
        }
        let tmp = self.path.with_extension("new");
        fs::write(&tmp, format!("{db}\n"))?;
        fs::rename(tmp, &self.path)?;
        self.saved.set(db);
        Ok(())
    }
}

#[test]
#[cfg(airplay_timed)]
fn restore_quiet_level_and_mute_without_resetting_on_reconnect() {
    let d = std::env::temp_dir().join(format!("airplay-volume-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&d).unwrap();
    let p = d.join("volume-db");
    let v = Volume::default();
    let f = SavedVolume::load(p.clone(), &v);
    assert_eq!(v.db(), FIRST_USE_DB);
    f.save(&v).unwrap();
    assert!(!p.exists());
    for level in [-21.5, 0., MUTE_DB] {
        v.set(level);
        f.save(&v).unwrap();
        let next = Volume::default();
        SavedVolume::load(p.clone(), &next);
        assert_eq!(next.db(), level);
        assert_eq!(next.gain(), v.gain());
    }
    assert_eq!(v.gain(), 0.);
    fs::write(&p, "NaN").unwrap();
    SavedVolume::load(p.clone(), &v);
    assert_eq!(v.db(), FIRST_USE_DB);
    fs::remove_file(p).unwrap();
    fs::remove_dir(d).unwrap();
}
