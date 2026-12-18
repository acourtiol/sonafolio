//! English and French accessibility action labels used by the macOS mute reminder.
use super::MeetingMicrophoneState;

pub(super) fn microphone_action_state(
    label: &str,
    mic_context: bool,
) -> Option<MeetingMicrophoneState> {
    let normalized = normalize_label(label);
    // Keep exact action matching when Teams or Zoom appends its shortcut.
    let label = [
        " (⌘⇧m)",
        " (⇧⌘m)",
        " (⌘⇧a)",
        " (⇧⌘a)",
        " (command+shift+m)",
        " (command+shift+a)",
    ]
    .iter()
    .find_map(|suffix| normalized.strip_suffix(suffix))
    .unwrap_or(&normalized);
    let live_actions = [
        "mute",
        "mute mic",
        "mute microphone",
        "mute audio",
        "mute me",
        "mute my audio",
        "mute my mic",
        "mute my microphone",
        "mute microphone me",
        "couper le micro",
        "couper mon micro",
        "couper mon microphone",
        "couper le son de mon micro",
        "couper le son de mon microphone",
        "désactiver le micro",
        "désactiver mon micro",
        "désactiver mon microphone",
        "désactiver le son de mon micro",
        "désactiver le son de mon microphone",
    ];
    let muted_actions = [
        "unmute",
        "unmute mic",
        "unmute microphone",
        "unmute audio",
        "unmute me",
        "unmute my audio",
        "unmute my mic",
        "unmute my microphone",
        "unmute microphone me",
        "activer le micro",
        "activer mon micro",
        "activer mon microphone",
        "activer le son de mon micro",
        "activer le son de mon microphone",
        "réactiver le micro",
        "réactiver mon micro",
        "réactiver mon microphone",
        "rétablir le son de mon micro",
        "rétablir le son de mon microphone",
    ];
    if !(mic_context || explicit_self_target(label) || contains_mic_context(label)) {
        return None;
    }
    if live_actions.contains(&label) {
        Some(MeetingMicrophoneState::Live)
    } else if muted_actions.contains(&label) {
        Some(MeetingMicrophoneState::Muted)
    } else {
        None
    }
}

fn explicit_self_target(label: &str) -> bool {
    label.contains(" my ")
        || label.starts_with("mute me")
        || label.starts_with("unmute me")
        || label.contains(" mon ")
}

pub(super) fn contains_mic_context(label: &str) -> bool {
    let label = normalize_label(label);
    label.contains("microphone")
        || label
            .split(|character: char| !character.is_alphanumeric())
            .any(|token| matches!(token, "mic" | "micro" | "audio"))
}

pub(super) fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_action_labels_map_to_the_action_not_a_state_label() {
        assert_eq!(
            microphone_action_state("Mute my audio", false),
            Some(MeetingMicrophoneState::Live)
        );
        assert_eq!(
            microphone_action_state("Unmute microphone", false),
            Some(MeetingMicrophoneState::Muted)
        );
        assert_eq!(
            microphone_action_state("Désactiver le micro", false),
            Some(MeetingMicrophoneState::Live)
        );
        assert_eq!(
            microphone_action_state("Réactiver mon micro", false),
            Some(MeetingMicrophoneState::Muted)
        );
        assert_eq!(
            microphone_action_state("Unmute (⇧⌘A)", true),
            Some(MeetingMicrophoneState::Muted)
        );
        assert_eq!(
            microphone_action_state("Mute microphone (⌘⇧M)", true),
            Some(MeetingMicrophoneState::Live)
        );
        assert_eq!(microphone_action_state("Unmute (Jane)", true), None);
        assert_eq!(microphone_action_state("Muted", true), None);
        assert_eq!(microphone_action_state("Microphone is off", true), None);
        assert_eq!(microphone_action_state("Mute", false), None);
        assert_eq!(
            microphone_action_state("Mute", true),
            Some(MeetingMicrophoneState::Live)
        );
    }
}
