//! Recording and delivery mode shared by daemon, worker, output, and adapters.

/// How a recording/transcript should be delivered and formatted.
///
/// Replaces the parallel `is_dictate` / `is_btw` boolean flags so every
/// supported combination is explicit and policy lives in one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordingMode {
    /// Deliver to the active target pane with normal text processing.
    #[default]
    Targeted,
    /// Type directly into the focused desktop window.
    Dictate,
    /// Deliver a `/btw` agent instruction to the active target pane.
    Btw,
    /// Type a `/btw` agent instruction into the focused desktop window.
    DictateBtw,
}

impl RecordingMode {
    /// Decode the legacy wire/CLI boolean flags into a mode.
    pub const fn from_flags(is_dictate: bool, is_btw: bool) -> Self {
        match (is_dictate, is_btw) {
            (false, false) => Self::Targeted,
            (true, false) => Self::Dictate,
            (false, true) => Self::Btw,
            (true, true) => Self::DictateBtw,
        }
    }

    /// Whether delivery goes straight to the focused desktop window.
    pub const fn is_dictate(self) -> bool {
        matches!(self, Self::Dictate | Self::DictateBtw)
    }

    /// Whether the transcript is a `/btw` agent instruction.
    pub const fn is_btw(self) -> bool {
        matches!(self, Self::Btw | Self::DictateBtw)
    }

    /// Whether first-segment text should run through post-processing.
    pub const fn should_postprocess(self) -> bool {
        !self.is_btw()
    }

    /// Whether finalizing a session should press Enter.
    pub const fn should_press_enter(self) -> bool {
        // Every mode finalizes with Enter; only the destination differs.
        true
    }

    /// Prefix injected before the first committed `/btw` segment.
    pub const fn format_prefix(self) -> &'static str {
        if self.is_btw() {
            "/btw "
        } else {
            ""
        }
    }

    /// Human-readable label shown by `voicy status`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Btw | Self::DictateBtw => "Agent Mode (/btw enabled)",
            Self::Dictate => "Desktop Dictation",
            Self::Targeted => "Standard Targeted",
        }
    }

    /// Clear the `/btw` marker while preserving the delivery channel.
    pub const fn without_btw(self) -> Self {
        match self {
            Self::Btw => Self::Targeted,
            Self::DictateBtw => Self::Dictate,
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_targeted() {
        assert_eq!(RecordingMode::default(), RecordingMode::Targeted);
    }

    #[test]
    fn flags_round_trip_all_modes() {
        for mode in [
            RecordingMode::Targeted,
            RecordingMode::Dictate,
            RecordingMode::Btw,
            RecordingMode::DictateBtw,
        ] {
            assert_eq!(
                RecordingMode::from_flags(mode.is_dictate(), mode.is_btw()),
                mode
            );
        }
    }

    #[test]
    fn policy_methods_follow_mode() {
        assert!(RecordingMode::Targeted.should_postprocess());
        assert!(RecordingMode::Dictate.should_postprocess());
        assert!(!RecordingMode::Btw.should_postprocess());
        assert!(!RecordingMode::DictateBtw.should_postprocess());

        assert_eq!(RecordingMode::Btw.format_prefix(), "/btw ");
        assert_eq!(RecordingMode::DictateBtw.format_prefix(), "/btw ");
        assert_eq!(RecordingMode::Targeted.format_prefix(), "");
        assert_eq!(RecordingMode::Dictate.format_prefix(), "");

        assert_eq!(RecordingMode::Btw.without_btw(), RecordingMode::Targeted);
        assert_eq!(
            RecordingMode::DictateBtw.without_btw(),
            RecordingMode::Dictate
        );
        assert_eq!(RecordingMode::Dictate.without_btw(), RecordingMode::Dictate);

        for mode in [
            RecordingMode::Targeted,
            RecordingMode::Dictate,
            RecordingMode::Btw,
            RecordingMode::DictateBtw,
        ] {
            assert!(mode.should_press_enter());
        }
    }

    #[test]
    fn labels_match_legacy_status_labels() {
        assert_eq!(
            RecordingMode::Btw.label(),
            "Agent Mode (/btw enabled)"
        );
        assert_eq!(
            RecordingMode::DictateBtw.label(),
            "Agent Mode (/btw enabled)"
        );
        assert_eq!(RecordingMode::Dictate.label(), "Desktop Dictation");
        assert_eq!(RecordingMode::Targeted.label(), "Standard Targeted");
    }
}
