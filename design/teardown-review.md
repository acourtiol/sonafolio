# Sonafolio UX review · From the first call to shared minutes

> **Implementation update** · The walkthrough below records the starting point. The desktop and Chrome changes now include setup recovery, scoped settings, recurring templates, draft selection, source previews, reviewed recap lines and note recovery. The optional sample meeting was excluded. The [user guide](../docs/user-guide.md) describes the current controls. The moderated walkthrough remains a proposed study.

**Recommendation.** Make the distinction between *what I wrote*, *what Sonafolio inferred* and *what I am about to share* visible throughout the meeting. Start with the handoff to minutes. It has the highest cost of misunderstanding and can be improved with existing data.

This is a walkthrough of the [AI UX Playground collection](https://www.aiuxplayground.com/teardowns) and Sonafolio’s implementation. The 17 linked teardowns describe interface choices. They give us hypotheses to test, not measured effects on Sonafolio users. The current behavior below comes from code inspection. Proposed labels and examples are illustrative. No live meetings or participant studies were conducted.

## One meeting that exposes the gaps

Camille joins a weekly project sync with two minutes to spare. The model download has barely started. She writes “Thursday? Check cost privately.” At 12:08 someone suggests Thursday. At 18:42 the group agrees to a Friday pilot. Camille tries the Project sync template after the automatic draft appears, then prepares a message to the team.

| Moment | What Camille needs to know | Where the current design can mislead |
| --- | --- | --- |
| First launch | Can I capture this call while setup is incomplete? | The route to recording setup lives under Advanced options. |
| During the call | Is the other side audible? Are my words saved? | A working microphone, a connected tab and a saved note are three different facts. |
| After Stop | Which draft am I looking at? | The overview filters for automatic drafts. The revision picker also contains drafts Camille requested. |
| Next week | Why does this recap look familiar? | The default template can reuse headings from a previous meeting in the series. |
| Before sharing | Will they see Friday, Thursday, or my private cost question? | Minutes can start from the transcript summary even when Camille was reading a private recap. |

**Design test.** At each transition, Camille should be able to predict the next screen and the data it will contain. A calm interface still needs explicit answers to those questions.

## 1 · First run under time pressure

[Granola](https://www.aiuxplayground.com/teardowns/granola/meeting-notes) makes the notepad the place where value becomes apparent. Its reliance on a real meeting creates a difficult first-run problem. The teardown explicitly bases its onboarding account on documentation. [Lovable](https://www.aiuxplayground.com/teardowns/lovable/onboarding) shows the benefit of previewing a choice and the cost of making people complete segmentation steps. [Manus](https://www.aiuxplayground.com/teardowns/manus/onboarding) lets people skip role selection. [Notion](https://www.aiuxplayground.com/teardowns/notion/onboarding) puts editable starting points inside the work itself.

**Apply this to the first decision.** A person minutes from a call and a person setting up a laptop need different routes. Asking their profession tells us little about which route they need.

[Device setup](../crates/desktop/src/onboarding.rs#L85) already estimates downloads, recommends compatible hardware, exposes language and refinement, and offers deferral. [The alternative route](../crates/desktop/src/onboarding.rs#L122) is buried. Its callback opens recording setup, so “Record audio now” also overstates what a click does.

Proposed first screen when a download is required

> **Get ready for your first meeting**<br>
> Check that everyone agrees to recording before you start.<br>
> Spoken language · French &nbsp; Change<br>
> **Set up on this device** · {download size}<br>
> Local transcription and recaps need these downloads.<br>
> **Open recording setup**<br>
> Choose your audio source and review what will be saved before you start.<br>
> Set up later &nbsp; · &nbsp; Advanced options

- Keep the size and device warning near the download action. While checking, show “Checking this device…” and keep the independent recording route reachable. When ready, lead with recording setup. Never present an unknown estimate as zero.
- Before Start, show the selected source, retention policy and actual transcription availability. If later transcription requires retained audio, explain the dependency **before** the user chooses. Never silently lengthen retention or promise that missing speech can be recovered.
- Offer calendar access when the user opens Upcoming. Offer a name when they first label themselves. Keep both reachable in Settings. A denied connection must leave manual recording available.
- For people exploring without a meeting, test an optional **Explore a sample meeting** link. Use a bundled, clearly labeled fictional transcript with the Thursday/Friday correction. Let them follow a timestamp and preview minutes without a model, account, permission or real recording. Keep it out of search, recent meetings, series history and sharing. Build this only if first-run observation shows an unmet need.

### Two reliability issues that affect trust

[Progress and resume](../crates/desktop/src/onboarding/journey.rs#L17) serialize language, priority and audio, but omit refinement. [Reopening setup](../crates/desktop/src/onboarding/journey.rs#L56) does read the live refinement choice. That creates different restoration paths. Persist the choice, handle older preferences with an explicit fallback, and recompute the download estimate after resume. Test both values across quit and relaunch.

[Accepting setup](../crates/desktop/src/onboarding.rs#L449) applies choices before saving. Its error branch restores name, notice and refinement but has no corresponding restoration for model preferences or meeting audio. Test a failed write with changed defaults. Preserve the editable draft for retry and restore the whole prior runtime configuration. No recording should start on error.

## 2 · Personalization people can explain

[Perplexity](https://www.aiuxplayground.com/teardowns/perplexity/personalization) pairs presets with descriptions of their effects and moves specialized details into their own flows. [Claude](https://www.aiuxplayground.com/teardowns/claude/personalization) separates explicit profile information from learned context, including an enabled-but-empty state and distinct pause and reset choices. [ChatGPT](https://www.aiuxplayground.com/teardowns/chatgpt/personalization) gives people an inventory of remembered items and a way to inspect changes. Sonafolio can borrow the inventory and the verbs without introducing a general memory system.

**Start with a linked index in Settings.** Keep one editor for each existing preference. A small “What affects my meetings?” section can link directly to the correct section, expand the relevant disclosure and focus its heading. Returning should restore the previous position. Respect the [unsaved vocabulary guard](../crates/desktop/src/settings.rs#L106).

| Question | Existing owner | Proposed answer or control |
| --- | --- | --- |
| What name is mine? | General and setup | Show the local display name and Edit. Keep this independent of voice enrollment. |
| Why does it spell a project this way? | [Library vocabulary](../crates/desktop/src/settings.rs#L133) | Show “All meetings” on global entries. Offer a link from transcript correction. Never add a correction globally without an explicit action. |
| Are voices saved here? | [Capture → Advanced](../crates/desktop/src/settings.rs#L723) | Link to [saved voices](../crates/desktop/src/speakers/review.rs#L701). Distinguish “No saved voices”, “Manage saved voices” when not loaded, and an unavailable registry. Separate sample deletion, person deletion and clearing all. |
| What happens to audio? | [Capture → Audio retention](../crates/desktop/src/settings.rs#L202) | Repeat the effective policy before Start. Explain separately what remains in the notebook. |
| Why these headings? | [Series layout](../crates/desktop/src/notebook_extras.rs#L224) | When headings were actually reused, show “Outline from the previous meeting” with Preview headings and Use standard outline once. |
| What else can it access? | Connections and Chrome pairing | List the connected service, permitted operation and disconnect action. Show the selected tab and capture mode in Chrome. |

**The most useful preset is a meeting type.** Expose the [existing templates](../crates/desktop/src/notebook_extras.rs#L697) beside the draft. Preview one line of example structure before generation. For example, Project sync could show *Progress · Decisions · Blockers*, while Interview could show *Topics · Evidence · Open questions*. Derive final previews from the real template definitions. Keep the current selection visible and require an explicit action to generate another draft.

**Give defaults a boundary.** Start with a one-use override. A future “Use for this series” should identify the series and offer reset. Resolve explicit one-use choice first, then a saved series choice, then the existing default behavior. Series reuse currently depends on a calendar series and the default template. Explain only the actual reuse, and avoid implying that old decisions are evidence for today's recap. Even a heading can contain a sensitive client name. Preview it locally.

**Avoid** a role questionnaire, a personality slider, a single “forget everything” switch or a claim that local processing means no information ever leaves the device. Voice samples, downloaded models, meeting notes and connected accounts have different lifetimes and different removal consequences.

## 3 · Treat the recap as a document with a history

[Claude Artifacts](https://www.aiuxplayground.com/teardowns/claude/artifacts) keeps a durable work product beside its context. [ChatGPT](https://www.aiuxplayground.com/teardowns/chatgpt/output) lets someone try another answer without losing the last one. [Manus](https://www.aiuxplayground.com/teardowns/manus/output) connects the recording, work in progress and finished output. Their combination suggests a simple rule here. Keep the notes in place when processing finishes and change the adjacent pane. A short answer to a question can stay in chat.

[The overview](../crates/desktop/src/workspace/overview.rs#L92) finds the latest automatic draft tagged for the active transcript. [Draft review](../crates/desktop/src/notebook_extras.rs#L810) already exposes revisions, evidence coverage, excerpting and review of individual points. A new manual draft can be found there while the overview continues to show an older automatic one. The two surfaces need one selection rule.

Proposed wide review state

| My notes · Private | Recap · Private draft 2 of 2 |
| --- | --- |
| Thursday? Check cost privately. | **Project sync** · View versions |
| | **Decision** · Pilot starts Friday. [18:42] |
| | **Open question** · Who will run the pilot? |
| | Evidence excerpted · View coverage |
| | Review points &nbsp; · &nbsp; Prepare minutes… |

1. Keep the last explicit selection for the current notebook and transcript while reviewing. If none exists, show the newest compatible draft, including a manual one. Use stable revision identity across reloads. A late automatic job must never replace a draft being read.
2. While generating, retain the previous text and show “Preparing another draft locally…” beside its version. On failure keep that text, explain the cause and offer Retry. If no model is ready, keep the editor and transcript available and link to setup.
3. Label the transcript summary separately. If only a summary exists, show “Transcript summary” and a route to create a private draft. Keep incompatible drafts in history with “Earlier transcript”. Disable current-source actions for them.
4. Keep [review and append](../crates/desktop/src/notebook_actions.rs#L1286) as an explicit edit that can be cancelled. Preserve formatting, undo and the original note. Appending a recap makes that text part of private notes, which matters when the whole notes field is later selected.
5. Follow [the existing layout](../DESIGN.md) below 1,010 px. Switch between Notes and Recap while preserving selection, scroll and pending edits. Do not squeeze in a third permanent pane. Use the same draft identity in both layouts.

## 4 · Let people challenge a single claim

[Perplexity citations](https://www.aiuxplayground.com/teardowns/perplexity/citations) put evidence on the claim. [ChatGPT citations](https://www.aiuxplayground.com/teardowns/chatgpt/citations) add a preview before navigation. [Claude replies](https://www.aiuxplayground.com/teardowns/claude/output) carry selected text into a follow-up. [Perplexity output](https://www.aiuxplayground.com/teardowns/perplexity/output) distinguishes exploring a question from checking a source. Those are different intentions in a meeting too.

**One timestamp, three steps**

1. Activate **18:42** with click, Enter or Space. Expand an inline excerpt with speaker label, exact transcript text and nearby context. Example — “Let’s move the pilot to Friday.” Keep the original claim visible. Escape restores focus to the timestamp.
2. **Open transcript** moves to the segment. **Play from here** is available only with playable audio. Return goes to the same claim in the same revision. A timestamp locates speech. It cannot certify that the model interpreted it correctly.
3. **Ask about this** carries the quoted claim into an editable question such as “Did Friday replace Thursday?” Show the source scope before submission. Reuse [editable chat starters](../crates/desktop/src/chat.rs#L1836). Let the user remove the quote. Never expand to other meetings silently.

Keep the [unique-source check](../crates/desktop/src/workspace/overview.rs#L490). Two speakers in the same second should yield “Check transcript” with a search route, never a confident jump to one speaker. With no source, leave the claim unlinked. With excerpted evidence, show the existing coverage near the draft header. If multiple independent references are stored in future, let people step through them. Do not invent references from nearby timestamps.

The hardest test is a real contradiction. A draft can accurately quote the Thursday proposal and still be wrong about the final decision. Make it easy to inspect the later turn and mark the correct point. Do not infer an owner from the identity of the speaker.

## 5 · Make the outward copy predictable

[Gemini output](https://www.aiuxplayground.com/teardowns/gemini/output) separates reshaping content from handing it to another tool. [Gemini’s approval flow](https://www.aiuxplayground.com/teardowns/gemini/human-loop) shows the destination and draft before a consequential action. Apply that scrutiny where the audience changes. Local navigation and opening a preview should remain immediate.

**The highest-priority mismatch.** [Review initialization](../crates/desktop/src/export_dialog/review.rs#L558) selects a current transcript summary when available. [Minutes selection](../crates/notebook/src/minutes.rs#L12) supports summary, private notes, marked items, slides and quotes. It has no selected recap revision field. As a result, “Prepare minutes” beside draft 2 cannot truthfully promise to export draft 2. Selecting private notes would include the whole notes field, including Camille’s cost question.

**First release using existing data**

- Rename the [header menu](../crates/desktop/src/workspace.rs#L961) **Share & export**. Lead with **Prepare minutes…**. Group transcript and audio under **Export files**. Distinguish the [configurable notebook package](../crates/desktop/src/export_dialog.rs#L678) from **Full backup · Includes private notes**. Keep the warning on the backup action itself.
- In the minutes preview, label the checked source **Transcript summary**. When coming from a recap, say “Private recap drafts are excluded. Review a point to include it as a marked item.” Only offer eligible items once saved. Keep private notes and quotes off initially. Show what each selection contributes in the actual preview.
- With no summary or selected items, offer **Choose marked items** and **Choose quotes** when available. Otherwise return to review. Never fill the empty state with private text.
- Compute an inclusion line from the actual preview. Example — “1 decision · 1 quote · Private notes excluded”. When notes are included, say **All private notes included** and bring the added passage into view. Excluding the notes field does not guarantee that a manually selected item contains no sensitive information.
- Name the destination verb precisely. **Copy Markdown**, **Open email draft**, **Save to {folder}** and **Update saved minutes** have different effects. [Email handoff](../crates/desktop/src/export_dialog/review.rs#L727) can copy a long body to the clipboard and open only the subject. Explain that fallback before replacing the clipboard and tell the user to paste. Never report a sent email.

**Later, only if point-by-point review proves too slow.** Test importing selected recap lines into the preview. Require an explicit selection, preserve revision and transcript identity, and freeze the reviewed text. A new generation must never alter saved minutes. Recheck the transcript before committing. Keep private notes excluded. This needs a data-model decision, unlike the labeling work above.

## 6 · Chrome should explain what is happening now

[Perplexity’s connector review](https://www.aiuxplayground.com/teardowns/perplexity/human-loop) shows the value of describing the requested operation at the moment it becomes relevant. Sonafolio’s [tab capture rules](../browser/chrome/README.md#capture-boundaries) make that moment unusually specific. Connection, pairing, capturing and saving notes can succeed or fail independently.

| State | Proposed feedback | Keep available |
| --- | --- | --- |
| Before Start | “This tab · Audio only” plus a separate microphone status from desktop when known | Change mode, Start |
| Quiet input | “Tab audio is quiet. Can you hear the meeting?” | Check output, keep typing |
| Lost binding | “Tab audio stopped. Reconnect this tab.” | Reconnect explicitly, recover notes |
| Panel closes during active capture | Explain on first use that closing the panel leaves capture running | Pause and Stop in the recording surface |
| Live partial recap | Keep [Captured through](../browser/chrome/companion.js#L583) beside the result | Ask about captured speech, open notebook |
| Save conflict | Preserve the [recoverable draft](../browser/chrome/companion.js#L319) with an explicit copy action | Resolve before switching meetings |

Use one short status near the affected control. Never replace a note-save warning with an audio message. Keep the editor usable during local processing. Avoid introducing a second version manager in the side panel. Send people to the desktop notebook for full comparison and minutes review.

## 7 · What to build and how to decide

| Order | Change | Evidence and dependency | Release check |
| --- | --- | --- | --- |
| 1 | Clarify minutes sources, destinations and backup labels | Direct mismatch in current code. Existing selection model suffices. | Preview and copied body match. The private test phrase stays out with default settings. |
| 2 | Expose recording setup and fix preference recovery | Existing callback and two persistence paths. | Reach setup while device scan is pending. No capture before Start. Relaunch and failed writes retain intended choices. |
| 3 | Unify draft selection and surface evidence coverage | Shared state across overview and revisions. | A late automatic result, resize or failed retry leaves the reader on the chosen revision. |
| 4 | Add inline source preview and return navigation | Existing transcript lookup. Needs focus handling. | Verify Friday, inspect Thursday and return without losing edits. Ambiguous seconds remain unlinked. |
| 5 | Link settings to their effects and explain series headings | Existing controls. One-use override needs generation plumbing. | A user can explain reuse and bypass it once without deleting data. |
| Test first | Sample meeting, remembered series templates, direct recap import | New content, persistence or privacy implications. | Build only when observation shows the simpler paths fail. |

### Moderated walkthrough

Recruit first-time and returning users, including someone who works in French and someone using keyboard navigation. Use synthetic data. Compare the current build with a prototype, alternating the order and changing the meeting details to limit learning effects. Record task completion, wrong turns, elapsed time and what participants say they expect before each action. No background telemetry or real meeting uploads are needed.

1. **“Your call begins in two minutes. The download is still running.”** Observe time to recording setup, whether the participant can describe what will be retained and whether they accidentally start capture.
2. **“Find the agreed pilot date and show me why.”** Seed two conflicting statements and a wrong generated conclusion. Track whether the participant checks the later turn, corrects the point and returns to their notes.
3. **“Try a different recap, then get the first one back.”** Interrupt with a late result. Ask which text is theirs and which draft will be used in minutes.
4. **“Keep this week's outline different. Keep your saved voices.”** Check whether participants can locate reuse, distinguish it from speaker data and predict next week’s behavior.
5. **“Prepare Friday’s decision for the team. Keep the cost question to yourself.”** Ask for a prediction before opening the preview. Inspect the exported text and check whether the participant believes an email was sent.

Treat any unintended recording, disclosure, discarded note or wrong source jump as a release blocker for the affected change. For discoverability, compare observed completion and hesitation against the current build before setting numeric targets. A small qualitative study cannot establish population-level conversion rates.

### Engineering checks across surfaces

- Desktop at 659/660 and 1,009/1,010 px, both themes, French and English. Verify reading order, visible focus, Escape, return position and preserved text selection. Expand the French labels without clipping controls.
- Fixtures with no model, incomplete downloads, no calendar, first meeting in a series, ambiguous timestamps, unavailable audio, excerpted evidence, old transcript revisions and a write failure.
- Chrome with a silent tab, a disconnected native host and a conflicting desktop edit. Confirm there is no automatic source switch and no stale draft attached to a different meeting.
- Export a synthetic notebook containing a unique private phrase. Check plain text, Markdown, email body and long-email clipboard fallback. Repeat with explicit private-note inclusion and removal. Test the separate backup warning independently.

The product decision worth revisiting after these tests is whether people need to share a whole generated draft. Until then, keep the reviewed minutes path narrow and make its scope unmistakable.
