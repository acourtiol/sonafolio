# Synthetic Teams accessibility fixture

`teams_speaker.cs` is a synthetic WinForms UI Automation provider, not a
representation of a verified Microsoft Teams accessibility tree. Its labels
exercise the reader's existing explicit-label parser; Microsoft does not
document those particular Teams labels. The room case is a raw cue only, not a
person identity. The pin and spotlight cases must not produce speaking cues.

Compile the fixture as `ms-teams.exe` on Windows with the .NET Framework C# compiler. Reference `System.Windows.Forms.dll` and `System.Drawing.dll`, and use `/codepage:65001` for the French fixture. Set
`SONAFOLIO_TEST_TEAMS_SPEAKER_FIXTURE` to the executable's absolute path and
run the ignored `synthetic_teams_speaker_windows` capture test. The test starts
and closes its own fixture windows. It checks a single speaker, a hidden label,
a second window in the same process, simultaneous speakers, pin/spotlight text,
shared-room labels alone and alongside a person, aggregated and generic labels,
duplicate names, a silent participant, a depth limit, and an anchored French
speaking phrase. The macOS Accessibility reader has not been run by this fixture.

The provider exercises Windows UI Automation and selected-window scoping. It does not establish which labels Teams exposes in actual meetings. Inactive desktop sessions may not support normal window discovery or production eligibility checks. The test can invoke the same UI Automation reader directly through the fixture window handle, which does not qualify discovery. Verify those checks in a regular interactive Windows session.
