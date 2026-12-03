# Synthetic Teams accessibility fixture

`teams_speaker.cs` is a synthetic WinForms UI Automation provider, not a
representation of a verified Microsoft Teams accessibility tree. Its labels
exercise the reader's existing explicit-label parser; Microsoft does not
document those particular Teams labels. The room case is a raw cue only, not a
person identity. The pin and spotlight cases must not produce speaking cues.

On an isolated Windows interactive test desktop, compile the fixture as
`ms-teams.exe` with the .NET Framework C# compiler, referencing
`System.Windows.Forms.dll` and `System.Drawing.dll`, and use `/codepage:65001`
for the French fixture. Set
`LOCALSCRIBE_TEST_TEAMS_SPEAKER_FIXTURE` to the executable's absolute path and
run the ignored `synthetic_teams_speaker_windows` capture test. The test starts
and closes its own fixture windows. It checks a single speaker, a hidden label,
a second window in the same process, simultaneous speakers, pin/spotlight text,
shared-room labels alone and alongside a person, aggregated and generic labels,
duplicate names, a silent participant, a depth limit, and an anchored French
speaking phrase. The macOS Accessibility reader has not been run by this fixture.

The provider exercises Windows UI Automation and selected-window scoping; it
does not establish which labels real Teams versions expose. An inactive Windows
desktop may not allow window enumeration or pass production window eligibility.
For this case, setting `LOCALSCRIBE_TEST_PRIVATE_DESKTOP` makes the test report
that failure and exercise the same UIA reader directly by the fixture's HWND;
this does not test discovery or the production eligibility checks. Use an
isolated interactive session to test those checks as well.
