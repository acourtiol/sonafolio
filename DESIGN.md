# Sonafolio desktop and meeting companion

Keep the recording state visible while someone writes. When they review a decision, give them a route to the source and back to the same draft.

## Surfaces and type

The shared palette lives in `browser/chrome/companion-ui.json`. Desktop reads it through `colors(cx)`. Chrome exposes the keys as CSS custom properties. Keep appearance set to System by default and respect explicit overrides.

| Role | Light | Dark |
| --- | --- | --- |
| Canvas | #FFFFFF | #17191C |
| Sidebar | #F4F6F8 | #202327 |
| Ink | #20252B | #F1F3F5 |
| Metadata | #56606B | #ADB6C0 |
| Hairline | #DCE1E6 | #373C43 |
| Action | #9C432E | #F5A27F |
| Live capture | #D94E41 | #FF8175 |

Use the folded-paper mark and Instrument Sans throughout the app. Desktop roles live in `crates/desktop/src/typography.rs`. Page titles are 24px semibold. Body text is 15px on 22px lines, with 24px lines in the notes editor. Use 12–14px for metadata. Group related controls. Separate sections with spacing or a single hairline. Leave out nested panels, gradients, glow and AI badges that convey no state.

## Desktop controls

Use GPUI Base buttons, switches, selects, radio groups and popovers. Standard actions and select triggers have a 36px minimum height. Compact actions use 30px. Center controls in their parent row, allow translated labels to wrap, and use at least 44px for preference navigation rows. Align the current value at the trailing edge. Separate metadata with space. Reserve directional icons for controls such as playback and expanding a list.

Use 19px semibold for the wordmark and section headings, 16px semibold for group headings and 14px medium for controls. Help buttons and explanations use 14px regular even inside headings. Preserve formatting chosen by the author in notes. Keep the 13px time and provider below the meeting title. Give each overlapping call its own recording target. Use a labeled overflow menu for less common actions. Keep privacy and retention consequences visible. Offer supplemental help on hover and through keyboard-accessible controls.

## Layout

- On wide windows use a 232px rail. At 1,010px and above, a 320px optional live transcript can sit beside the notepad. Below that, stack the transcript and editor, condense the rail and use a single review pane. Below 660px move navigation to the top.
- Keep the native window controls. Use the system menu bar on macOS, a native popup from the top-left three-dot button on Windows and a keyboard-accessible menu bar on Linux. Reserve space below the editor for transport controls so they cannot cover the caret. Show the real input level and an explicit capture state. Retain pause and stop during recording.
- Use one private editor across desktop and companions. Preserve text selection and recovery when switching views. Human notes and generated drafts stay separate. Mark draft text with a left rule. Link a source only when its timestamp resolves uniquely in the active transcript.
- In the Chrome panel, keep the selected tab labeled and retain accessible names for icon controls. Do not announce a repeated poll result or elapsed-time tick.

## From setup to shared minutes

- Make recording setup reachable during the device scan. Keep explicit Start separate from opening setup. Save setup preferences before queueing approved downloads.
- Describe local preferences by scope. Keep identity independent of voice enrollment. Distinguish all-meeting vocabulary, a recurring series template and a one-use outline change.
- Show a compatible recap beside the notes. Preserve the chosen draft while a new one arrives. Expand evidence at the claim and let people return from the transcript. Link a claim to the passage that supports it so the reader can check the interpretation.
- Keep the transcript summary, reviewed recap lines, private notes and quotes independently selectable. Show the exact outgoing copy in the preview. Require an explicit action before including private text or replacing the clipboard to prepare a long email.
- In Chrome, keep note recovery available independently of capture health. Closing the panel leaves capture running. Reconnection must preserve the chosen mode.

## Review checklist

Exercise empty, live, paused, saving, interrupted and offline states. Check English and French, keyboard focus, both palettes, system reduced motion, narrow windows and long meeting titles. Require at least 4.5:1 for normal text and use an explicit label alongside color for recording or errors. Use synthetic data for screenshots.
