//! Saved cut settings, per material.
//!
//! Feeds and speeds are the expensive part of owning a laser: they are found by
//! burning test grids and writing numbers on scrap, and losing them means doing
//! that again. A library keeps them.
//!
//! Deliberately stored outside the document. Settings belong to a *machine and
//! a material*, not to a drawing — the same 3mm ply preset is wanted in every
//! project, and a project shared with someone else should not silently carry
//! settings tuned for a different laser.

use crate::CutSettings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Schema version for the library file.
pub const LIBRARY_VERSION: u32 = 1;

/// One saved set of cut settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Material {
    /// What it is called in the list. Unique within a library.
    pub name: String,
    /// Stock thickness in millimetres. Zero when it does not apply, as for
    /// surface engraving.
    pub thickness_mm: f64,
    /// The machine these numbers were found on.
    ///
    /// Power is stored normalized, so it transfers arithmetically between
    /// machines — and that is exactly the trap. 40% of a 5W diode and 40% of a
    /// 60W CO2 are not the same cut, so the name is kept in order to warn.
    pub machine: String,
    /// Anything the numbers do not capture: which side up, masking, air
    /// pressure, how the edge came out.
    pub notes: String,
    pub settings: CutSettings,
}

impl Material {
    /// Capture the current settings under a name.
    #[must_use]
    pub fn new(name: impl Into<String>, machine: impl Into<String>, settings: CutSettings) -> Self {
        Self {
            name: name.into(),
            thickness_mm: 0.0,
            machine: machine.into(),
            notes: String::new(),
            settings,
        }
    }

    /// A one-line summary for the list.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{} · {:.0} mm/min · {:.0}%{}",
            self.settings.mode.label(),
            self.settings.speed,
            self.settings.max_power * 100.0,
            if self.settings.passes > 1 {
                format!(" · {}×", self.settings.passes)
            } else {
                String::new()
            }
        )
    }
}

/// Every saved material, in one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialLibrary {
    pub version: u32,
    materials: Vec<Material>,
}

impl Default for MaterialLibrary {
    fn default() -> Self {
        Self {
            version: LIBRARY_VERSION,
            materials: Vec::new(),
        }
    }
}

impl MaterialLibrary {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.materials.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.materials.len()
    }

    /// Materials in display order.
    pub fn iter(&self) -> impl Iterator<Item = &Material> {
        self.materials.iter()
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Material> {
        self.materials.iter().find(|m| m.name == name)
    }

    /// Add or replace by name, keeping the list sorted.
    ///
    /// Replacing rather than appending: saving over a preset is the normal way
    /// to refine one, and a list with three entries called "3mm ply" is worse
    /// than useless because there is no way to tell which is current.
    pub fn insert(&mut self, material: Material) {
        if let Some(existing) = self.materials.iter_mut().find(|m| m.name == material.name) {
            *existing = material;
        } else {
            self.materials.push(material);
        }
        self.materials
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }

    /// Remove by name. Returns whether anything was removed.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.materials.len();
        self.materials.retain(|m| m.name != name);
        self.materials.len() != before
    }

    /// Read a library, treating a missing file as an empty one.
    ///
    /// A first run has no library, and that is not an error worth showing.
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(path: &Path) -> Result<Self, crate::DocError> {
        let json = match std::fs::read_to_string(path) {
            Ok(json) => json,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(e) => return Err(crate::DocError::Io(e)),
        };
        let library: Self = serde_json::from_str(&json).map_err(crate::DocError::Deserialize)?;
        if library.version > LIBRARY_VERSION {
            return Err(crate::DocError::UnsupportedVersion {
                found: library.version,
                supported: LIBRARY_VERSION,
            });
        }
        Ok(library)
    }

    /// Write the library, creating the directory if needed.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created or the file cannot
    /// be written.
    pub fn save(&self, path: &Path) -> Result<(), crate::DocError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(crate::DocError::Io)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(crate::DocError::Serialize)?;
        std::fs::write(path, json).map_err(crate::DocError::Io)
    }
}

/// Where the library lives, per platform.
///
/// Resolved from the environment rather than hard-coded so that a roaming
/// Windows profile or an XDG override lands in the right place.
#[must_use]
pub fn default_library_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|h| h.join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|h| h.join(".config"))
            })
    }?;
    Some(base.join("Hburn").join("materials.json"))
}

/// Whether applying `material` to a job on `machine` deserves a warning.
///
/// An empty machine name on either side is not a mismatch: presets that predate
/// the field, or a profile left at its default, should not nag.
#[must_use]
pub fn machine_differs(material: &Material, machine: &str) -> bool {
    !material.machine.is_empty() && !machine.is_empty() && material.machine != machine
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LayerMode;

    fn settings(speed: f64) -> CutSettings {
        CutSettings {
            speed,
            ..Default::default()
        }
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join("hburn-material-tests");
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn saving_over_a_name_replaces_it() {
        // Refining a preset is the normal way to use one. Three entries called
        // "3mm ply" would be worse than useless: nothing says which is current.
        let mut library = MaterialLibrary::new();
        library.insert(Material::new("3mm ply", "Diode", settings(600.0)));
        library.insert(Material::new("3mm ply", "Diode", settings(450.0)));

        assert_eq!(library.len(), 1);
        assert!((library.get("3mm ply").expect("present").settings.speed - 450.0).abs() < 1e-9);
    }

    #[test]
    fn the_list_stays_sorted_regardless_of_insertion_order() {
        let mut library = MaterialLibrary::new();
        for name in ["Slate", "acrylic 3mm", "Birch ply"] {
            library.insert(Material::new(name, "Diode", settings(600.0)));
        }
        let names: Vec<&str> = library.iter().map(|m| m.name.as_str()).collect();
        // Case-insensitive, or lowercase entries sort into a separate block and
        // the list reads as though it is not sorted at all.
        assert_eq!(names, ["acrylic 3mm", "Birch ply", "Slate"]);
    }

    #[test]
    fn removing_reports_whether_it_did_anything() {
        let mut library = MaterialLibrary::new();
        library.insert(Material::new("Card", "Diode", settings(600.0)));

        assert!(library.remove("Card"));
        assert!(!library.remove("Card"), "removed the same entry twice");
        assert!(library.is_empty());
    }

    #[test]
    fn a_missing_library_is_empty_not_an_error() {
        // Every first run hits this path; it is not a failure worth reporting.
        let path = temp_dir().join("definitely-not-here.json");
        std::fs::remove_file(&path).ok();
        assert!(MaterialLibrary::load(&path).expect("no error").is_empty());
    }

    #[test]
    fn a_library_round_trips_with_its_settings() {
        let path = temp_dir().join("roundtrip.json");
        let mut library = MaterialLibrary::new();
        let mut material = Material::new("6mm acrylic", "K40", settings(180.0));
        material.thickness_mm = 6.0;
        material.notes = "Masked both sides, air on".to_string();
        material.settings.mode = LayerMode::Fill;
        material.settings.passes = 3;
        library.insert(material);

        library.save(&path).expect("save");
        let back = MaterialLibrary::load(&path).expect("load");

        assert_eq!(library, back);
        let m = back.get("6mm acrylic").expect("present");
        assert_eq!(m.settings.passes, 3);
        assert_eq!(m.settings.mode, LayerMode::Fill);
        assert_eq!(m.notes, "Masked both sides, air on");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_newer_library_is_refused_rather_than_half_read() {
        // Loading unknown fields as defaults would silently produce a preset
        // that is not the one that was saved — and this one drives a laser.
        let path = temp_dir().join("from-the-future.json");
        std::fs::write(
            &path,
            format!(r#"{{"version": {}, "materials": []}}"#, LIBRARY_VERSION + 1),
        )
        .expect("write");

        assert!(MaterialLibrary::load(&path).is_err());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn saving_creates_the_directory() {
        // First run: the config directory does not exist yet, and failing to
        // save the first preset someone bothered to make would be miserable.
        let path = temp_dir()
            .join("nested")
            .join("deeper")
            .join("materials.json");
        std::fs::remove_dir_all(temp_dir().join("nested")).ok();

        MaterialLibrary::new().save(&path).expect("save");
        assert!(path.exists());
        std::fs::remove_dir_all(temp_dir().join("nested")).ok();
    }

    #[test]
    fn a_different_machine_is_flagged() {
        // Power is normalized, so it transfers arithmetically — which is the
        // trap. 40% of a 5W diode is not 40% of a 60W CO2.
        let material = Material::new("3mm ply", "5W diode", settings(600.0));
        assert!(machine_differs(&material, "60W CO2"));
        assert!(!machine_differs(&material, "5W diode"));
    }

    #[test]
    fn an_unnamed_machine_does_not_nag() {
        // Presets predating the field, or a profile left at its default.
        let anonymous = Material::new("3mm ply", "", settings(600.0));
        assert!(!machine_differs(&anonymous, "60W CO2"));

        let named = Material::new("3mm ply", "5W diode", settings(600.0));
        assert!(!machine_differs(&named, ""));
    }

    #[test]
    fn the_default_path_is_under_a_named_folder() {
        // Writing "materials.json" straight into %APPDATA% would be rude.
        let path = default_library_path().expect("a config location");
        assert!(path.ends_with("Hburn/materials.json") || path.ends_with(r"Hburn\materials.json"));
    }

    #[test]
    fn the_summary_says_what_matters_at_a_glance() {
        let mut material = Material::new("3mm ply", "Diode", settings(600.0));
        material.settings.max_power = 0.85;
        material.settings.passes = 2;

        let summary = material.summary();
        assert!(summary.contains("600"), "{summary}");
        assert!(summary.contains("85"), "{summary}");
        assert!(summary.contains('2'), "no pass count: {summary}");
    }
}
