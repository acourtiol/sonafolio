//! Native materials behind the compact controls on macOS.
//!
//! The expanded companion always uses a solid canvas for meeting content.

use gpui::{Window, WindowBackgroundAppearance};
use objc2_app_kit::NSWorkspace;

pub(super) fn compact(window: &mut Window) -> bool {
    // Qualify the material on Apple silicon before enabling it in release builds.
    if !cfg!(debug_assertions) {
        return false;
    }
    let workspace = NSWorkspace::sharedWorkspace();
    if workspace.accessibilityDisplayShouldReduceTransparency()
        || workspace.accessibilityDisplayShouldIncreaseContrast()
    {
        return false;
    }

    window.set_background_appearance(WindowBackgroundAppearance::Blurred);
    true
}

pub(super) fn expand(window: &mut Window) {
    window.set_background_appearance(WindowBackgroundAppearance::Opaque);
}
