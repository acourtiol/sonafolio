// Synthetic UI Automation provider: these labels are test inputs, not documented Teams selectors.
// Compile as ms-teams.exe using csc /target:winexe /r:System.Windows.Forms.dll /r:System.Drawing.dll.
using System;
using System.Drawing;
using System.Windows.Forms;

static class Fixture {
    [STAThread]
    static void Main(string[] args) {
        string scenario = args[0];
        var window = new Form { Text = "Sonafolio synthetic Teams " + scenario, Size = new Size(480, 300), ShowInTaskbar = false };
        window.Shown += (sender, eventArgs) => {
            if (scenario == "scoped") {
                var decoy = new Form { Text = "Sonafolio synthetic decoy", Size = new Size(300, 150), ShowInTaskbar = false };
                decoy.Controls.Add(new Label { Text = "Blair is speaking", AccessibleName = "Blair is speaking", AutoSize = true });
                decoy.Show();
            }
            System.IO.File.WriteAllText(Environment.GetEnvironmentVariable("LOCALSCRIBE_TEST_TEAMS_HANDLE"), window.Handle.ToInt64().ToString());
        };
        Action<string, int, bool> add = (name, y, visible) => {
            var label = new Label { Text = name, AccessibleName = name, AutoSize = true, Location = new Point(20, y), Visible = visible };
            window.Controls.Add(label);
        };
        if (scenario == "single" || scenario == "hidden" || scenario == "scoped") add("Alex is speaking", 25, true);
        if (scenario == "hidden") add("Blair is speaking", 55, false);
        if (scenario == "simultaneous") { add("Alex is speaking", 25, true); add("Blair is speaking", 55, true); }
        if (scenario == "pinned") { add("Pinned: Alex", 25, true); add("Spotlight: Blair", 55, true); }
        if (scenario == "room") add("Conference Room is speaking", 25, true);
        if (scenario == "room-and-person") { add("Conference Room is speaking", 25, true); add("Alex is speaking", 55, true); }
        if (scenario == "aggregated") add("Alex is speaking. Blair parle.", 25, true);
        if (scenario == "self") add("The meeting is speaking.", 25, true);
        if (scenario == "french") add("Zoé prend la parole.", 25, true);
        if (scenario == "duplicate") { add("Alex is speaking", 25, true); add("Alex is speaking", 55, true); }
        if (scenario == "unknown-speaker") { add("Alex is speaking", 25, true); add("Unknown speaker is speaking", 55, true); }
        if (scenario == "silent-person") { add("Alex is speaking", 25, true); add("Blair", 55, true); }
        if (scenario == "deep") {
            add("Alex is speaking", 25, true);
            Control parent = window;
            for (int i = 0; i < 28; i++) {
                var panel = new Panel { Location = new Point(1, 1), Size = new Size(200, 200), AccessibleName = "Nested fixture " + i, AccessibleRole = AccessibleRole.Grouping };
                parent.Controls.Add(panel); parent = panel;
            }
            parent.Controls.Add(new Label { Text = "Blair is speaking", AccessibleName = "Blair is speaking", AutoSize = true });
        }
        Application.Run(window);
    }
}
