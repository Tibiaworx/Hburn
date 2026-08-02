//! Gating actions that would throw away unsaved work.
//!
//! Split out from the app because `HburnApp` cannot be built without a wgpu
//! render state, so nothing that lives on it can be tested. The rule this
//! encodes is worth testing:
//!
//! > A confirmation that cannot be answered must never leave the user stuck.
//!
//! The original version called `rfd::MessageDialog` and acted on the result
//! inline. On Linux rfd implements message dialogs by running `zenity` — there
//! is no desktop-portal fallback, because the portal has no message-dialog
//! interface. On a machine without zenity every call returned
//! `MessageDialogResult::Cancel`, which the caller could not distinguish from
//! the user declining. New, Open and Import quietly did nothing, and the close
//! request cancelled itself forever: the window could not be shut without
//! killing the process.
//!
//! Asking in-process removes the external dependency, so the question can
//! always be put and always answered.

use std::path::PathBuf;

/// Something the user asked for that first needs the unsaved work resolving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingAction {
    New,
    Open,
    Import,
    OpenDropped,
    Quit,
}

impl PendingAction {
    /// What is waiting, so the prompt says which action it is holding up.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::New => "Starting a new document",
            Self::Open => "Opening another document",
            Self::Import => "Importing artwork",
            Self::OpenDropped => "Opening a dropped file",
            Self::Quit => "Quitting",
        }
    }
}

/// What the user pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Save,
    Discard,
    Cancel,
}

/// Holds the action waiting on an answer.
#[derive(Debug, Default)]
pub struct ConfirmPrompt {
    pending: Option<PendingAction>,
    /// Path from a drag-and-drop. The drop event is gone by the time the user
    /// answers, so it has to outlive the frame it arrived on.
    dropped: Option<PathBuf>,
}

impl ConfirmPrompt {
    /// Decide whether `action` may run now.
    ///
    /// `true` means go ahead. `false` means it has been parked and the caller
    /// should show the prompt; [`Self::resolve`] hands it back when answered.
    pub fn gate(&mut self, action: PendingAction, dirty: bool) -> bool {
        if !dirty {
            return true;
        }
        self.pending = Some(action);
        false
    }

    /// The action waiting on an answer, if any.
    #[must_use]
    pub const fn pending(&self) -> Option<PendingAction> {
        self.pending
    }

    /// Park a dropped file's path alongside the pending action.
    pub fn hold_dropped(&mut self, path: PathBuf) {
        self.dropped = Some(path);
    }

    /// Take the parked path, if there is one.
    pub fn take_dropped(&mut self) -> Option<PathBuf> {
        self.dropped.take()
    }

    /// Apply the user's answer, returning the action to carry out.
    ///
    /// `save` is only called for [`Choice::Save`], and only its success lets
    /// the action through: cancelling the Save As file dialog must not then
    /// discard the work that dialog was protecting.
    pub fn resolve(
        &mut self,
        choice: Choice,
        save: impl FnOnce() -> bool,
    ) -> Option<PendingAction> {
        let action = self.pending.take()?;

        let proceed = match choice {
            Choice::Save => save(),
            Choice::Discard => true,
            Choice::Cancel => false,
        };

        if proceed {
            Some(action)
        } else {
            // Abandon the drop too, rather than leaving the path to be picked
            // up by an unrelated confirmation later.
            self.dropped = None;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_document_needs_no_confirmation() {
        let mut prompt = ConfirmPrompt::default();
        assert!(prompt.gate(PendingAction::Quit, false));
        assert_eq!(prompt.pending(), None, "nothing should be parked");
    }

    #[test]
    fn unsaved_work_parks_the_action() {
        let mut prompt = ConfirmPrompt::default();
        assert!(!prompt.gate(PendingAction::Import, true));
        assert_eq!(prompt.pending(), Some(PendingAction::Import));
    }

    #[test]
    fn discarding_releases_the_action() {
        let mut prompt = ConfirmPrompt::default();
        prompt.gate(PendingAction::New, true);
        assert_eq!(
            prompt.resolve(Choice::Discard, || panic!("must not save")),
            Some(PendingAction::New)
        );
        assert_eq!(prompt.pending(), None);
    }

    #[test]
    fn saving_releases_the_action_only_if_the_save_worked() {
        let mut prompt = ConfirmPrompt::default();
        prompt.gate(PendingAction::Open, true);
        assert_eq!(
            prompt.resolve(Choice::Save, || true),
            Some(PendingAction::Open)
        );

        // A save that failed, or a Save As the user backed out of, must keep
        // the work rather than proceed to overwrite it.
        prompt.gate(PendingAction::Open, true);
        assert_eq!(prompt.resolve(Choice::Save, || false), None);
        assert_eq!(prompt.pending(), None, "the prompt still closes");
    }

    #[test]
    fn cancelling_drops_the_action() {
        let mut prompt = ConfirmPrompt::default();
        prompt.gate(PendingAction::Quit, true);
        assert_eq!(
            prompt.resolve(Choice::Cancel, || panic!("must not save")),
            None
        );
        assert_eq!(prompt.pending(), None);
    }

    #[test]
    fn cancelling_does_not_make_the_window_unclosable() {
        // The regression this module exists for. Previously an unanswerable
        // dialog returned Cancel forever, the close request cancelled itself
        // every frame, and the only way out was killing the process. Declining
        // once must leave the next attempt free to succeed.
        let mut prompt = ConfirmPrompt::default();

        prompt.gate(PendingAction::Quit, true);
        assert_eq!(prompt.resolve(Choice::Cancel, || false), None);

        prompt.gate(PendingAction::Quit, true);
        assert_eq!(
            prompt.resolve(Choice::Discard, || false),
            Some(PendingAction::Quit),
            "a second attempt must be able to get through"
        );
    }

    #[test]
    fn answering_when_nothing_is_pending_does_nothing() {
        let mut prompt = ConfirmPrompt::default();
        assert_eq!(
            prompt.resolve(Choice::Discard, || panic!("must not save")),
            None
        );
    }

    #[test]
    fn a_dropped_path_survives_until_the_answer() {
        let mut prompt = ConfirmPrompt::default();
        prompt.hold_dropped(PathBuf::from("/tmp/art.svg"));
        prompt.gate(PendingAction::OpenDropped, true);

        assert_eq!(
            prompt.resolve(Choice::Discard, || false),
            Some(PendingAction::OpenDropped)
        );
        assert_eq!(prompt.take_dropped(), Some(PathBuf::from("/tmp/art.svg")));
    }

    #[test]
    fn cancelling_abandons_the_dropped_path() {
        let mut prompt = ConfirmPrompt::default();
        prompt.hold_dropped(PathBuf::from("/tmp/art.svg"));
        prompt.gate(PendingAction::OpenDropped, true);

        prompt.resolve(Choice::Cancel, || false);
        assert_eq!(
            prompt.take_dropped(),
            None,
            "a refused drop must not open later"
        );
    }

    #[test]
    fn every_action_says_what_it_is_waiting_on() {
        // The prompt names the held-up action; an empty string would leave the
        // user guessing which of several routes they were on.
        for action in [
            PendingAction::New,
            PendingAction::Open,
            PendingAction::Import,
            PendingAction::OpenDropped,
            PendingAction::Quit,
        ] {
            assert!(!action.describe().is_empty());
        }
    }
}
