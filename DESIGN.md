# Sonafolio desktop and meeting companion

Someone typing during a call should be able to glance at the window, confirm capture and return to writing. Someone reviewing a decision should be able to check its source without losing their place.

## Surfaces and type

The shared palette lives in `browser/chrome/companion-ui.json`. Desktop reads it into `appearance::Palette` through `colors(cx)`. Chrome exposes the same keys as CSS custom properties. Keep appearance set to System by default and respect explicit overrides.

| Role | Warm Paper | Warm Slate |
| --- | --- | --- |
| Canvas | #FAF9F6 | #161615 |
| Sidebar | #F3F1EC | #1E1E1C |
| Ink | #1C1B18 | #ECEAE4 |
| Metadata | #69665E | #A6A299 |
| Hairline | #E6E3DC | #34332F |
| Action | #9C432E | #F5A27F |
| Live capture | #D94E41 | #FF8175 |

Use the folded-paper mark and bundled Instrument Serif for the wordmark and 27px page titles. Set controls and prose in Instrument Sans. Aim for 15px text on 24px lines, semibold section labels and 12–14px metadata. Keep navigation quiet, group related actions and separate sections with spacing or a single hairline. Avoid nested decorative panels, gradients, glow and decorative AI badges.

## Desktop controls

Use GPUI Base buttons, switches, selects, radio groups and popovers. Standard actions and select triggers have a 36px minimum height. Compact actions use 30px. Center controls in their parent row, allow translated labels to wrap, and use at least 44px for preference navigation rows. Place the current value and a chevron on the trailing edge.

Use 19–20px semibold section headings, 16px semibold group headings and 14px medium controls. Keep the 13px time and provider below the meeting title. Give each overlapping call its own recording target. Use a labeled overflow menu for less common actions. Keep privacy and retention consequences visible. Offer supplemental help on hover and through keyboard-accessible controls.

## Layout

- On wide windows use a 232px rail. At 1,010px and above, a 320px optional live transcript can sit beside the notepad. Below that, stack the transcript and editor, condense the rail and use a single review pane. Below 660px move navigation to the top.
- Keep the native window controls. Reserve space below the editor for transport controls so they cannot cover the caret. Show the real input level and an explicit capture state. Retain pause and stop during recording.
- Use one private editor across desktop and companions. Preserve text selection and recovery when switching views. Human notes and generated drafts stay separate. Mark draft text with a left rule. Link a source only when its timestamp resolves uniquely in the active transcript.
- In the Chrome panel, keep the selected tab labeled and retain accessible names for icon controls. Do not announce a repeated poll result or elapsed-time tick.

## From setup to shared minutes

- Make recording setup reachable during the device scan. Keep explicit Start separate from opening setup. A model recommendation is provisional until the settings write succeeds.
- Describe local preferences by scope. Keep identity independent of voice enrollment. Distinguish all-meeting vocabulary, a recurring series template and a one-use outline change.
- Show a compatible recap beside the notes. Preserve the chosen draft while a new one arrives. Expand evidence at the claim and let people return from the transcript. A source link locates speech and makes no judgment about its interpretation.
- Keep the transcript summary, reviewed recap lines, private notes and quotes independently selectable. The outgoing preview governs the handoff. Require an explicit action before including private text or replacing the clipboard to prepare a long email.
- In Chrome, keep note recovery available independently of capture health. Closing the panel leaves capture running. Reconnection must preserve the chosen mode.

The [teardown review](design/teardown-review.md) records the original findings and suggested usability exercises.

## Review checklist

Exercise empty, live, paused, saving, interrupted and offline states. Check English and French, keyboard focus, both palettes, system reduced motion, narrow windows and long meeting titles. Require at least 4.5:1 for normal text and use an explicit label alongside color for recording or errors. Use synthetic data for screenshots.

Design references include [Granola’s meeting flow](https://aiuxplayground.com/teardowns/granola/meeting-notes), [Collect UI](https://collectui.com/), [Impeccable](https://github.com/pbakaus/impeccable) and [GPUI Skills](https://github.com/cnwzhu/gpui-skills).
