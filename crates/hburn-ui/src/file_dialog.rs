//! Predicting whether a native file dialog can actually open.
//!
//! `rfd` opens file dialogs on Linux through the XDG desktop portal, and falls
//! back to running `zenity` when the portal refuses. If neither works it takes
//! the process down rather than returning an error — so a file dialog on a
//! machine with no portal backend and no zenity is not a failed import, it is a
//! lost session with whatever was unsaved in it.
//!
//! This checks the preconditions first and reports them, so the failure arrives
//! as a console line naming what to install instead of as a crash.
//!
//! # What this deliberately does *not* detect
//!
//! Launching through a setuid or setgid binary — `sg`, `newgrp`, `sudo` — also
//! breaks the portal. Exec'ing one clears the kernel's dumpable flag, and the
//! portal identifies its caller by reading `/proc/<pid>/root`, which then
//! returns `EPERM`. The result is `AccessDenied` on every dialog while serial
//! and everything else keeps working.
//!
//! That case is not checked here, because a process cannot reliably observe it
//! about *itself*: the restriction applies to other processes reading our
//! `/proc` entry, and from the inside both states look identical. Detecting it
//! properly needs `prctl(PR_GET_DUMPABLE)`, which is not worth a direct `libc`
//! dependency for one boolean. It is a launch-method footgun rather than a
//! runtime condition, so it is documented in the README instead.

/// Which dialog routes are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backends {
    /// `zenity` is on `PATH`, so rfd's fallback can work.
    pub zenity: bool,
    /// A desktop portal is installed or running.
    pub portal: bool,
}

/// Why a file dialog would fail, or `None` if one should work.
///
/// Pure, so the reasoning is testable without a session bus. Deliberately
/// conservative: it only reports a problem when a dialog is *certain* to fail,
/// because a false alarm would block a working machine from opening files.
#[must_use]
pub fn diagnose(backends: Backends) -> Option<String> {
    // Either route on its own is enough. rfd tries the portal first and falls
    // back to zenity, and only the case where *both* are missing ends the
    // process rather than returning.
    if backends.zenity || backends.portal {
        return None;
    }

    Some(
        "File dialogs are unavailable: no desktop portal and no zenity. \
         Install `xdg-desktop-portal` plus a backend (`-gtk` or `-kde`), or \
         `zenity`. Without one of them the file dialog cannot open."
            .to_string(),
    )
}

/// Inspect the running system.
#[must_use]
pub fn detect() -> Backends {
    Backends {
        zenity: which("zenity"),
        portal: portal_present(),
    }
}

/// Whether a file dialog should work, or why not.
///
/// # Errors
///
/// Returns a message suitable for showing to the user when a dialog is certain
/// to fail.
pub fn precheck() -> Result<(), String> {
    diagnose(detect()).map_or(Ok(()), Err)
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Whether a desktop portal is installed or running.
///
/// Checked without a D-Bus round trip: the portal is D-Bus activatable, so an
/// installed service file means it will start on demand even when no process is
/// up yet. Talking to the bus properly would mean taking on a D-Bus dependency
/// for one boolean.
fn portal_present() -> bool {
    const SERVICE_FILES: [&str; 2] = [
        "/usr/share/dbus-1/services/org.freedesktop.portal.Desktop.service",
        "/usr/local/share/dbus-1/services/org.freedesktop.portal.Desktop.service",
    ];
    if SERVICE_FILES
        .iter()
        .any(|p| std::path::Path::new(p).is_file())
    {
        return true;
    }
    // Flatpak and some distributions put it elsewhere; a running process is
    // just as good an answer.
    std::path::Path::new("/usr/libexec/xdg-desktop-portal").is_file()
        || std::path::Path::new("/usr/lib/xdg-desktop-portal").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_with_both_routes_reports_no_problem() {
        assert_eq!(
            diagnose(Backends {
                zenity: true,
                portal: true
            }),
            None
        );
    }

    #[test]
    fn either_route_alone_is_enough() {
        // rfd tries the portal and falls back to zenity, so one is sufficient.
        // Reporting a problem here would block a machine that works.
        assert_eq!(
            diagnose(Backends {
                zenity: true,
                portal: false
            }),
            None
        );
        assert_eq!(
            diagnose(Backends {
                zenity: false,
                portal: true
            }),
            None
        );
    }

    #[test]
    fn neither_route_names_what_to_install() {
        // The only case that is certain to fail, and the one that ends the
        // process instead of returning an error.
        let message = diagnose(Backends {
            zenity: false,
            portal: false,
        })
        .expect("should report a problem");
        assert!(message.contains("xdg-desktop-portal"), "got: {message}");
        assert!(message.contains("zenity"), "got: {message}");
    }

    #[test]
    fn detection_runs_without_panicking() {
        // Touches the filesystem and the environment; the point is only that it
        // answers, not that any particular answer is right on this machine.
        let _ = diagnose(detect());
    }
}
