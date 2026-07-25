//! Which file the document belongs to, and whether it has been saved.
//!
//! Everything here is pure: no dialogs, no filesystem beyond a read and a
//! write. The parts that are easy to get wrong — appending the extension,
//! deciding when a discard needs confirming, what the title bar says — are
//! testable, and the parts that need a native dialog live in the app shell.

use hburn_doc::Document;
use std::path::{Path, PathBuf};

/// File extension for a saved project.
pub const EXTENSION: &str = "hburn";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not a valid Hburn project: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: hburn_doc::DocError,
    },
    #[error("could not serialize the document: {0}")]
    Serialize(#[source] hburn_doc::DocError),
}

/// The document's identity on disk.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Project {
    path: Option<PathBuf>,
    dirty: bool,
}

impl Project {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether there is work that saving would preserve.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Record that the document changed.
    pub const fn touch(&mut self) {
        self.dirty = true;
    }

    /// An empty, never-saved document.
    ///
    /// Not dirty: there is nothing in it to lose, so File ▸ New ▸ New should not
    /// start nagging.
    pub fn reset(&mut self) {
        self.path = None;
        self.dirty = false;
    }

    /// A document that came from somewhere other than a project file — an
    /// import — so it has unsaved work but no home to save it to.
    pub fn imported(&mut self) {
        self.path = None;
        self.dirty = true;
    }

    pub fn mark_saved(&mut self, path: PathBuf) {
        self.path = Some(path);
        self.dirty = false;
    }

    pub fn mark_opened(&mut self, path: PathBuf) {
        self.mark_saved(path);
    }

    /// Whether replacing the document now would lose work.
    #[must_use]
    pub const fn needs_confirmation(&self) -> bool {
        self.dirty
    }

    /// What the window title should read.
    ///
    /// The leading asterisk is the convention for unsaved changes, and it is the
    /// only indication a user gets that closing now would cost them something.
    #[must_use]
    pub fn title(&self) -> String {
        let name = self.path.as_ref().map_or_else(
            || "Untitled".to_string(),
            |p| {
                p.file_name()
                    .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
            },
        );
        let marker = if self.dirty { "*" } else { "" };
        format!("{marker}{name} — Hburn")
    }
}

/// Whether this path names a project rather than artwork to import.
///
/// Decides what double-clicking a file does, so it has to be case-insensitive:
/// Windows hands back whatever case is on disk, and `.HBURN` is still ours.
#[must_use]
pub fn is_project_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// Force the project extension onto a path.
///
/// Native save dialogs are inconsistent about appending the filter's extension:
/// type "lamp" on Windows and you get `lamp`, with nothing to associate it back
/// to Hburn. Replacing rather than appending, so "lamp.hburn" does not become
/// "lamp.hburn.hburn".
#[must_use]
pub fn with_extension(path: &Path) -> PathBuf {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
    {
        path.to_path_buf()
    } else {
        // `set_extension` would eat a trailing component that only looks like an
        // extension — "v1.2" becomes "v1.hburn" — so append when the existing
        // suffix is not one we recognise as a file type we wrote.
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".");
        name.push(EXTENSION);
        path.with_file_name(name)
    }
}

/// Write the document as a project file.
///
/// # Errors
///
/// Returns an error if the document cannot be serialized or the file cannot be
/// written.
pub fn save(doc: &Document, path: &Path) -> Result<(), Error> {
    let json = doc.to_json().map_err(Error::Serialize)?;
    std::fs::write(path, json).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Read a project file.
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not valid JSON, or was
/// written by a newer build than this one understands.
pub fn open(path: &Path) -> Result<Document, Error> {
    let json = std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.to_path_buf(),
        source,
    })?;
    Document::from_json(&json).map_err(|source| Error::Parse {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hburn_doc::Shape;
    use hburn_geom::{Rect, Shape as _};

    fn doc_with_a_square() -> Document {
        let mut doc = Document::new();
        doc.add(Shape::path(Rect::new(1.0, 2.0, 11.0, 12.0).to_path(0.01)));
        doc
    }

    #[test]
    fn a_new_project_is_untitled_and_clean() {
        let p = Project::new();
        assert!(!p.is_dirty());
        assert!(p.path().is_none());
        assert_eq!(p.title(), "Untitled — Hburn");
    }

    #[test]
    fn editing_marks_the_title() {
        let mut p = Project::new();
        p.touch();
        assert!(p.title().starts_with('*'), "{}", p.title());
        assert!(p.needs_confirmation());
    }

    #[test]
    fn saving_clears_the_marker_and_names_the_window() {
        let mut p = Project::new();
        p.touch();
        // Built with `join` rather than a literal: a hard-coded `C:\work\...`
        // has no directory separator on Linux, so `file_name` hands back the
        // whole string and the test fails everywhere but Windows.
        p.mark_saved(PathBuf::from("work").join("lamp.hburn"));

        assert!(!p.is_dirty());
        assert_eq!(p.title(), "lamp.hburn — Hburn");
        assert!(!p.needs_confirmation(), "asked to confirm a saved document");
    }

    #[test]
    fn an_import_has_unsaved_work_but_no_home() {
        // Importing an SVG produces a document worth saving, but the SVG is not
        // where it should be saved to — Save must ask for a name.
        let mut p = Project::new();
        p.mark_saved(PathBuf::from("old.hburn"));
        p.imported();

        assert!(p.path().is_none(), "Save would overwrite the previous file");
        assert!(p.is_dirty());
    }

    #[test]
    fn a_new_document_does_not_ask_to_be_saved() {
        let mut p = Project::new();
        p.touch();
        p.reset();
        assert!(!p.needs_confirmation());
    }

    #[test]
    fn the_extension_is_added_when_missing() {
        assert_eq!(
            with_extension(Path::new("lamp")),
            PathBuf::from("lamp.hburn")
        );
    }

    #[test]
    fn the_extension_is_not_doubled() {
        assert_eq!(
            with_extension(Path::new("lamp.hburn")),
            PathBuf::from("lamp.hburn")
        );
        // Dialogs and shells disagree about case; either way it is already ours.
        assert_eq!(
            with_extension(Path::new("lamp.HBURN")),
            PathBuf::from("lamp.HBURN")
        );
    }

    #[test]
    fn a_dot_in_the_name_is_not_mistaken_for_an_extension() {
        // `set_extension` would turn this into "lamp-v1.hburn", silently losing
        // the version the user typed.
        assert_eq!(
            with_extension(Path::new("lamp-v1.2")),
            PathBuf::from("lamp-v1.2.hburn")
        );
    }

    #[test]
    fn a_saved_document_reads_back_identical() {
        let dir = std::env::temp_dir().join("hburn-project-roundtrip");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("roundtrip.hburn");

        let doc = doc_with_a_square();
        save(&doc, &path).expect("save");
        let back = open(&path).expect("open");

        assert_eq!(doc, back);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn opening_something_that_is_not_a_project_reports_the_path() {
        // The error is what the user sees, so it has to say which file.
        let dir = std::env::temp_dir().join("hburn-project-roundtrip");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("not-a-project.hburn");
        std::fs::write(&path, "this is not JSON").expect("write");

        let err = open(&path).expect_err("should refuse");
        assert!(
            err.to_string().contains("not-a-project.hburn"),
            "unhelpful error: {err}"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn project_files_are_opened_and_everything_else_imported() {
        assert!(is_project_path(Path::new("lamp.hburn")));
        // Windows reports whatever case is on disk.
        assert!(is_project_path(Path::new("lamp.HBurn")));

        // Artwork, which must go through the importer instead.
        assert!(!is_project_path(Path::new("lamp.svg")));
        assert!(!is_project_path(Path::new("photo.jpg")));
        // No extension at all: not a project, so the importer gets to refuse it
        // with a message about the file rather than a schema error.
        assert!(!is_project_path(Path::new("lamp")));
        // Not a match merely for containing the word.
        assert!(!is_project_path(Path::new("hburn")));
        assert!(!is_project_path(Path::new("notes.hburn.txt")));
    }

    #[test]
    fn opening_a_missing_file_is_an_error_not_a_panic() {
        let err = open(Path::new("no-such-directory/no-such-file.hburn"));
        assert!(err.is_err());
    }
}
